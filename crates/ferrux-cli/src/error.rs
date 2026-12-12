use ferrux_ipc::{ErrorCode, Response};
use serde::Serialize;
use std::io;

#[derive(Debug, Serialize)]
pub struct AppError {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
    pub code: ErrorCode,
    pub message: String,
    pub retryable: bool,
    pub suggestion: &'static str,
}

impl AppError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        let suggestion = match code {
            ErrorCode::InvalidInput => "Run the command with --help and correct its arguments.",
            ErrorCode::NotFound => "Check the resource or executable path; use ferrux pane list --json for pane IDs.",
            ErrorCode::PermissionDenied => "Check Windows access permissions for this resource.",
            ErrorCode::Conflict => "Inspect the resource before choosing a different target.",
            ErrorCode::Timeout => "Inspect state before retrying: a timed-out mutation may already have completed.",
            ErrorCode::DaemonUnavailable => "Run ferrux doctor --json; start Ferrux explicitly or omit --no-start.",
            ErrorCode::ProtocolMismatch => "Close active sessions when convenient, then install matching CLI and daemon binaries and restart the daemon.",
            ErrorCode::Failure => "Inspect the error and run ferrux doctor --json.",
        };
        Self {
            details: None,
            code,
            message: message.into(),
            retryable: false,
            suggestion,
        }
    }
    pub fn exit_code(&self) -> i32 {
        match self.code {
            ErrorCode::Failure => 1,
            ErrorCode::InvalidInput => 2,
            ErrorCode::NotFound => 3,
            ErrorCode::PermissionDenied => 4,
            ErrorCode::Conflict => 5,
            ErrorCode::Timeout => 6,
            ErrorCode::DaemonUnavailable | ErrorCode::ProtocolMismatch => 7,
        }
    }
    pub fn response(response: Response) -> Self {
        match response {
            Response::Error { message, code } => {
                Self::new(code.unwrap_or(ErrorCode::Failure), message)
            }
            other => Self::new(
                ErrorCode::ProtocolMismatch,
                format!("unexpected daemon response: {other:?}"),
            ),
        }
    }
}

impl From<io::Error> for AppError {
    fn from(error: io::Error) -> Self {
        Self::new(ErrorCode::from_io(&error), error.to_string())
    }
}

pub type Result<T> = std::result::Result<T, AppError>;
