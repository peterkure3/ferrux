use crate::error::Result;
use crate::{daemon, output};
use ferrux_ipc::{pipe_name, PROTOCOL_VERSION};
use serde_json::json;

pub async fn run(as_json: bool) -> Result<()> {
    let cli_path = std::env::current_exe()?;
    let daemon_path = cli_path.with_file_name("ferrux-daemon.exe");
    let mut data = json!({"cli_version": env!("CARGO_PKG_VERSION"), "cli_path": cli_path,
        "daemon_path": daemon_path, "daemon_binary_present": daemon_path.is_file(),
        "endpoint": pipe_name(), "daemon_log_path": ferrux_ipc::daemon_log_path(), "protocol_version": PROTOCOL_VERSION, "connected": false});
    match daemon::connect(true).await {
        Ok(client) => {
            data["connected"] = json!(true);
            data["instance_id"] = json!(client.instance_id);
            data["daemon_version"] = json!(client.daemon_version);
            data["capabilities"] = json!(client.capabilities);
            output::success(
                data,
                &format!(
                    "daemon {} connected at {} (protocol {})",
                    client.daemon_version,
                    pipe_name(),
                    PROTOCOL_VERSION
                ),
                as_json,
            )
        }
        Err(mut error) => {
            error.details = Some(data);
            Err(error)
        }
    }
}
