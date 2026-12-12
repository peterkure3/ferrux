use std::time::Duration;

use ferrux_ipc::{read_message, ErrorCode, EventFrame, Request, Response};
use tokio::time::{timeout_at, Instant};

use crate::{
    daemon,
    error::{AppError, Result},
    output,
};

pub async fn run(
    reference: String,
    since: Option<String>,
    max_events: u16,
    duration: Duration,
) -> Result<()> {
    let deadline = Instant::now() + duration + Duration::from_secs(1);
    timeout_at(deadline, stream(reference, since, max_events, duration))
        .await
        .map_err(|_| {
            AppError::new(
                ErrorCode::Timeout,
                "event stream stopped responding; resume from the last cursor",
            )
        })?
}

async fn stream(
    reference: String,
    since: Option<String>,
    max_events: u16,
    duration: Duration,
) -> Result<()> {
    let mut client = daemon::connect(true).await?;
    if !client
        .capabilities
        .iter()
        .any(|capability| capability == "pane_events")
    {
        return Err(AppError::new(
            ErrorCode::ProtocolMismatch,
            "daemon lacks pane_events capability",
        ));
    }
    let response = client
        .request(&Request::PaneEvents {
            reference,
            since,
            max_events,
            timeout_ms: duration.as_millis() as u64,
        })
        .await?;
    if !matches!(response, Response::Ok) {
        return Err(AppError::response(response));
    }
    loop {
        let frame: EventFrame = read_message(&mut client.pipe).await?;
        let end = matches!(frame, EventFrame::End { .. });
        output::success(
            serde_json::to_value(frame).map_err(std::io::Error::other)?,
            "",
            true,
        )?;
        if end {
            return Ok(());
        }
    }
}
