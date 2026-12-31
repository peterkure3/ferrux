//! User settings and per-folder trust, both stored under `~/.ferrux`.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::{fs, io};

use serde::{Deserialize, Serialize};

pub const MANIFEST_FILE: &str = "ferrux.json";
const MAX_SCROLLBACK_LINES: usize = 100_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ColorMode {
    Auto,
    Rgb,
    #[serde(rename = "256")]
    Indexed,
    Mono,
}

impl ColorMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Rgb => "rgb",
            Self::Indexed => "256",
            Self::Mono => "mono",
        }
    }
}

/// Every setting, in the order it is shown.
pub const KEYS: [&str; 5] = [
    "shell",
    "scrollback_lines",
    "color_mode",
    "sidebar",
    "memory_limit_mb",
];

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub shell: String,
    pub scrollback_lines: usize,
    pub color_mode: ColorMode,
    /// Whether the sidebar is shown when a workspace opens.
    pub sidebar: bool,
    /// Zero disables the memory watchdog.
    pub memory_limit_mb: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            // Ships with every Windows install, unlike pwsh.exe.
            shell: "powershell.exe".into(),
            scrollback_lines: 10_000,
            color_mode: ColorMode::Auto,
            sidebar: true,
            memory_limit_mb: 0,
        }
    }
}

impl Config {
    /// A missing file means defaults; an invalid one is an error naming it.
    pub fn load() -> io::Result<Self> {
        Self::load_from(&config_path()?)
    }

    fn load_from(path: &Path) -> io::Result<Self> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(error),
        };
        Self::parse(path, &text)
    }

    fn parse(path: &Path, text: &str) -> io::Result<Self> {
        let invalid = |message: String| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{}: {message}", path.display()),
            )
        };
        let mut config: Self = toml::from_str(text).map_err(|e| invalid(e.to_string()))?;
        if config.shell.trim().is_empty() {
            return Err(invalid("shell must not be empty".into()));
        }
        config.scrollback_lines = config.scrollback_lines.min(MAX_SCROLLBACK_LINES);
        Ok(config)
    }
}

/// Changes one setting, keeping the rest of the file and its comments.
/// `None` returns the setting to its default. Nothing is written unless the
/// resulting file is valid.
pub fn update(key: &str, value: Option<&str>) -> io::Result<Config> {
    update_in(&config_path()?, key, value)
}

fn update_in(path: &Path, key: &str, value: Option<&str>) -> io::Result<Config> {
    let invalid = |message: String| io::Error::new(io::ErrorKind::InvalidInput, message);
    if !KEYS.contains(&key) {
        return Err(invalid(format!(
            "unknown setting {key}; choose one of: {}",
            KEYS.join(", ")
        )));
    }
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            include_str!("../../../config/default.toml").to_owned()
        }
        Err(error) => return Err(error),
    };
    let entry = value.map(|value| {
        let quoted = matches!(key, "shell" | "color_mode");
        let value = if quoted {
            toml::Value::String(value.to_owned()).to_string()
        } else {
            value.to_owned()
        };
        format!("{key} = {value}")
    });
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    // Settings are a flat list, so each one is a single `key = value` line.
    let existing = lines.iter().position(|line| {
        line.split_once('=')
            .is_some_and(|(name, _)| name.trim() == key)
    });
    match (existing, entry) {
        (Some(index), Some(entry)) => lines[index] = entry,
        (Some(index), None) => {
            lines.remove(index);
        }
        (None, Some(entry)) => lines.push(entry),
        (None, None) => {}
    }
    let mut text = lines.join("\n");
    text.push('\n');
    let config = Config::parse(path, &text)?;
    write_atomic(path, &text)?;
    Ok(config)
}

fn write_atomic(path: &Path, text: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = path.with_extension(format!("tmp-{}", std::process::id()));
    fs::write(&temporary, text)?;
    fs::rename(&temporary, path)
}

/// Finds a program the way Windows would when launching it by name.
pub fn find_program(name: &str) -> Option<PathBuf> {
    let candidates = |base: PathBuf| {
        let mut with_exe = base.clone().into_os_string();
        with_exe.push(".exe");
        [base, with_exe.into()]
            .into_iter()
            .find(|path| path.is_file())
    };
    if name.contains(['\\', '/']) {
        return candidates(name.into());
    }
    std::env::split_paths(&std::env::var_os("PATH")?)
        .find_map(|folder| candidates(folder.join(name)))
}

/// Common shells present on this machine.
pub fn installed_shells() -> Vec<&'static str> {
    [
        "powershell.exe",
        "pwsh.exe",
        "cmd.exe",
        "bash.exe",
        "nu.exe",
        "wsl.exe",
    ]
    .into_iter()
    .filter(|name| find_program(name).is_some())
    .collect()
}

/// `FERRUX_CONFIG` overrides the location, mainly for tests.
pub fn config_path() -> io::Result<PathBuf> {
    match std::env::var_os("FERRUX_CONFIG") {
        Some(path) => Ok(path.into()),
        None => Ok(home()?.join("config.toml")),
    }
}

fn home() -> io::Result<PathBuf> {
    Ok(directories::BaseDirs::new()
        .ok_or_else(|| io::Error::other("could not determine home directory"))?
        .home_dir()
        .join(".ferrux"))
}

fn trust_path() -> io::Result<PathBuf> {
    Ok(config_path()?.with_file_name("trusted.toml"))
}

/// Folder to the exact manifest text the user approved. Comparing the whole
/// text means any later edit, such as a `git pull`, needs approval again.
#[derive(Default, Serialize, Deserialize)]
struct Trusted {
    #[serde(default)]
    manifests: BTreeMap<String, String>,
}

impl Trusted {
    fn load(path: &Path) -> io::Result<Self> {
        match fs::read_to_string(path) {
            Ok(text) => toml::from_str(&text)
                .map_err(|e| io::Error::other(format!("{}: {e}", path.display()))),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error),
        }
    }
}

fn key(directory: &Path) -> io::Result<String> {
    Ok(fs::canonicalize(directory)?.to_string_lossy().into_owned())
}

pub fn trust(directory: &Path, manifest: &str) -> io::Result<()> {
    trust_in(&trust_path()?, directory, manifest)
}

pub fn is_trusted(directory: &Path, manifest: &str) -> bool {
    trust_path().is_ok_and(|path| is_trusted_in(&path, directory, manifest))
}

/// True when the folder has a manifest that will be ignored until trusted.
pub fn has_untrusted_manifest(directory: &Path) -> bool {
    fs::read_to_string(directory.join(MANIFEST_FILE))
        .is_ok_and(|manifest| !is_trusted(directory, &manifest))
}

fn trust_in(path: &Path, directory: &Path, manifest: &str) -> io::Result<()> {
    let mut trusted = Trusted::load(path)?;
    trusted
        .manifests
        .insert(key(directory)?, manifest.to_owned());
    let text = toml::to_string(&trusted).map_err(io::Error::other)?;
    write_atomic(path, &text)
}

fn is_trusted_in(path: &Path, directory: &Path, manifest: &str) -> bool {
    let (Ok(trusted), Ok(key)) = (Trusted::load(path), key(directory)) else {
        return false;
    };
    trusted.manifests.get(&key).map(String::as_str) == Some(manifest)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("ferrux-config-{name}-{}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn documented_defaults_match_the_built_in_ones() {
        let documented: Config =
            toml::from_str(include_str!("../../../config/default.toml")).unwrap();
        assert_eq!(documented, Config::default());
    }

    #[test]
    fn missing_partial_and_invalid_files_are_distinguished() {
        let path = folder("load").join("config.toml");
        let _ = fs::remove_file(&path);
        assert_eq!(Config::load_from(&path).unwrap(), Config::default());
        fs::write(&path, "shell = 'pwsh.exe'\nscrollback_lines = 999999999").unwrap();
        let config = Config::load_from(&path).unwrap();
        assert_eq!(config.shell, "pwsh.exe");
        assert_eq!(config.scrollback_lines, MAX_SCROLLBACK_LINES);
        assert_eq!(config.memory_limit_mb, 0);
        for text in ["shel = 'typo.exe'", "shell = ''", "shell ="] {
            fs::write(&path, text).unwrap();
            let error = Config::load_from(&path).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
            assert!(error.to_string().contains("config.toml"));
        }
    }

    #[test]
    fn updates_keep_comments_and_refuse_invalid_values() {
        let path = folder("update").join("config.toml");
        let _ = fs::remove_file(&path);
        let config = update_in(&path, "shell", Some(r"C:\Tools\it's nu.exe")).unwrap();
        assert_eq!(config.shell, r"C:\Tools\it's nu.exe");
        assert_eq!(Config::load_from(&path).unwrap(), config);
        assert!(fs::read_to_string(&path)
            .unwrap()
            .contains("# Ferrux settings"));

        fs::write(&path, "# mine\nsidebar=false # keep off").unwrap();
        update_in(&path, "color_mode", Some("256")).unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "# mine\nsidebar=false # keep off\ncolor_mode = \"256\"\n"
        );
        for (key, value) in [
            ("color_mode", "pink"),
            ("sidebar", "maybe"),
            ("scrollback_lines", "-1"),
            (
                "scrollback_lines",
                "5\nshell = 'injected.exe'\nsidebar = true",
            ),
            ("shell", " "),
            ("shel", "cmd.exe"),
        ] {
            let before = fs::read_to_string(&path).unwrap();
            let error = update_in(&path, key, Some(value)).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{key}={value}");
            assert_eq!(fs::read_to_string(&path).unwrap(), before);
        }
        let config = update_in(&path, "sidebar", None).unwrap();
        assert!(config.sidebar);
        assert_eq!(config.color_mode, ColorMode::Indexed);
    }

    #[test]
    fn programs_are_found_by_name_or_path() {
        let cmd = find_program("cmd").unwrap();
        assert!(find_program(cmd.to_str().unwrap()).is_some());
        assert!(installed_shells().contains(&"cmd.exe"));
        assert_eq!(find_program("ferrux-no-such-shell.exe"), None);
    }

    #[test]
    fn trust_covers_one_folder_and_one_exact_manifest() {
        let (first, second) = (folder("first"), folder("second"));
        let store = folder("store").join("trusted.toml");
        let _ = fs::remove_file(&store);
        assert!(!is_trusted_in(&store, &first, "{}"));
        trust_in(&store, &first, "{}").unwrap();
        assert!(is_trusted_in(&store, &first, "{}"));
        assert!(!is_trusted_in(&store, &first, "{\"panes\":[]}"));
        assert!(!is_trusted_in(&store, &second, "{}"));
        trust_in(&store, &second, "{}").unwrap();
        assert!(is_trusted_in(&store, &first, "{}"));
    }
}
