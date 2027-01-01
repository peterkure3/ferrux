use clap::{Args, Parser, Subcommand};
use std::time::Duration;

#[derive(Parser)]
#[command(
    name = "ferrux",
    version,
    about = "Windows terminal/workspace multiplexer",
    after_help = "Automation: ferrux pane list --json --no-start\nDiagnostics: ferrux doctor --json\nGuide: docs/agents.md\nExit codes: 0 success; 1 failure; 2 usage; 3 not found; 4 denied; 5 conflict; 6 timeout; 7 daemon/protocol."
)]
pub struct Cli {
    /// Emit one schema-versioned JSON document (help/version remain text).
    #[arg(long, global = true)]
    pub json: bool,
    /// Never start the daemon. Diagnostics always use this behavior.
    #[arg(long, global = true)]
    pub no_start: bool,
    /// Control-operation deadline, (e.g. 500ms, 10s, 1m). Defaults to 10s for control or 30s for events.
    #[arg(long, global = true, value_parser = parse_duration)]
    pub timeout: Option<Duration>,
    #[command(subcommand)]
    pub command: Commands,
}

/// An invalid settings file is reported before the value is used.
fn default_shell() -> String {
    ferrux_config::Config::load().unwrap_or_default().shell
}

#[derive(Args, Clone)]
pub struct LegacyCreate {
    /// Shell executable; no shell expression evaluation.
    #[arg(long, default_value_t = default_shell())]
    pub shell: String,
    #[arg(long, default_value_t = 120, value_parser = clap::value_parser!(u16).range(1..=1000))]
    pub cols: u16,
    #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u16).range(1..=1000))]
    pub rows: u16,
}

#[derive(Args)]
pub struct Open {
    #[arg(default_value = "default")]
    pub name: String,
    /// Shell for new panes; saved panes retain their shells.
    #[arg(long, default_value_t = default_shell())]
    pub shell: String,
}

#[derive(Subcommand)]
pub enum Commands {
    /// Pane operations. Example: ferrux pane list --json --no-start
    Pane {
        #[command(subcommand)]
        command: Pane,
    },
    /// Saved layout operations. Example: ferrux workspace list --json
    Workspace {
        #[command(subcommand)]
        command: Workspace,
    },
    /// Inspect or stop the running daemon; never starts one.
    Daemon {
        #[command(subcommand)]
        command: Daemon,
    },
    /// Show or change settings. Example: ferrux config set shell pwsh.exe
    Config {
        #[command(subcommand)]
        command: Option<Config>,
    },
    /// Approve this folder's ferrux.json so the daemon may launch its panes.
    Trust,
    /// Check sibling binaries, endpoint and protocol without starting processes.
    Doctor,
    /// Legacy spelling of pane create. Example: ferrux new --shell cmd.exe --json
    New(LegacyCreate),
    /// Legacy spelling of pane list. Example: ferrux ls --json
    Ls,
    /// Legacy spelling of pane attach (interactive).
    Attach { id: u64 },
    /// Legacy spelling of pane view (interactive).
    View { id: u64 },
    /// Legacy spelling of pane kill; immediately stops the pane.
    KillPane { id: u64 },
    /// Legacy spelling of workspace open (interactive).
    Open(Open),
    /// Legacy spelling of workspace list (saved layouts, not live workspaces).
    Workspaces,
    /// Interactive updater; JSON and noninteractive use are unsupported.
    Update {
        /// Check for an update without installing. Example: ferrux update --check
        #[arg(long)]
        check: bool,
    },
}

#[derive(Args, Clone)]
pub struct Launch {
    #[command(flatten)]
    pub base: LegacyCreate,
    /// Existing directory; defaults to the caller's current directory.
    #[arg(long)]
    pub cwd: Option<std::path::PathBuf>,
    /// One executable argument per flag. Never evaluated as a shell expression.
    #[arg(long = "arg", allow_hyphen_values = true)]
    pub args: Vec<String>,
}

#[derive(Subcommand)]
pub enum Pane {
    /// Create a pane. Example: ferrux pane create --shell cmd.exe --json
    Create {
        #[command(flatten)]
        spec: Launch,
        /// Scoped INSTANCE/KEY, returned in the receipt; reuse only for identical input.
        #[arg(long)]
        request_id: Option<String>,
    },
    /// Atomically create/reuse a named pane in this daemon instance.
    Ensure {
        #[arg(long)]
        name: String,
        #[command(flatten)]
        spec: Launch,
    },
    /// Bounded sorted list. Example: ferrux pane list --running --limit 10 --json
    List {
        #[arg(long, value_parser = ["codex", "claude_code", "unknown"])]
        agent: Option<String>,
        #[arg(long)]
        running: bool,
        #[arg(long, default_value_t = 50, value_parser = clap::value_parser!(u16).range(1..=100))]
        limit: u16,
        #[arg(long)]
        cursor: Option<String>,
        /// Bare qualified references, one per line; incompatible with --json.
        #[arg(long, short)]
        quiet: bool,
    },
    /// Inspect a qualified reference from create/list.
    Inspect {
        #[arg(value_parser = parse_reference)]
        reference: String,
    },
    /// Read plain terminal state without attaching. Example: ferrux pane capture REF --json
    Capture {
        #[arg(value_parser = parse_reference)]
        reference: String,
        /// Last N retained lines, including scrollback (maximum 1000).
        #[arg(long, value_parser = clap::value_parser!(u16).range(1..=1000))]
        tail: Option<u16>,
        #[arg(long, default_value_t = 65536, value_parser = clap::value_parser!(u32).range(1..=65536))]
        max_bytes: u32,
    },
    /// Stream bounded JSONL output-change and process-exit events.
    Events {
        #[arg(value_parser = parse_reference)]
        reference: String,
        #[arg(long, default_value = "jsonl", value_parser = ["jsonl"])]
        output: String,
        /// Resume after a cursor from capture or a previous stream.
        #[arg(long)]
        since: Option<String>,
        #[arg(long, default_value_t = 100, value_parser = clap::value_parser!(u16).range(1..=100))]
        max_events: u16,
    },
    /// Read <=16 KiB UTF-8 from stdin and write once. No implicit Enter.
    Write {
        #[arg(value_parser = parse_reference)]
        reference: String,
        /// Explicitly consume stdin. Example: Get-Content -Raw input.txt | ferrux pane write REF --stdin --json
        #[arg(long, required = true)]
        stdin: bool,
        #[arg(long)]
        enter: bool,
        /// Explicitly allow input alongside interactive attachments.
        #[arg(long)]
        shared_input: bool,
        /// literal preserves bytes; paste normalizes newlines and honors bracketed paste.
        #[arg(long, default_value = "literal", value_parser = ["literal", "paste"])]
        mode: String,
        #[arg(long)]
        request_id: Option<String>,
    },
    /// Preview/apply a stop. Example: ferrux pane kill REF --dry-run --json
    Kill {
        #[arg(value_parser = parse_reference)]
        reference: String,
        #[arg(long, conflicts_with = "yes")]
        dry_run: bool,
        /// Apply without a confirmation prompt.
        #[arg(long)]
        yes: bool,
        /// Missing pane in this instance is a successful no-op.
        #[arg(long)]
        if_exists: bool,
    },
    /// Attach raw terminal I/O (interactive). Example: ferrux pane attach 1
    Attach { id: u64 },
    /// Render a live terminal view (interactive). Example: ferrux pane view 1
    View { id: u64 },
}

fn parse_reference(value: &str) -> Result<String, String> {
    value
        .parse::<ferrux_ipc::PaneReference>()
        .map_err(|e| e.to_string())?;
    Ok(value.to_owned())
}

#[derive(Subcommand)]
pub enum Workspace {
    /// List saved layouts, not live daemon sessions. Example: ferrux workspace list --json
    List,
    /// Open/resume a layout in the TUI. Example: ferrux workspace open default
    Open(Open),
}

#[derive(Subcommand)]
pub enum Config {
    /// Show every setting, the file it comes from and the shells found here.
    Show,
    /// Change one setting. Example: ferrux config set shell pwsh.exe
    Set {
        #[arg(value_parser = ferrux_config::KEYS)]
        key: String,
        #[arg(allow_hyphen_values = true)]
        value: String,
    },
    /// Return one setting to its default. Example: ferrux config unset shell
    Unset {
        #[arg(value_parser = ferrux_config::KEYS)]
        key: String,
    },
}

#[derive(Subcommand)]
pub enum Daemon {
    /// Check the running daemon without starting it. Example: ferrux daemon status --json
    Status,
    /// Stop the daemon. Refused while panes are running unless --yes is given.
    Stop {
        /// Also stop every running pane.
        #[arg(long)]
        yes: bool,
    },
}

impl Commands {
    pub fn normalize(self) -> Self {
        match self {
            Self::Pane {
                command: Pane::Attach { id },
            } => Self::Attach { id },
            Self::Pane {
                command: Pane::View { id },
            } => Self::View { id },
            Self::Workspace { command } => match command {
                Workspace::List => Self::Workspaces,
                Workspace::Open(args) => Self::Open(args),
            },
            other => other,
        }
    }
}

fn parse_duration(value: &str) -> Result<Duration, String> {
    let (number, multiplier) = if let Some(n) = value.strip_suffix("ms") {
        (n, 1)
    } else if let Some(n) = value.strip_suffix('s') {
        (n, 1000)
    } else if let Some(n) = value.strip_suffix('m') {
        (n, 60_000)
    } else {
        return Err("use a duration such as 500ms, 10s or 1m".into());
    };
    let millis = number
        .parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(multiplier))
        .filter(|n| *n > 0 && *n <= 3_600_000)
        .ok_or("timeout must be greater than zero and at most 1h")?;
    Ok(Duration::from_millis(millis))
}
