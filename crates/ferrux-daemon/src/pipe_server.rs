use std::io::Write;
use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::windows::named_pipe::NamedPipeServer;
use tokio::sync::broadcast;

use ferrux_ipc::{read_message, write_message, Request, Response, PROTOCOL_VERSION};

use crate::supervisor::{PaneEntry, Supervisor};

pub async fn handle_connection(mut stream: NamedPipeServer, supervisor: Arc<Supervisor>) {
    loop {
        let request: Request = match read_message(&mut stream).await {
            Ok(request) => request,
            Err(_) => return,
        };

        match request {
            Request::PaneEvents {
                reference,
                since,
                max_events,
                timeout_ms,
            } => {
                let operation = crate::events::stream(
                    &mut stream,
                    &supervisor,
                    &reference,
                    since.as_deref(),
                    max_events,
                    timeout_ms,
                );
                let _ = tokio::time::timeout(
                    std::time::Duration::from_millis(
                        timeout_ms.min(ferrux_ipc::MAX_EVENT_WAIT_MS) + 1000,
                    ),
                    operation,
                )
                .await;
                return;
            }
            Request::Automation {
                instance_id,
                request,
            } => {
                let owner = supervisor.clone();
                let response = tokio::task::spawn_blocking(move || {
                    owner.automation_request(&instance_id, request)
                })
                .await
                .unwrap_or_else(|e| Response::error(std::io::Error::other(e)));
                if write_message(&mut stream, &response).await.is_err() {
                    return;
                }
            }
            Request::Hello { protocol_version } => {
                let response = Response::Hello {
                    protocol_version: PROTOCOL_VERSION,
                    daemon_version: env!("CARGO_PKG_VERSION").to_owned(),
                    instance_id: Some(supervisor.instance_id.clone()),
                    capabilities: vec![
                        "typed_errors".into(),
                        "pane_control".into(),
                        "pane_automation".into(),
                        "pane_events".into(),
                        "shutdown".into(),
                    ],
                };
                if write_message(&mut stream, &response).await.is_err()
                    || protocol_version != PROTOCOL_VERSION
                {
                    return;
                }
            }
            Request::SpawnPane {
                shell,
                cols,
                rows,
                cwd,
            } => {
                let owner = supervisor.clone();
                let response =
                    match blocking(move || owner.spawn_pane(&shell, cols, rows, cwd)).await {
                        Ok(id) => Response::PaneSpawned { id },
                        Err(e) => Response::error(e),
                    };
                if write_message(&mut stream, &response).await.is_err() {
                    return;
                }
            }
            Request::ListPanes => {
                let panes = supervisor.list();
                if write_message(&mut stream, &Response::PaneList { panes })
                    .await
                    .is_err()
                {
                    return;
                }
            }
            Request::ResizePane { id, cols, rows } => {
                let owner = supervisor.clone();
                let response = match blocking(move || owner.resize(id, cols, rows)).await {
                    Ok(()) => Response::Ok,
                    Err(e) => Response::error(e),
                };
                if write_message(&mut stream, &response).await.is_err() {
                    return;
                }
            }
            Request::Shutdown { force } => {
                let owner = supervisor.clone();
                let response = match blocking(move || owner.stop_all(force)).await {
                    Ok(()) => Response::Ok,
                    Err(e) => Response::error(e),
                };
                let stopping = matches!(response, Response::Ok);
                let written = write_message(&mut stream, &response).await;
                if stopping {
                    // Let the client read the reply before the process ends.
                    let mut byte = [0];
                    let _ = tokio::time::timeout(
                        std::time::Duration::from_secs(1),
                        stream.read(&mut byte),
                    )
                    .await;
                    supervisor.shutdown.notify_one();
                    return;
                }
                if written.is_err() {
                    return;
                }
            }
            Request::KillPane { id } => {
                let owner = supervisor.clone();
                let response = match blocking(move || owner.kill(id)).await {
                    Ok(()) => Response::Ok,
                    Err(e) => Response::error(e),
                };
                if write_message(&mut stream, &response).await.is_err() {
                    return;
                }
            }
            Request::AttachPane { id } => {
                let entry = match supervisor.get(id) {
                    Some(entry) => entry,
                    None => {
                        let _ = write_message(
                            &mut stream,
                            &Response::Error {
                                message: format!("pane {id} not found"),
                                code: Some(ferrux_ipc::ErrorCode::NotFound),
                            },
                        )
                        .await;
                        continue;
                    }
                };
                let lease = match entry.attach_input() {
                    Ok(lease) => Arc::new(lease),
                    Err(error) => {
                        let _ = write_message(&mut stream, &Response::error(error)).await;
                        continue;
                    }
                };
                if write_message(&mut stream, &Response::Ok).await.is_err() {
                    return;
                }
                // Attach hands the connection over to raw passthrough for
                // its remainder, so this task's job ends here.
                run_attach(stream, entry, lease).await;
                return;
            }
        }
    }
}

async fn blocking<T: Send + 'static>(
    operation: impl FnOnce() -> std::io::Result<T> + Send + 'static,
) -> std::io::Result<T> {
    tokio::task::spawn_blocking(operation)
        .await
        .map_err(std::io::Error::other)?
}

/// Bridges the pipe connection and the pane's PTY: pipe input goes to the
/// PTY writer, PTY output (via the pane's broadcast channel) goes to the
/// pipe. Runs until either side closes.
async fn run_attach(
    stream: NamedPipeServer,
    entry: Arc<PaneEntry>,
    input_lease: Arc<crate::agent_control::InputLease>,
) {
    let (mut read_half, mut write_half) = tokio::io::split(stream);
    let writer = entry.handle.writer.clone();
    // The reader publishes while holding this same lock, so bytes in the
    // snapshot cannot also appear in the newly subscribed stream.
    let (mut rx, snapshot) = snapshot_and_subscribe(&entry, true);
    let mut closed = entry.closed.subscribe();

    let read_task = tokio::spawn(async move {
        let mut buf = [0u8; 4096];
        loop {
            match read_half.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let writer = writer.clone();
                    let bytes = buf[..n].to_vec();
                    let lease = input_lease.clone();
                    // A blocked ConPTY must not block a Tokio I/O worker.
                    let result = tokio::task::spawn_blocking(move || {
                        let _lease = lease;
                        writer.lock().unwrap().write_all(&bytes)
                    })
                    .await;
                    if !matches!(result, Ok(Ok(()))) {
                        break;
                    }
                }
            }
        }
    });

    let write_task = tokio::spawn(async move {
        if write_half.write_all(&snapshot).await.is_err() {
            return;
        }
        let mut closing = false;
        loop {
            // The entry owns the sender, so the channel itself never closes.
            // After the final process exits, drain what was published and end.
            let received = if closing {
                match rx.try_recv() {
                    Ok(data) => Ok(data),
                    Err(broadcast::error::TryRecvError::Lagged(n)) => {
                        Err(broadcast::error::RecvError::Lagged(n))
                    }
                    Err(_) => break,
                }
            } else {
                tokio::select! {
                    received = rx.recv() => received,
                    _ = closed.wait_for(|closed| *closed) => {
                        closing = true;
                        continue;
                    }
                }
            };
            match received {
                Ok(data) => {
                    if write_half.write_all(&data).await.is_err() {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    // Dropping arbitrary escape-sequence bytes corrupts
                    // terminal state. Recover from the authoritative grid.
                    // This client already has the history.
                    let (new_rx, snapshot) = snapshot_and_subscribe(&entry, false);
                    rx = new_rx;
                    if write_half.write_all(&snapshot).await.is_err() {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    });

    let read_abort = read_task.abort_handle();
    let write_abort = write_task.abort_handle();
    tokio::select! {
        _ = read_task => { write_abort.abort(); }
        _ = write_task => { read_abort.abort(); }
    }
}

fn snapshot_and_subscribe(
    entry: &PaneEntry,
    history: bool,
) -> (broadcast::Receiver<Arc<[u8]>>, Vec<u8>) {
    let emulator = entry.emulator.lock().unwrap();
    let rx = entry.output_tx.subscribe();
    let snapshot = if history {
        emulator.snapshot_with_history()
    } else {
        emulator.snapshot()
    };
    (rx, snapshot)
}

#[cfg(test)]
mod compatibility_tests {
    use super::*;
    use ferrux_core::ports::notification_sink::{Notification, NotificationSink};
    use std::sync::atomic::{AtomicU64, Ordering};
    use tokio::net::windows::named_pipe::{ClientOptions, ServerOptions};

    struct Silent;
    impl NotificationSink for Silent {
        fn notify(&self, _: Notification) {}
    }

    #[tokio::test]
    async fn attach_ends_when_the_process_exits_and_the_pane_stays_inspectable() {
        let supervisor = Arc::new(Supervisor::new(Arc::new(Silent)));
        let id = supervisor
            .spawn_config(
                "cmd.exe",
                &["/d".into(), "/c".into(), "echo last-output".into()],
                80,
                24,
                false,
                None,
                None,
            )
            .unwrap();
        let name = format!(r"\\.\pipe\ferrux-attach-exit-test-{}", std::process::id());
        let server = ServerOptions::new()
            .first_pipe_instance(true)
            .create(&name)
            .unwrap();
        let owner = supervisor.clone();
        tokio::spawn(async move {
            server.connect().await.unwrap();
            handle_connection(server, owner).await;
        });
        let mut client = ClientOptions::new().open(name).unwrap();
        write_message(&mut client, &Request::AttachPane { id })
            .await
            .unwrap();
        assert!(matches!(
            read_message::<_, Response>(&mut client).await.unwrap(),
            Response::Ok
        ));
        let mut output = Vec::new();
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            let mut buffer = [0; 1024];
            while let Ok(count) = client.read(&mut buffer).await {
                if count == 0 {
                    break;
                }
                output.extend_from_slice(&buffer[..count]);
            }
        })
        .await
        .expect("attach stream must end after the process exits");
        assert!(String::from_utf8_lossy(&output).contains("last-output"));
        assert_eq!(supervisor.list()[0].running, Some(false));
    }

    #[tokio::test]
    async fn new_daemon_accepts_legacy_requests_without_handshake() {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let name = format!(
            r"\\.\pipe\ferrux-legacy-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let server = ServerOptions::new()
            .first_pipe_instance(true)
            .create(&name)
            .unwrap();
        let task = tokio::spawn(async move {
            server.connect().await.unwrap();
            handle_connection(server, Arc::new(Supervisor::new(Arc::new(Silent)))).await;
        });
        let mut client = ClientOptions::new().open(name).unwrap();
        write_message(&mut client, &Request::ListPanes)
            .await
            .unwrap();
        assert!(
            matches!(read_message::<_, Response>(&mut client).await.unwrap(), Response::PaneList { panes } if panes.is_empty())
        );
        write_message(&mut client, &Request::KillPane { id: 999 })
            .await
            .unwrap();
        assert!(matches!(
            read_message::<_, Response>(&mut client).await.unwrap(),
            Response::Error {
                code: Some(ferrux_ipc::ErrorCode::NotFound),
                ..
            }
        ));
        drop(client);
        task.await.unwrap();
    }
}
