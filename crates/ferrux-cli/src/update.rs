use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use windows_sys::Win32::Foundation::{SetHandleInformation, HANDLE_FLAG_INHERIT};

const SCRIPT: &str = include_str!("update.ps1");
const PREFIX: &str = "ferrux-update-";

/// The updater script on disk, locked against modification and deletion.
/// Child processes inherit the handle, so the lock outlives this process.
struct StagedScript {
    path: PathBuf,
    _lock: File,
}

impl StagedScript {
    fn create(directory: &Path) -> io::Result<Self> {
        remove_leftovers(directory);
        let path = directory.join(format!(
            "{PREFIX}{}-{}.ps1",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?
            .write_all(SCRIPT.as_bytes())?;
        const FILE_SHARE_READ: u32 = 1;
        let mut lock = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&path)?;
        // Nothing can change the file from here on, so check what was locked.
        let mut contents = String::new();
        lock.read_to_string(&mut contents)?;
        if contents != SCRIPT {
            return Err(io::Error::other("the updater script was modified"));
        }
        // SAFETY: the handle is open and owned by `lock`.
        if unsafe {
            SetHandleInformation(
                lock.as_raw_handle(),
                HANDLE_FLAG_INHERIT,
                HANDLE_FLAG_INHERIT,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { path, _lock: lock })
    }

    fn command(&self, install_dir: &Path) -> Command {
        let mut command = Command::new("powershell.exe");
        command
            .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
            .arg(&self.path)
            .arg("-InstallDir")
            .arg(install_dir)
            .arg("-ParentPid")
            .arg(std::process::id().to_string())
            .arg("-CurrentVersion")
            .arg(env!("CARGO_PKG_VERSION"));
        command
    }

    fn remove(self) {
        let Self { path, _lock } = self;
        drop(_lock);
        let _ = std::fs::remove_file(path);
    }
}

/// An installing script cannot delete itself while locked. Scripts still in
/// use are locked, so removing them here fails harmlessly.
fn remove_leftovers(directory: &Path) {
    for entry in std::fs::read_dir(directory).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(PREFIX) && name.ends_with(".ps1") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Start the embedded Windows updater. It elevates itself when needed and
/// waits for this CLI process to exit before replacing the installed files.
pub fn start_update(check_only: bool) -> io::Result<()> {
    let install_dir = std::env::current_exe()?
        .parent()
        .ok_or_else(|| io::Error::other("could not determine Ferrux install directory"))?
        .to_path_buf();
    let script = StagedScript::create(&std::env::temp_dir())?;

    // Check synchronously so an up-to-date installation needs neither a
    // helper window nor UAC. The installer must run separately so this
    // process can exit and release its executable before replacement.
    let check = script.command(&install_dir).arg("-CheckOnly").status();
    let update_available = match check.map(|status| status.code()) {
        Ok(Some(0)) => false,
        Ok(Some(10)) => true,
        result => {
            script.remove();
            result?;
            return Err(io::Error::other(
                "could not check GitHub for a Ferrux update",
            ));
        }
    };
    if !update_available || check_only {
        script.remove();
        return Ok(());
    }

    // The installer is interactive and outlives this process. Give it its own
    // console for UAC status, errors, and the completion prompt.
    const CREATE_NEW_CONSOLE: u32 = 0x10;
    let started = script
        .command(&install_dir)
        .creation_flags(CREATE_NEW_CONSOLE)
        .spawn();
    if let Err(error) = started {
        script.remove();
        return Err(error);
    }
    println!("Ferrux updater started. Follow the PowerShell window to finish.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn staged_script_cannot_be_changed_even_after_the_parent_releases_it() {
        let directory =
            std::env::temp_dir().join(format!("ferrux-staged-script-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let script = StagedScript::create(&directory).unwrap();
        let path = script.path.clone();
        let assert_locked = || {
            assert_eq!(std::fs::read_to_string(&path).unwrap(), SCRIPT);
            assert!(std::fs::write(&path, "changed").is_err());
            assert!(std::fs::remove_file(&path).is_err());
            assert!(std::fs::rename(&path, path.with_extension("moved")).is_err());
        };
        assert_locked();
        let mut child = Command::new("powershell.exe")
            .args(["-NoProfile", "-Command", "Start-Sleep 60"])
            .spawn()
            .unwrap();
        drop(script);
        assert_locked();
        child.kill().unwrap();
        child.wait().unwrap();
        remove_leftovers(&directory);
        assert!(!path.exists());
        std::fs::remove_dir(directory).unwrap();
    }
}
