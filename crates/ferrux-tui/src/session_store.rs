use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use ferrux_core::domain::workspace::Workspace;
use ferrux_core::ports::session_store::SessionStore;
use serde::{Deserialize, Serialize};

/// Saves/loads `Workspace` layouts as TOML files under
/// `~/.ferrux/sessions/<name>.toml`, matching the `~/.ferrux/config.toml`
/// convention.
pub struct TomlSessionStore {
    dir: PathBuf,
}

/// The panes a workspace is using right now, as opposed to its saved layout.
/// Pane IDs are only valid for the daemon run named by `instance_id`.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveWorkspace {
    pub instance_id: String,
    pub workspace: Workspace,
}

impl TomlSessionStore {
    fn live_path(&self, name: &str) -> io::Result<PathBuf> {
        ferrux_ipc::validate_workspace_name(name)?;
        Ok(self.dir.join("live").join(format!("{name}.toml")))
    }

    pub fn save_live(&self, live: &LiveWorkspace) -> io::Result<()> {
        write_atomic(&self.live_path(&live.workspace.name)?, live)
    }

    /// Missing or unreadable state only means there is nothing to resume.
    pub fn load_live(&self, name: &str) -> Option<LiveWorkspace> {
        let contents = fs::read_to_string(self.live_path(name).ok()?).ok()?;
        toml::from_str(&contents).ok()
    }

    pub fn clear_live(&self, name: &str) -> io::Result<()> {
        match fs::remove_file(self.live_path(name)?) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }

    pub fn new() -> io::Result<Self> {
        if let Some(directory) = std::env::var_os("FERRUX_SESSION_DIR") {
            return Self::with_dir(PathBuf::from(directory));
        }
        let home = directories::BaseDirs::new()
            .ok_or_else(|| io::Error::other("could not determine home directory"))?
            .home_dir()
            .to_path_buf();
        Self::with_dir(home.join(".ferrux").join("sessions"))
    }

    fn with_dir(dir: PathBuf) -> io::Result<Self> {
        fs::create_dir_all(&dir)?;
        Ok(Self { dir })
    }

    fn path_for(&self, name: &str) -> io::Result<PathBuf> {
        ferrux_ipc::validate_workspace_name(name)?;
        Ok(self.dir.join(format!("{name}.toml")))
    }
}

/// Replaces the file in one step, so a crash cannot leave a truncated layout.
fn write_atomic(path: &Path, value: &impl Serialize) -> io::Result<()> {
    let text = toml::to_string_pretty(value).map_err(io::Error::other)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = path.with_extension(format!("tmp-{}", std::process::id()));
    fs::write(&temporary, text)?;
    fs::rename(&temporary, path).inspect_err(|_| {
        let _ = fs::remove_file(&temporary);
    })
}

impl SessionStore for TomlSessionStore {
    type Error = io::Error;

    fn save(&self, workspace: &Workspace) -> Result<(), Self::Error> {
        write_atomic(&self.path_for(&workspace.name)?, workspace)
    }

    fn load(&self, name: &str) -> Result<Workspace, Self::Error> {
        let contents = fs::read_to_string(self.path_for(name)?)?;
        toml::from_str(&contents).map_err(io::Error::other)
    }

    fn list(&self) -> Result<Vec<String>, Self::Error> {
        let mut names = Vec::new();
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) == Some("toml") {
                if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                    names.push(stem.to_string());
                }
            }
        }
        names.sort();
        Ok(names)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrux_core::domain::workspace::{PaneId, PaneRecord, SplitDirection, SplitNode};

    fn temp_store() -> TomlSessionStore {
        let dir = std::env::temp_dir().join(format!(
            "ferrux-session-store-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        TomlSessionStore::with_dir(dir).unwrap()
    }

    fn sample_workspace() -> Workspace {
        Workspace {
            name: "roundtrip".to_string(),
            root: Some(SplitNode::Split {
                direction: SplitDirection::Vertical,
                ratio_percent: 50,
                first: Box::new(SplitNode::Leaf(PaneId(1))),
                second: Box::new(SplitNode::Leaf(PaneId(2))),
            }),
            panes: vec![
                PaneRecord {
                    id: PaneId(1),
                    shell: "cmd.exe".to_string(),
                },
                PaneRecord {
                    id: PaneId(2),
                    shell: "pwsh.exe".to_string(),
                },
            ],
        }
    }

    #[test]
    fn save_then_load_round_trips_the_workspace() {
        let store = temp_store();
        let workspace = sample_workspace();

        store.save(&workspace).unwrap();
        let loaded = store.load(&workspace.name).unwrap();

        assert_eq!(loaded, workspace);
    }

    #[test]
    fn list_returns_saved_workspace_names() {
        let store = temp_store();
        store.save(&sample_workspace()).unwrap();

        let mut other = sample_workspace();
        other.name = "another".to_string();
        store.save(&other).unwrap();

        assert_eq!(store.list().unwrap(), vec!["another", "roundtrip"]);
    }

    #[test]
    fn live_state_is_separate_from_saved_layouts() {
        let store = temp_store();
        let live = LiveWorkspace {
            instance_id: "instance".into(),
            workspace: sample_workspace(),
        };
        assert_eq!(store.load_live("roundtrip"), None);
        store.save_live(&live).unwrap();
        store.save_live(&live).unwrap(); // Replaces an existing file.
        assert_eq!(store.load_live("roundtrip"), Some(live));
        assert!(store.list().unwrap().is_empty());
        assert!(store.load("roundtrip").is_err());
        assert_eq!(fs::read_dir(store.dir.join("live")).unwrap().count(), 1);
        store.clear_live("roundtrip").unwrap();
        store.clear_live("roundtrip").unwrap();
        assert_eq!(store.load_live("roundtrip"), None);
    }

    #[test]
    fn load_missing_workspace_errors() {
        let store = temp_store();
        assert!(store.load("does-not-exist").is_err());
    }
}
