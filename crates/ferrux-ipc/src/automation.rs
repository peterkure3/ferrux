use serde::{Deserialize, Serialize};
use std::io;

pub const MAX_CAPTURE_BYTES: u32 = 65_536;
pub const MAX_INPUT_BYTES: usize = 16_384;
pub const MAX_PAGE_SIZE: u16 = 100;
pub const MUTATION_CACHE_SIZE: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchSpec {
    pub shell: String,
    pub args: Vec<String>,
    pub cwd: String,
    pub cols: u16,
    pub rows: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneDetails {
    pub reference: String,
    pub instance_id: String,
    pub id: u64,
    pub generation: u64,
    pub name: Option<String>,
    pub shell: String,
    pub args: Vec<String>,
    pub cwd: Option<String>,
    pub cols: u16,
    pub rows: u16,
    pub running: bool,
    pub agent_kind: Option<String>,
    pub agent_evidence: String,
    pub task_state: Option<String>,
    pub input_clients: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum InputMode {
    #[default]
    Literal,
    Paste,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AutomationRequest {
    Create {
        spec: LaunchSpec,
        request_id: String,
    },
    Ensure {
        name: String,
        spec: LaunchSpec,
    },
    List {
        agent: Option<String>,
        running: bool,
        limit: u16,
        cursor: Option<String>,
    },
    Inspect {
        reference: String,
    },
    Capture {
        reference: String,
        tail: Option<u16>,
        max_bytes: u32,
    },
    Write {
        reference: String,
        text: String,
        enter: bool,
        shared_input: bool,
        mode: InputMode,
        request_id: String,
    },
    Kill {
        reference: String,
        dry_run: bool,
        if_exists: bool,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AutomationResult {
    Created {
        #[serde(flatten)]
        pane: Box<PaneDetails>,
        changed: bool,
        request_id: Option<String>,
    },
    Page {
        panes: Vec<PaneDetails>,
        next_cursor: Option<String>,
        instance_id: String,
    },
    Pane {
        #[serde(flatten)]
        pane: Box<PaneDetails>,
    },
    Capture {
        reference: String,
        text: String,
        cols: u16,
        rows: u16,
        captured_at_unix_ms: u64,
        scope: String,
        truncated: bool,
        history_limit_reached: bool,
        event_cursor: String,
    },
    Written {
        reference: String,
        request_id: String,
        bytes_accepted: usize,
        deduplicated: bool,
    },
    Killed {
        reference: String,
        killed: bool,
        dry_run: bool,
        pane: Option<Box<PaneDetails>>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneReference {
    pub instance_id: String,
    pub id: u64,
    pub generation: u64,
}

impl std::str::FromStr for PaneReference {
    type Err = io::Error;
    fn from_str(value: &str) -> io::Result<Self> {
        if value.len() > 80 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "qualified reference is too long",
            ));
        }
        let parts: Vec<_> = value.split('/').collect();
        let invalid =
            || {
                io::Error::new(io::ErrorKind::InvalidInput,
            "expected a qualified INSTANCE/PANE/GENERATION reference from pane list or create")
            };
        if parts.len() != 3 || !valid_instance(parts[0]) {
            return Err(invalid());
        }
        let id = parts[1]
            .parse::<u64>()
            .ok()
            .filter(|id| *id > 0)
            .ok_or_else(invalid)?;
        let generation = parts[2]
            .parse::<u64>()
            .ok()
            .filter(|n| *n > 0)
            .ok_or_else(invalid)?;
        Ok(Self {
            instance_id: parts[0].into(),
            id,
            generation,
        })
    }
}

pub fn valid_instance(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(i, c)| {
            if [8, 13, 18, 23].contains(&i) {
                c == b'-'
            } else {
                c.is_ascii_hexdigit()
            }
        })
}

pub fn validate_name(name: &str) -> io::Result<()> {
    if name.is_empty()
        || name.len() > 80
        || name == "."
        || name == ".."
        || !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_ .".contains(&c))
        || name.ends_with(['.', ' '])
        || name.starts_with(' ')
    {
        return Err(io::Error::new(io::ErrorKind::InvalidInput,
            "name must be 1-80 ASCII letters, numbers, spaces, dots, hyphens or underscores, without leading/trailing spaces or trailing dots"));
    }
    Ok(())
}

pub fn validate_workspace_name(name: &str) -> io::Result<()> {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    let reserved = ["CON", "PRN", "AUX", "NUL"].contains(&stem.as_str())
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && matches!(stem.as_bytes()[3], b'1'..=b'9'));
    if name.is_empty()
        || name.len() > 160
        || name == "."
        || name == ".."
        || reserved
        || name.ends_with(['.', ' '])
        || name
            .chars()
            .any(|c| c.is_control() || "\\/:*?\"<>|".contains(c))
    {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "workspace name must be a safe single Windows filename, without traversal, reserved names, trailing dots or spaces"));
    }
    Ok(())
}

pub fn validate_launch_spec(spec: &mut LaunchSpec) -> io::Result<()> {
    let invalid = |message: &str| io::Error::new(io::ErrorKind::InvalidInput, message);
    if spec.shell.is_empty()
        || spec.shell.contains('\0')
        || spec.args.iter().any(|s| s.contains('\0'))
        || spec.args.len() > 64
        || spec.shell.len() + spec.args.iter().map(String::len).sum::<usize>() > MAX_INPUT_BYTES
        || spec.cols == 0
        || spec.rows == 0
        || spec.cols > 1000
        || spec.rows > 1000
        || u32::from(spec.cols) * u32::from(spec.rows) > 40_000
    {
        return Err(invalid("invalid launch spec: require executable, up to 64 arguments/16 KiB, dimensions 1-1000 and at most 40000 cells"));
    }
    let cwd = std::fs::canonicalize(&spec.cwd)?;
    if !cwd.is_dir() {
        return Err(invalid("cwd must be an existing directory"));
    }
    spec.cwd = plain_path(&cwd.to_string_lossy());
    Ok(())
}

/// `canonicalize` returns verbatim `\\?\` paths on Windows. cmd.exe rejects
/// those as a working directory and silently starts in the Windows directory.
pub fn plain_path(path: &str) -> String {
    if let Some(share) = path.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{share}");
    }
    match path.strip_prefix(r"\\?\") {
        Some(drive) if drive.as_bytes().get(1) == Some(&b':') => drive.to_owned(),
        _ => path.to_owned(),
    }
}

#[cfg(test)]
mod automation_tests {
    use super::*;
    #[test]
    fn working_directories_are_usable_by_cmd() {
        assert_eq!(plain_path(r"\\?\C:\repo"), r"C:\repo");
        assert_eq!(plain_path(r"\\?\UNC\host\share"), r"\\host\share");
        assert_eq!(plain_path(r"C:\repo"), r"C:\repo");
        // Volume GUID paths have no drive-letter spelling to fall back to.
        assert_eq!(plain_path(r"\\?\Volume{1}\x"), r"\\?\Volume{1}\x");
    }
    #[test]
    fn references_require_instance_and_generation_and_workspace_paths_are_confined() {
        assert!("11111111-1111-4111-8111-111111111111/1/2"
            .parse::<PaneReference>()
            .is_ok());
        for reference in ["1", "uuid/1/1", "11111111-1111-4111-8111-111111111111/0/1"] {
            assert!(reference.parse::<PaneReference>().is_err());
        }
        for name in [
            "../outside",
            "..",
            "C:\\outside",
            "CON",
            "con.txt",
            "LPT1",
            "trailing.",
            "x/y",
        ] {
            assert!(
                validate_workspace_name(name).is_err(),
                "accepted unsafe name {name:?}"
            );
        }
        assert!(validate_workspace_name("\u{5de5}\u{7a0b} workspace").is_ok());
    }
}
