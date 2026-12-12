use crate::{
    args::{Launch, Pane},
    daemon,
    error::{AppError, Result},
    output,
};
use ferrux_ipc::{AutomationRequest as A, AutomationResult as R, *};
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::io::AsyncReadExt;

pub async fn run(command: Pane, as_json: bool, no_start: bool) -> Result<()> {
    match &command {
        Pane::Kill { dry_run: false, yes: false, .. } => return Err(AppError::new(ErrorCode::InvalidInput,
            "pane kill requires --dry-run to preview or --yes to apply; no confirmation prompt is opened")),
        Pane::List { quiet: true, .. } if as_json => return Err(AppError::new(ErrorCode::InvalidInput, "--quiet and --json cannot be combined")),
        _ => {}
    }
    let mut prepared = match &command {
        Pane::Create { spec, .. } => Some(launch_spec(spec).await?),
        Pane::Ensure { name, spec } => {
            validate_name(name)?;
            Some(launch_spec(spec).await?)
        }
        _ => None,
    };
    let target_command = matches!(
        command,
        Pane::Inspect { .. } | Pane::Capture { .. } | Pane::Write { .. } | Pane::Kill { .. }
    );
    let mut client = daemon::connect(no_start || target_command).await?;
    if !client.capabilities.iter().any(|c| c == "pane_automation") {
        return Err(AppError::new(
            ErrorCode::ProtocolMismatch,
            "daemon lacks pane_automation capability",
        ));
    }
    let instance = client
        .instance_id
        .clone()
        .filter(|s| valid_instance(s))
        .ok_or_else(|| {
            AppError::new(
                ErrorCode::ProtocolMismatch,
                "daemon did not return a valid instance ID",
            )
        })?;
    let quiet = matches!(command, Pane::List { quiet: true, .. });
    let request = match command {
        Pane::Create { request_id, .. } => A::Create {
            spec: prepared.take().unwrap(),
            request_id: key(request_id, &instance),
        },
        Pane::Ensure { name, .. } => A::Ensure {
            name,
            spec: prepared.take().unwrap(),
        },
        Pane::List {
            agent,
            running,
            limit,
            cursor,
            ..
        } => A::List {
            agent,
            running,
            limit,
            cursor,
        },
        Pane::Inspect { reference } => A::Inspect { reference },
        Pane::Capture {
            reference,
            tail,
            max_bytes,
        } => A::Capture {
            reference,
            tail,
            max_bytes,
        },
        Pane::Kill {
            reference,
            dry_run,
            if_exists,
            ..
        } => A::Kill {
            reference,
            dry_run,
            if_exists,
        },
        Pane::Write {
            reference,
            enter,
            shared_input,
            mode,
            request_id,
            ..
        } => {
            let mut bytes = Vec::new();
            tokio::io::stdin()
                .take((MAX_INPUT_BYTES + 1) as u64)
                .read_to_end(&mut bytes)
                .await?;
            if bytes.len() > MAX_INPUT_BYTES {
                return Err(AppError::new(
                    ErrorCode::InvalidInput,
                    "stdin exceeds 16384 UTF-8 bytes",
                ));
            }
            let text = String::from_utf8(bytes)
                .map_err(|_| AppError::new(ErrorCode::InvalidInput, "stdin must be valid UTF-8"))?;
            A::Write {
                reference,
                text,
                enter,
                shared_input,
                mode: if mode == "paste" {
                    InputMode::Paste
                } else {
                    InputMode::Literal
                },
                request_id: key(request_id, &instance),
            }
        }
        _ => unreachable!("interactive commands normalized earlier"),
    };
    match client
        .request(&Request::Automation {
            instance_id: instance,
            request,
        })
        .await?
    {
        Response::Automation { result } => {
            let text = match &result {
                R::Page {
                    panes, next_cursor, ..
                } => {
                    if quiet {
                        panes
                            .iter()
                            .map(|p| p.reference.as_str())
                            .collect::<Vec<_>>()
                            .join("\n")
                    } else {
                        let mut text = panes
                            .iter()
                            .map(|p| {
                                format!(
                                    "{}  {}  {}",
                                    p.reference,
                                    p.shell,
                                    if p.running { "running" } else { "stopped" }
                                )
                            })
                            .collect::<Vec<_>>()
                            .join("\n");
                        if let Some(cursor) = next_cursor {
                            text.push_str(&format!("\nnext cursor: {cursor}"));
                        }
                        text
                    }
                }
                R::Created { pane, changed, .. } => format!(
                    "pane {} {}",
                    pane.reference,
                    if *changed { "created" } else { "reused" }
                ),
                R::Pane { pane } => format!("{}  {}  {:?}", pane.reference, pane.shell, pane.cwd),
                R::Capture { text, .. } => text.clone(),
                R::Written {
                    bytes_accepted,
                    deduplicated,
                    ..
                } => format!(
                    "{bytes_accepted} bytes accepted{}",
                    if *deduplicated { " (deduplicated)" } else { "" }
                ),
                R::Killed {
                    reference,
                    dry_run,
                    killed,
                    ..
                } => format!(
                    "pane {reference}: {}",
                    if *dry_run {
                        "would stop if present"
                    } else if *killed {
                        "stopped"
                    } else {
                        "already absent"
                    }
                ),
            };
            output::success(
                serde_json::to_value(result).map_err(io::Error::other)?,
                &text,
                as_json,
            )
        }
        response => Err(AppError::response(response)),
    }
}

async fn launch_spec(args: &Launch) -> Result<LaunchSpec> {
    let args = args.clone();
    Ok(
        tokio::task::spawn_blocking(move || -> io::Result<LaunchSpec> {
            let cwd = match args.cwd {
                Some(path) => path,
                None => std::env::current_dir()?,
            };
            let mut spec = LaunchSpec {
                shell: args.base.shell,
                args: args.args,
                cwd: cwd.to_string_lossy().into_owned(),
                cols: args.base.cols,
                rows: args.base.rows,
            };
            validate_launch_spec(&mut spec)?;
            Ok(spec)
        })
        .await
        .map_err(io::Error::other)??,
    )
}
fn key(provided: Option<String>, instance: &str) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    provided.unwrap_or_else(|| {
        format!(
            "{instance}/{:x}-{}-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos(),
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        )
    })
}
