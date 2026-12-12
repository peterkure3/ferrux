use std::io;
/// Start the embedded Windows updater. It elevates itself when needed and
/// waits for this CLI process to exit before replacing the installed files.
pub fn start_update(check_only: bool) -> io::Result<()> {
    let install_dir = std::env::current_exe()?
        .parent()
        .ok_or_else(|| io::Error::other("could not determine Ferrux install directory"))?
        .to_path_buf();
    let script_path = std::env::temp_dir().join(format!(
        "ferrux-update-{}-{}.ps1",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    std::fs::write(&script_path, include_str!("update.ps1"))?;

    // Check synchronously so an up-to-date installation needs neither a
    // helper window nor UAC. The installer must run separately so this
    // process can exit and release its executable before replacement.
    let check = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(&script_path)
        .arg("-InstallDir")
        .arg(&install_dir)
        .arg("-ParentPid")
        .arg(std::process::id().to_string())
        .arg("-CurrentVersion")
        .arg(env!("CARGO_PKG_VERSION"))
        .arg("-CheckOnly")
        .status();
    let update_available = match check {
        Ok(status) if status.success() => false,
        Ok(status) if status.code() == Some(10) => true,
        Ok(_) => {
            let _ = std::fs::remove_file(&script_path);
            return Err(io::Error::other(
                "could not check GitHub for a Ferrux update",
            ));
        }
        Err(error) => {
            let _ = std::fs::remove_file(&script_path);
            return Err(error);
        }
    };
    if !update_available || check_only {
        let _ = std::fs::remove_file(&script_path);
        return Ok(());
    }

    let mut installer = std::process::Command::new("powershell.exe");
    installer
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(&script_path)
        .arg("-InstallDir")
        .arg(&install_dir)
        .arg("-ParentPid")
        .arg(std::process::id().to_string())
        .arg("-CurrentVersion")
        .arg(env!("CARGO_PKG_VERSION"));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // The installer is interactive and outlives this process. Give it
        // its own console for UAC status, errors, and the completion prompt.
        installer.creation_flags(0x00000010); // CREATE_NEW_CONSOLE
    }
    let result = installer.spawn();

    match result {
        Ok(_) => {
            println!("Ferrux updater started. Follow the PowerShell window to finish.");
            Ok(())
        }
        Err(error) => {
            let _ = std::fs::remove_file(script_path);
            Err(error)
        }
    }
}
