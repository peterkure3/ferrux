use crate::error::{AppError, Result};
use ferrux_ipc::{
    pipe_name, read_message, write_message, ErrorCode, Request, Response, PROTOCOL_VERSION,
};
use std::io;
use std::process::Stdio;
use std::time::Duration;
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient};

pub struct Connection {
    pub pipe: NamedPipeClient,
    pub daemon_version: String,
    pub capabilities: Vec<String>,
    pub instance_id: Option<String>,
}

static QUIET: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// JSON callers must not receive anything on stderr.
pub fn suppress_notes() {
    QUIET.store(true, std::sync::atomic::Ordering::Relaxed);
}

pub async fn stop(force: bool) -> Result<()> {
    let mut client = connect(true).await?;
    if !client.capabilities.iter().any(|c| c == "shutdown") {
        return Err(AppError::new(
            ErrorCode::ProtocolMismatch,
            "this daemon version cannot be stopped remotely; end ferrux-daemon.exe instead",
        ));
    }
    match client.request(&Request::Shutdown { force }).await? {
        Response::Ok => {}
        response => return Err(AppError::response(response)),
    }
    drop(client);
    // Report success only once the endpoint is really gone.
    loop {
        match ClientOptions::new().open(pipe_name()) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            _ => tokio::time::sleep(Duration::from_millis(50)).await,
        }
    }
}

pub async fn connect(no_start: bool) -> Result<Connection> {
    let mut pipe = loop {
        match ClientOptions::new().open(pipe_name()) {
            Ok(pipe) => break pipe,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if no_start {
                    return Err(AppError::new(
                        ErrorCode::DaemonUnavailable,
                        format!("daemon endpoint {} is unavailable: {e}", pipe_name()),
                    ));
                }
                spawn_daemon()?;
                // Startup is retried below, without spawning on access/busy errors.
                break wait_for_start().await?;
            }
            Err(e) if e.raw_os_error() == Some(231) => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(e) => return Err(e.into()),
        }
    };
    write_message(
        &mut pipe,
        &Request::Hello {
            protocol_version: PROTOCOL_VERSION,
        },
    )
    .await
    .map_err(handshake_error)?;
    let response = read_message(&mut pipe).await.map_err(handshake_error)?;
    match response {
        Response::Hello {
            protocol_version,
            daemon_version,
            instance_id,
            capabilities,
        } if protocol_version == PROTOCOL_VERSION => {
            if !["typed_errors", "pane_control"]
                .iter()
                .all(|required| capabilities.iter().any(|c| c == required))
            {
                return Err(AppError::new(
                    ErrorCode::ProtocolMismatch,
                    "daemon lacks required control capabilities",
                ));
            }
            Ok(Connection {
                pipe,
                daemon_version,
                instance_id,
                capabilities,
            })
        }
        Response::Hello {
            protocol_version, ..
        } => Err(AppError::new(
            ErrorCode::ProtocolMismatch,
            format!(
                "CLI protocol {PROTOCOL_VERSION} does not match daemon protocol {protocol_version}"
            ),
        )),
        response => Err(AppError::response(response)),
    }
}

async fn wait_for_start() -> Result<NamedPipeClient> {
    loop {
        tokio::time::sleep(Duration::from_millis(50)).await;
        match ClientOptions::new().open(pipe_name()) {
            Ok(pipe) => return Ok(pipe),
            Err(e) if e.kind() == io::ErrorKind::NotFound || e.raw_os_error() == Some(231) => {}
            Err(e) => return Err(e.into()),
        }
    }
}

fn handshake_error(error: io::Error) -> AppError {
    AppError::new(
        ErrorCode::ProtocolMismatch,
        format!("daemon handshake failed (older or incompatible daemon): {error}"),
    )
}

impl Connection {
    pub async fn request(&mut self, request: &Request) -> Result<Response> {
        write_message(&mut self.pipe, request).await?;
        Ok(read_message(&mut self.pipe).await?)
    }
}

fn spawn_daemon() -> Result<()> {
    use std::os::windows::process::CommandExt;
    let daemon = std::env::current_exe()?.with_file_name("ferrux-daemon.exe");
    if !QUIET.load(std::sync::atomic::Ordering::Relaxed)
        && std::env::current_dir().is_ok_and(|cwd| ferrux_config::has_untrusted_manifest(&cwd))
    {
        eprintln!(
            "note: this folder's {} was ignored; review it, then run: ferrux trust",
            ferrux_config::MANIFEST_FILE
        );
    }
    // Child output must never contaminate JSON or keep a caller's capture pipe open.
    // Startup health and versions are available through doctor/status.
    std::process::Command::new(&daemon)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(0x08000000) // CREATE_NO_WINDOW
        .spawn()
        .map_err(|e| {
            AppError::new(
                ErrorCode::from_io(&e),
                format!("could not start {}: {e}", daemon.display()),
            )
        })?;
    Ok(())
}
