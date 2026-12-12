use serde::{Deserialize, Serialize};

pub const MAX_EVENTS: u16 = 100;
pub const MAX_EVENT_WAIT_MS: u64 = 3_600_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PaneEvent {
    OutputChanged { bytes: usize },
    ProcessExited { exit_code: u32 },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EventFrame {
    Event {
        cursor: String,
        event: PaneEvent,
    },
    Gap {
        missed: u64,
    },
    End {
        reason: EventEnd,
        next_cursor: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventEnd {
    Limit,
    Timeout,
    ProcessExited,
    ReferenceChanged,
    TerminalClosed,
    Gap,
}
