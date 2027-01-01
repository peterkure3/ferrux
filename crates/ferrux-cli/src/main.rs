mod args;
mod daemon;
mod diagnostics;
mod error;
mod events;
mod output;
mod panes;
mod update;

use args::{Cli, Commands};
use clap::Parser;
use error::{AppError, Result};
use ferrux_core::ports::session_store::SessionStore;
use ferrux_ipc::{ErrorCode, Request, Response};
use serde_json::json;
use std::io::{self, IsTerminal};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::windows::named_pipe::NamedPipeClient;

#[tokio::main]
async fn main() {
    let arguments: Vec<_> = std::env::args_os().collect();
    let wants_json = arguments
        .iter()
        .take_while(|a| *a != "--")
        .any(|a| a == "--json");
    let cli = match Cli::try_parse_from(arguments) {
        Ok(cli) => cli,
        Err(e)
            if matches!(
                e.kind(),
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion
            ) =>
        {
            e.exit()
        }
        Err(e) => {
            let error = AppError::new(ErrorCode::InvalidInput, e.to_string());
            output::failure(&error, wants_json);
            std::process::exit(error.exit_code());
        }
    };
    let as_json = cli.json
        || matches!(
            cli.command,
            Commands::Pane {
                command: args::Pane::Events { .. }
            }
        );
    if let Err(error) = run(cli).await {
        output::failure(&error, as_json);
        std::process::exit(error.exit_code());
    }
    // Tokio cannot cancel a pending console read, so returning after a raw
    // attach would hang until the user pressed a key.
    std::process::exit(0);
}

async fn run(cli: Cli) -> Result<()> {
    let command = cli.command.normalize();
    if cli.json {
        daemon::suppress_notes();
    }
    if matches!(
        command,
        Commands::Open(_)
            | Commands::New(_)
            | Commands::Pane {
                command: args::Pane::Create { .. } | args::Pane::Ensure { .. }
            }
    ) {
        // The default shell comes from here, so do not guess past a typo.
        ferrux_config::Config::load()?;
    }
    if let Commands::Pane {
        command:
            args::Pane::Events {
                reference,
                since,
                max_events,
                ..
            },
    } = command
    {
        return events::run(
            reference,
            since,
            max_events,
            cli.timeout.unwrap_or(std::time::Duration::from_secs(30)),
        )
        .await;
    }
    let timeout = cli.timeout.unwrap_or(std::time::Duration::from_secs(10));
    let interactive = matches!(
        command,
        Commands::Attach { .. } | Commands::View { .. } | Commands::Open(_)
    );
    if let Commands::Open(args) = &command {
        ferrux_ipc::validate_workspace_name(&args.name)?;
    }
    if interactive {
        require_terminal(cli.json)?;
        // Bound setup only: never time out an interactive terminal session.
        let mut connection = deadline(timeout, daemon::connect(cli.no_start)).await?;
        return match command {
            Commands::Attach { id } => {
                // First, so the replayed screen is laid out for this window.
                let size = crossterm::terminal::size()?;
                let _ = deadline(timeout, async {
                    Ok(ferrux_tui::daemon_client::resize_pane(id, size.0, size.1).await?)
                })
                .await;
                let response =
                    deadline(timeout, connection.request(&Request::AttachPane { id })).await?;
                match response {
                    Response::Ok => {
                        let resizing = tokio::spawn(follow_window_size(id, size));
                        let result = attach_passthrough(connection.pipe).await;
                        resizing.abort();
                        result.map_err(Into::into)
                    }
                    other => Err(AppError::response(other)),
                }
            }
            Commands::View { id } => ferrux_tui::app::view_pane(id).await.map_err(Into::into),
            Commands::Open(args) => ferrux_tui::app::run(args.name, args.shell)
                .await
                .map_err(Into::into),
            _ => unreachable!(),
        };
    }
    if let Commands::Update { check } = command {
        if cli.json || (!check && (!io::stdin().is_terminal() || !io::stdout().is_terminal())) {
            return Err(AppError::new(ErrorCode::InvalidInput,
                "update installation requires an interactive terminal; --json is unsupported; use ferrux update --check for a text-only check"));
        }
        return update::start_update(check).map_err(Into::into);
    }
    deadline(timeout, control(command, cli.json, cli.no_start)).await
}

fn require_terminal(as_json: bool) -> Result<()> {
    if as_json || !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        Err(AppError::new(ErrorCode::InvalidInput,
            "attach, view and open require a terminal and do not support --json; use ferrux pane list --json or ferrux workspace list --json for inspection"))
    } else {
        Ok(())
    }
}

async fn deadline<T>(
    duration: std::time::Duration,
    future: impl std::future::Future<Output = Result<T>>,
) -> Result<T> {
    tokio::time::timeout(duration, future)
        .await
        .unwrap_or_else(|_| {
            Err(AppError::new(
                ErrorCode::Timeout,
                "control operation exceeded --timeout; mutation outcome may be unknown",
            ))
        })
}

async fn control(command: Commands, as_json: bool, no_start: bool) -> Result<()> {
    match command {
        Commands::Pane { command } => panes::run(command, as_json, no_start).await,
        Commands::New(args) => {
            let cwd = std::env::current_dir()?.to_string_lossy().into_owned();
            let mut client = daemon::connect(no_start).await?;
            match client
                .request(&Request::SpawnPane {
                    shell: args.shell,
                    cols: args.cols,
                    rows: args.rows,
                    cwd: Some(cwd),
                })
                .await?
            {
                Response::PaneSpawned { id } => {
                    output::success(json!({"id": id}), &format!("pane {id} spawned"), as_json)
                }
                response => Err(AppError::response(response)),
            }
        }
        Commands::Ls => {
            let mut client = daemon::connect(no_start).await?;
            match client.request(&Request::ListPanes).await? {
                Response::PaneList { mut panes } => {
                    panes.sort_by_key(|pane| pane.id);
                    let mut text = format!("{:<6} {:<10} AGENT", "ID", "SHELL");
                    let values: Vec<_> = panes.iter().map(|pane| {
                        let agent = pane.agent_kind.map(|kind| match kind {
                            ferrux_core::domain::agent::AgentKind::ClaudeCode => "claude_code",
                            ferrux_core::domain::agent::AgentKind::Codex => "codex",
                            ferrux_core::domain::agent::AgentKind::Unknown => "unknown",
                        });
                        text.push_str(&format!("\n{:<6} {:<10} {}", pane.id, pane.shell, agent.unwrap_or("-")));
                        json!({"id": pane.id, "shell": pane.shell, "agent_kind": agent, "running": pane.running})
                    }).collect();
                    output::success(json!({"panes": values}), &text, as_json)
                }
                response => Err(AppError::response(response)),
            }
        }
        Commands::KillPane { id } => {
            let mut client = daemon::connect(no_start).await?;
            match client.request(&Request::KillPane { id }).await? {
                Response::Ok => output::success(
                    json!({"id": id, "killed": true}),
                    &format!("pane {id} killed"),
                    as_json,
                ),
                response => {
                    let mut error = AppError::response(response);
                    error.message = format!("pane {id}: {}", error.message);
                    Err(error)
                }
            }
        }
        Commands::Workspaces => {
            let names = tokio::task::spawn_blocking(|| {
                let store = ferrux_tui::session_store::TomlSessionStore::new()?;
                store.list()
            })
            .await
            .map_err(io::Error::other)??;
            output::success(
                json!({"workspaces": names, "kind": "saved_layouts"}),
                &names.join("\n"),
                as_json,
            )
        }
        Commands::Config { command } => config(command, as_json),
        Commands::Trust => trust(as_json),
        Commands::Daemon {
            command: args::Daemon::Stop { yes },
        } => {
            daemon::stop(yes).await?;
            output::success(json!({"stopped": true}), "daemon stopped", as_json)
        }
        Commands::Daemon { .. } | Commands::Doctor => diagnostics::run(as_json).await,
        _ => unreachable!("commands normalized before control dispatch"),
    }
}

fn config(command: Option<args::Config>, as_json: bool) -> Result<()> {
    let config = match command.unwrap_or(args::Config::Show) {
        args::Config::Show => ferrux_config::Config::load()?,
        args::Config::Set { key, value } => {
            if key == "shell" && ferrux_config::find_program(&value).is_none() {
                return Err(AppError::new(
                    ErrorCode::InvalidInput,
                    format!(
                        "shell not found: {value}; give a program without arguments. Found here: {}",
                        ferrux_config::installed_shells().join(", ")
                    ),
                ));
            }
            ferrux_config::update(&key, Some(&value))?
        }
        args::Config::Unset { key } => ferrux_config::update(&key, None)?,
    };
    let path = ferrux_config::config_path()?;
    let shells = ferrux_config::installed_shells();
    let settings = serde_json::to_value(&config).map_err(io::Error::from)?;
    let mut text = String::new();
    for key in ferrux_config::KEYS {
        let value = &settings[key];
        let value = value
            .as_str()
            .map_or_else(|| value.to_string(), str::to_owned);
        text.push_str(&format!("{key:<18}{value}\n"));
    }
    text.push_str(&format!(
        "\nFile: {}\nShells found: {}\nChange one: ferrux config set KEY VALUE\nOpen workspaces pick up changes when reopened; memory_limit_mb needs a daemon restart.",
        path.display(),
        shells.join(", ")
    ));
    output::success(
        json!({"settings": settings, "path": path, "installed_shells": shells}),
        &text,
        as_json,
    )
}

fn trust(as_json: bool) -> Result<()> {
    use ferrux_config::MANIFEST_FILE;
    let folder = std::env::current_dir()?;
    let contents = std::fs::read_to_string(folder.join(MANIFEST_FILE)).map_err(|e| {
        AppError::new(
            ErrorCode::from_io(&e),
            format!("{}: {e}", folder.join(MANIFEST_FILE).display()),
        )
    })?;
    let manifest: ferrux_core::domain::manifest::Manifest = serde_json::from_str(&contents)
        .map_err(|e| AppError::new(ErrorCode::InvalidInput, format!("{MANIFEST_FILE}: {e}")))?;
    ferrux_config::trust(&folder, &contents)?;
    let shells: Vec<_> = manifest.panes.iter().map(|p| p.shell.as_str()).collect();
    output::success(
        json!({"folder": folder, "shells": shells}),
        &format!(
            "trusted {}\nthe daemon will launch when it next starts here: {}\nediting the file requires approving it again",
            folder.join(MANIFEST_FILE).display(),
            shells.join(", ")
        ),
        as_json,
    )
}

/// Raw attach forwards stdin as bytes, so resize events never reach it.
async fn follow_window_size(id: u64, mut size: (u16, u16)) {
    loop {
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        if let Ok(current) = crossterm::terminal::size() {
            if current != size {
                size = current;
                let _ = ferrux_tui::daemon_client::resize_pane(id, size.0, size.1).await;
            }
        }
    }
}

async fn attach_passthrough(client: NamedPipeClient) -> io::Result<()> {
    crossterm::terminal::enable_raw_mode()?;
    let result = run_passthrough_loop(client).await;
    // The child may have left modes enabled that the host shell cannot use.
    use std::io::Write;
    let _ = io::stdout().write_all(
        b"\x1b[?1049l\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1005l\x1b[?1006l\x1b[?2004l\x1b[?1l\x1b[?25h\x1b[0m",
    );
    let _ = io::stdout().flush();
    let restore = crossterm::terminal::disable_raw_mode();
    result.and(restore)
}

async fn run_passthrough_loop(client: NamedPipeClient) -> io::Result<()> {
    let (mut pipe_read, mut pipe_write) = tokio::io::split(client);
    let mut stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();
    let to_pipe = tokio::spawn(async move {
        let mut buf = [0u8; 4096];
        loop {
            match stdin.read(&mut buf).await {
                Ok(0) => return Ok(()),
                Ok(n) => pipe_write.write_all(&buf[..n]).await?,
                Err(e) => return Err(e),
            }
        }
    });
    let from_pipe = tokio::spawn(async move {
        let mut buf = [0u8; 4096];
        loop {
            match pipe_read.read(&mut buf).await {
                Ok(0) => return Ok(()),
                Err(e) if e.kind() == io::ErrorKind::BrokenPipe => return Ok(()),
                Ok(n) => {
                    stdout.write_all(&buf[..n]).await?;
                    stdout.flush().await?;
                }
                Err(e) => return Err(e),
            }
        }
    });
    let read_abort = from_pipe.abort_handle();
    let write_abort = to_pipe.abort_handle();
    let result = tokio::select! {
        result = to_pipe => { read_abort.abort(); result }
        result = from_pipe => { write_abort.abort(); result }
    };
    result.map_err(io::Error::other)?
}
