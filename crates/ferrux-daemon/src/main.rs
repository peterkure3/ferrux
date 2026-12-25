#[macro_use]
mod log;
mod agent_control;
mod events;
mod pipe_server;
mod supervisor;
mod watchdog;

use std::sync::Arc;

use tokio::net::windows::named_pipe::ServerOptions;

use ferrux_config::{Config, MANIFEST_FILE};
use ferrux_core::domain::manifest::Manifest;
use ferrux_ipc::pipe_name;
use ferrux_notify::WindowsNotifier;
use supervisor::Supervisor;

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let result = run().await;
    if let Err(ref error) = result {
        daemon_log!("daemon failed: {error}");
        std::process::exit(1);
    }
    // Returning would wait for blocking work such as a stalled pane write.
    std::process::exit(0);
}
async fn run() -> std::io::Result<()> {
    let pipe_name = pipe_name();
    let supervisor = Arc::new(Supervisor::new(Arc::new(WindowsNotifier)));

    // Claim the instance before loading a manifest: a racing second daemon
    // must not spawn children before discovering that this pipe is occupied.
    let mut server = ServerOptions::new()
        .first_pipe_instance(true)
        .create(&pipe_name)?;
    load_manifest(&supervisor);
    let config = Config::load().unwrap_or_else(|error| {
        daemon_log!("using default settings: {error}");
        Config::default()
    });
    if config.memory_limit_mb > 0 {
        let limit = config.memory_limit_mb.saturating_mul(1024 * 1024);
        tokio::spawn(watchdog::run(supervisor.clone(), limit));
    }
    tokio::spawn(supervisor::run_agent_detection(supervisor.clone()));
    daemon_log!("ferrux-daemon listening on {pipe_name}");

    loop {
        tokio::select! {
            connected = server.connect() => connected?,
            _ = supervisor.shutdown.notified() => {
                daemon_log!("ferrux-daemon stopped on request");
                return Ok(());
            }
        }
        let connected = server;
        server = ServerOptions::new().create(&pipe_name)?;

        let supervisor = supervisor.clone();
        tokio::spawn(async move {
            pipe_server::handle_connection(connected, supervisor).await;
        });
    }
}

/// Spawns every pane declared in `./ferrux.json`, if present and trusted (a
/// cloned repository must not run programs just by being opened) — panes
/// marked `restart` get auto-relaunched by the supervisor when their
/// process dies.
fn load_manifest(supervisor: &Supervisor) {
    let Ok(contents) = std::fs::read_to_string(MANIFEST_FILE) else {
        return;
    };
    if !std::env::current_dir().is_ok_and(|cwd| ferrux_config::is_trusted(&cwd, &contents)) {
        daemon_log!("{MANIFEST_FILE}: ignored until approved with: ferrux trust");
        return;
    }
    let manifest: Manifest = match serde_json::from_str(&contents) {
        Ok(manifest) => manifest,
        Err(e) => {
            daemon_log!("{MANIFEST_FILE}: {e}");
            return;
        }
    };

    let cwd = std::env::current_dir()
        .ok()
        .map(|p| p.to_string_lossy().into_owned());

    for pane in manifest.panes {
        match supervisor.spawn_pane_with_restart(
            &pane.shell,
            pane.cols,
            pane.rows,
            pane.restart,
            cwd.clone(),
        ) {
            Ok(id) => daemon_log!("{MANIFEST_FILE}: spawned pane {id} ({})", pane.shell),
            Err(e) => daemon_log!("{MANIFEST_FILE}: failed to spawn {}: {e}", pane.shell),
        }
    }
}
