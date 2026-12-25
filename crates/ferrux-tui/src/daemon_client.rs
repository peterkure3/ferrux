use std::io;
use std::time::Duration;

use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient};

use ferrux_ipc::{
    pipe_name, read_message, write_message, ErrorCode, PaneInfo, Request, Response,
    PROTOCOL_VERSION,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PaneSnapshot {
    Connecting,
    Connected(Vec<PaneInfo>),
    Disconnected,
}

/// Control-plane retries never hold up drawing or terminal input.
pub struct PaneMonitor {
    pub receiver: tokio::sync::watch::Receiver<PaneSnapshot>,
    task: tokio::task::JoinHandle<()>,
}
impl PaneMonitor {
    pub fn start() -> Self {
        let (sender, receiver) = tokio::sync::watch::channel(PaneSnapshot::Connecting);
        let task = tokio::spawn(async move {
            loop {
                let snapshot =
                    match tokio::time::timeout(Duration::from_millis(1500), list_panes()).await {
                        Ok(Ok(panes)) => PaneSnapshot::Connected(panes),
                        _ => PaneSnapshot::Disconnected,
                    };
                sender.send_if_modified(|current| {
                    if *current == snapshot {
                        false
                    } else {
                        *current = snapshot;
                        true
                    }
                });
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        });
        Self { receiver, task }
    }
}
impl Drop for PaneMonitor {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The daemon briefly can't accept a new connection right after a
/// previous client disconnects, while it recycles the pipe instance
/// (`ERROR_PIPE_BUSY`), so opening the pipe gets a few retries.
pub async fn connect_with_retry() -> io::Result<NamedPipeClient> {
    let mut last_err = None;
    for _ in 0..10 {
        match ClientOptions::new().open(pipe_name()) {
            Ok(client) => return Ok(client),
            Err(e) => {
                last_err = Some(e);
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
    Err(last_err.unwrap())
}

/// Identifies one daemon run; pane IDs are only meaningful within it.
pub async fn instance_id() -> io::Result<Option<String>> {
    let mut client = connect_with_retry().await?;
    write_message(
        &mut client,
        &Request::Hello {
            protocol_version: PROTOCOL_VERSION,
        },
    )
    .await?;
    match read_message(&mut client).await? {
        Response::Hello { instance_id, .. } => Ok(instance_id),
        other => Err(unexpected(other)),
    }
}

fn unexpected(response: Response) -> io::Error {
    match response {
        Response::Error { message, code } => {
            let kind = match code {
                Some(ErrorCode::NotFound) => io::ErrorKind::NotFound,
                _ => io::ErrorKind::Other,
            };
            io::Error::new(kind, message)
        }
        other => io::Error::other(format!("unexpected response: {other:?}")),
    }
}

/// Transport failures carry an OS error; a daemon's own reply never does.
pub fn is_connection_error(error: &io::Error) -> bool {
    error.raw_os_error().is_some() || error.kind() == io::ErrorKind::UnexpectedEof
}

pub async fn spawn_pane(shell: &str, cols: u16, rows: u16, cwd: Option<String>) -> io::Result<u64> {
    let mut client = connect_with_retry().await?;
    write_message(
        &mut client,
        &Request::SpawnPane {
            shell: shell.to_string(),
            cols,
            rows,
            cwd,
        },
    )
    .await?;
    match read_message(&mut client).await? {
        Response::PaneSpawned { id } => Ok(id),
        other => Err(unexpected(other)),
    }
}

pub async fn resize_pane(id: u64, cols: u16, rows: u16) -> io::Result<()> {
    let mut client = connect_with_retry().await?;
    write_message(&mut client, &Request::ResizePane { id, cols, rows }).await?;
    match read_message(&mut client).await? {
        Response::Ok => Ok(()),
        other => Err(unexpected(other)),
    }
}

pub async fn list_panes() -> io::Result<Vec<PaneInfo>> {
    let mut client = connect_with_retry().await?;
    write_message(&mut client, &Request::ListPanes).await?;
    match read_message(&mut client).await? {
        Response::PaneList { panes } => Ok(panes),
        other => Err(unexpected(other)),
    }
}

pub async fn kill_pane(id: u64) -> io::Result<()> {
    let mut client = connect_with_retry().await?;
    write_message(&mut client, &Request::KillPane { id }).await?;
    match read_message(&mut client).await? {
        Response::Ok => Ok(()),
        other => Err(unexpected(other)),
    }
}
