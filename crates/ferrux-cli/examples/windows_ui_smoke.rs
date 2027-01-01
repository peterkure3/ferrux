//! Real Windows ConPTY interaction test, independent of the desktop capture API.
//! cargo run -p ferrux-cli --example windows_ui_smoke -- target/release target/ui-smoke
use ferrux_term::Emulator;
use ferrux_tui::clipboard;
use portable_pty::{native_pty_system, CommandBuilder, PtySize};
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

struct Daemon(Child);
struct ClipboardText(String);
impl Drop for ClipboardText {
    fn drop(&mut self) {
        let _ = clipboard::write_text(&self.0);
    }
}
impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn wait_for(
    screen: &Mutex<Emulator>,
    label: &str,
    mut check: impl FnMut(&str) -> bool,
) -> io::Result<String> {
    let start = Instant::now();
    loop {
        let emulator = screen.lock().unwrap();
        let text = emulator
            .screen()
            .rows(0, emulator.screen().size().1)
            .collect::<Vec<_>>()
            .join("\n");
        drop(emulator);
        if check(&text) {
            return Ok(text);
        }
        if start.elapsed() > Duration::from_secs(20) {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("{label}:\n{text}"),
            ));
        }
        std::thread::sleep(Duration::from_millis(40));
    }
}

fn wait_for_highlight(screen: &Mutex<Emulator>, selected: bool) -> io::Result<()> {
    let start = Instant::now();
    loop {
        let emulator = screen.lock().unwrap();
        let grid = emulator.screen();
        let matches = grid
            .cell(7, 34)
            .is_some_and(|cell| cell.inverse() == selected)
            && grid
                .cell(7, 42)
                .is_some_and(|cell| cell.inverse() == selected)
            && grid.cell(7, 43).is_some_and(|cell| !cell.inverse())
            && grid.cell(7, 94).is_some_and(|cell| !cell.inverse());
        drop(emulator);
        if matches {
            return Ok(());
        }
        if start.elapsed() > Duration::from_secs(5) {
            return Err(io::Error::other(format!(
                "mouse highlight did not become {selected}"
            )));
        }
        std::thread::sleep(Duration::from_millis(40));
    }
}

fn text_position(screen: &Mutex<Emulator>, text: &str) -> io::Result<(u16, u16)> {
    let emulator = screen.lock().unwrap();
    let grid = emulator.screen();
    let (rows, cols) = grid.size();
    for row in 0..rows {
        for col in 0..cols.saturating_sub(text.len() as u16) {
            if text.chars().enumerate().all(|(offset, character)| {
                grid.cell(row, col + offset as u16)
                    .is_some_and(|cell| cell.contents() == character.to_string())
            }) {
                return Ok((col + 1, row + 1)); // SGR mouse coordinates are one-based.
            }
        }
    }
    Err(io::Error::other("test text not found in terminal grid"))
}

fn reopen(binary: &Path, sessions: &Path, output: &Path) -> io::Result<()> {
    let pty = native_pty_system()
        .openpty(PtySize {
            rows: 40,
            cols: 120,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(io::Error::other)?;
    let mut command = CommandBuilder::new(binary.join("ferrux.exe"));
    command.args(["open", "review"]);
    command.cwd(std::env::current_dir()?);
    command.env("FERRUX_SESSION_DIR", sessions);
    command.env("TERM", "xterm-256color");
    let mut child = pty.slave.spawn_command(command).map_err(io::Error::other)?;
    drop(pty.slave);
    let mut reader = pty.master.try_clone_reader().map_err(io::Error::other)?;
    let mut writer = pty.master.take_writer().map_err(io::Error::other)?;
    let screen = Arc::new(Mutex::new(Emulator::new(40, 120, 0)));
    let parser = screen.clone();
    std::thread::spawn(move || {
        let mut buffer = [0u8; 16384];
        while let Ok(count @ 1..) = reader.read(&mut buffer) {
            parser.lock().unwrap().process(&buffer[..count]);
        }
    });
    writer.write_all(b"\x1b[1;1R")?;
    let text = wait_for(&screen, "resumed workspace", |text| {
        text.contains("Connected") && text.contains("SESSIONS (1)")
    });
    if let Ok(text) = &text {
        fs::write(output.join("resumed.txt"), text)?;
    }
    // Output from before the reopen must still be there to scroll to.
    let text = text.and_then(|_| {
        for _ in 0..30 {
            writer.write_all(b"\x1b[<64;35;8M")?;
        }
        wait_for(&screen, "history after reopening", |text| {
            text.contains("SCROLL +") && text.contains("FX_KEPT_5 ")
        })
    });
    writer.write_all(b"\x11")?;
    let start = Instant::now();
    while child.try_wait().map_err(io::Error::other)?.is_none() {
        if start.elapsed() > Duration::from_secs(5) {
            let _ = child.kill();
            return Err(io::Error::other("resumed UI did not detach"));
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    text.map(drop)
}

#[tokio::main]
async fn main() -> io::Result<()> {
    // Restore the prior clipboard text even if an interaction assertion fails.
    let _clipboard_text = ClipboardText(clipboard::read_text()?);
    let mut arguments = std::env::args().skip(1);
    let binary = PathBuf::from(arguments.next().expect("binary directory")).canonicalize()?;
    let output = PathBuf::from(arguments.next().expect("output directory"));
    fs::create_dir_all(&output)?;
    let output = output.canonicalize()?;
    let sessions = output.join("sessions");
    fs::create_dir_all(&sessions)?;
    fs::write(
        sessions.join("review.toml"),
        r#"name = "review"
root = { Split = { direction = "Vertical", ratio_percent = 50, first = { Leaf = 1 }, second = { Leaf = 2 } } }
[[panes]]
id = 1
shell = "powershell.exe"
[[panes]]
id = 2
shell = "cmd.exe"
"#,
    )?;
    let endpoint = format!(r"\\.\pipe\ferrux-ui-smoke-{}", std::process::id());
    // This standalone test process owns its environment and all child processes.
    std::env::set_var("FERRUX_PIPE_NAME", &endpoint);
    let mut command = Command::new(binary.join("ferrux-daemon.exe"));
    command.stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    let _daemon = Daemon(command.spawn()?);
    ferrux_tui::daemon_client::list_panes().await?;
    let pty = native_pty_system()
        .openpty(PtySize {
            rows: 48,
            cols: 160,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(io::Error::other)?;
    let mut command = CommandBuilder::new(binary.join("ferrux.exe"));
    command.args(["open", "review"]);
    command.cwd(std::env::current_dir()?);
    command.env("FERRUX_SESSION_DIR", &sessions);
    command.env("FERRUX_COLOR_MODE", "rgb");
    // The automation host may advertise TERM=dumb / NO_COLOR. This test
    // emulates an ANSI terminal and needs style output to verify selection.
    command.env("TERM", "xterm-256color");
    command.env("NO_COLOR", "");
    let mut child = pty.slave.spawn_command(command).map_err(io::Error::other)?;
    drop(pty.slave);
    let mut reader = pty.master.try_clone_reader().map_err(io::Error::other)?;
    let mut writer = pty.master.take_writer().map_err(io::Error::other)?;
    let screen = Arc::new(Mutex::new(Emulator::new(48, 160, 0)));
    let parser = screen.clone();
    let captured = Arc::new(Mutex::new(Vec::new()));
    let raw = captured.clone();
    std::thread::spawn(move || {
        let mut buffer = [0u8; 16384];
        while let Ok(count) = reader.read(&mut buffer) {
            if count == 0 {
                break;
            }
            let mut raw = raw.lock().unwrap();
            if raw.len() + count <= 1024 * 1024 {
                raw.extend_from_slice(&buffer[..count]);
            }
            drop(raw);
            parser.lock().unwrap().process(&buffer[..count]);
        }
    });
    let result = (|| -> io::Result<()> {
        // A headless terminal host must answer ConPTY's initial cursor query.
        let start = Instant::now();
        while !captured
            .lock()
            .unwrap()
            .windows(4)
            .any(|bytes| bytes == b"\x1b[6n")
        {
            if start.elapsed() > Duration::from_secs(5) {
                return Err(io::Error::other("missing ConPTY cursor query"));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        writer.write_all(b"\x1b[1;1R")?;
        let initial = wait_for(&screen, "initial real shells", |text| {
            text.contains("Connected")
                && text.contains("powershell.exe")
                && text.contains("cmd.exe")
                && text.contains("PS ")
        })?;
        fs::write(output.join("160x48.txt"), initial)?;
        writer.write_all(b"\x0f")?; // Existing Ctrl+O focus cycle.
        wait_for(&screen, "keyboard focus", |text| {
            text.lines().nth(2).is_some_and(|line| {
                line.find("ACTIVE")
                    .is_some_and(|i| line[..i].chars().count() > 94)
            })
        })?;
        writer.write_all(b"echo FERRUX_CMD_%OS%\r")?;
        wait_for(&screen, "CMD input routing", |text| {
            text.contains("FERRUX_CMD_Windows_NT")
        })?;
        writer.write_all(b"\x1b[<0;35;8M\x1b[<0;35;8m")?;
        wait_for(&screen, "mouse focus", |text| {
            text.lines().nth(2).is_some_and(|line| {
                line.find("ACTIVE")
                    .is_some_and(|i| line[..i].chars().count() < 94)
            })
        })?;
        writer.write_all(b"Write-Output ('FERRUX_'+'INPUT_OK')\r")?;
        wait_for(&screen, "PowerShell input routing", |text| {
            text.contains("FERRUX_INPUT_OK")
        })?;
        // SGR press, left drag, release: verify the host-visible cell styles,
        // including persistence after release and clearing on keyboard input.
        writer.write_all(b"\x1b[<0;35;8M\x1b[<32;43;8M\x1b[<0;43;8m")?;
        wait_for_highlight(&screen, true)?;
        writer.write_all(b"\r")?;
        wait_for_highlight(&screen, false)?;
        let (column, row) = text_position(&screen, "FERRUX_INPUT_OK")?;
        let end = column + "FERRUX_INPUT_OK".len() as u16 - 1;
        writer.write_all(format!("\x1b[<0;{column};{row}M\x1b[<32;{end};{row}M\x1b[<0;{end};{row}m\x1b[<2;{column};{row}M\x1b[<2;{column};{row}m").as_bytes())?;
        wait_for(&screen, "right click copy", |text| {
            text.contains("Copied to clipboard")
        })?;
        assert_eq!(clipboard::read_text()?, "FERRUX_INPUT_OK");
        clipboard::write_text("echo FERRUX_CLIPBOARD_%OS%")?;
        // Chrome must not paste into the currently focused shell.
        writer.write_all(b"\x1b[<2;5;7M\x1b[<2;5;7m\x1b[<2;95;8M\x1b[<2;95;8m")?;
        std::thread::sleep(Duration::from_millis(100));
        {
            let emulator = screen.lock().unwrap();
            assert!(!emulator
                .screen()
                .contents()
                .contains("echo FERRUX_CLIPBOARD"));
        }
        // Paste into the other pane: focus follows that target, with no implicit Enter.
        writer.write_all(b"\x1b[<2;100;10M\x1b[<2;100;10m")?;
        wait_for(&screen, "right click paste into CMD", |text| {
            text.contains("echo FERRUX_CLIPBOARD_%OS%")
        })?;
        assert!(!screen
            .lock()
            .unwrap()
            .screen()
            .contents()
            .contains("FERRUX_CLIPBOARD_Windows_NT"));
        writer.write_all(b"\r")?;
        wait_for(
            &screen,
            "pasted command executes only after Enter",
            |text| text.contains("FERRUX_CLIPBOARD_Windows_NT"),
        )?;
        // Exercise native Unicode clipboard round-tripping and PowerShell paste.
        clipboard::write_text("Write-Output ('FX_'+[char]0x754C+'_PASTE')")?;
        writer.write_all(b"\x1b[<2;35;15M\x1b[<2;35;15m")?;
        wait_for(&screen, "right click paste into PowerShell", |text| {
            text.contains("[char]0x754C")
        })?;
        writer.write_all(b"\r")?;
        wait_for(&screen, "PowerShell pasted input", |text| {
            text.contains("FX_界_PASTE")
        })?;
        clipboard::write_text("界e\u{301}\nsecond line")?;
        assert_eq!(clipboard::read_text()?, "界e\u{301}\r\nsecond line");
        writer.write_all(b"0..89 | ForEach-Object { 'FX_HISTORY_{0:D3}' -f $_ }; Write-Output ('FX_'+'HISTORY_DONE')\r")?;
        wait_for(&screen, "long output", |text| {
            text.contains("FX_HISTORY_DONE")
        })?;
        for _ in 0..20 {
            writer.write_all(b"\x1b[<64;35;8M")?;
        }
        let history = wait_for(&screen, "mouse scrollback", |text| {
            text.contains("SCROLL +") && text.contains("FX_HISTORY_010")
        })?;
        fs::write(output.join("scrollback.txt"), history)?;
        writer.write_all(b"\x1b[1;2F")?; // Shift+End returns to live output.
        wait_for(&screen, "return to live", |text| {
            !text.contains("SCROLL +") && text.contains("FX_HISTORY_DONE")
        })?;
        writer.write_all(b"\x1b[5;2~")?;
        wait_for(&screen, "keyboard scrollback", |text| {
            text.contains("SCROLL +")
        })?;
        writer.write_all(b"\r")?;
        wait_for(&screen, "typing returns to live", |text| {
            !text.contains("SCROLL +") && text.contains("FX_HISTORY_DONE")
        })?;
        // Codex and similar agents scroll their transcript above a fixed prompt.
        writer.write_all(br#"$e=[char]27; $h=[Console]::WindowHeight; [Console]::Write("$e[2J$e[$h;1HPROMPT$e[1;$($h-1)r$e[1;1H"); 1..90 | ForEach-Object { [Console]::Write("FX_AGENT_$_ `r`n") }; [Console]::Write("$e[r$e[$h;1HFX_"+"REGION_DONE"); [void][Console]::ReadKey($true)"#)?;
        writer.write_all(b"\r")?;
        wait_for(&screen, "agent style output", |text| {
            text.contains("FX_REGION_DONE") && text.contains("FX_AGENT_90 ")
        })?;
        for _ in 0..25 {
            writer.write_all(b"\x1b[<64;35;8M")?;
        }
        let agent = wait_for(&screen, "agent style scrollback", |text| {
            text.contains("SCROLL +") && text.contains("FX_AGENT_5 ")
        })?;
        fs::write(output.join("agent-scrollback.txt"), agent)?;
        writer.write_all(b"\r0..89 | ForEach-Object { 'FX_HISTORY_{0:D3}' -f $_ }; Write-Output ('FX_'+'HISTORY_DONE')\r")?;
        wait_for(&screen, "live output after agent", |text| {
            !text.contains("SCROLL +") && text.contains("FX_HISTORY_DONE")
        })?;
        // Exercise the alternate-scroll protocol used by fullscreen TUIs.
        writer.write_all(br#"$e=[char]27; [Console]::Write("$e[?1049h$e[?1007h$e[2J$e[HALT_SCROLL_READY"); try { 1..3 | ForEach-Object { if ([Console]::ReadKey($true).Key -ne 'UpArrow') { throw 'expected UpArrow' } }; [Console]::Write('ALT_WHEEL_OK'); [void][Console]::ReadKey($true) } finally { [Console]::Write("$e[?1007l$e[?1049l") }"#)?;
        writer.write_all(b"\r")?;
        wait_for(&screen, "alternate screen startup", |text| {
            text.contains("ALT_SCROLL_READY") && !text.contains("FX_HISTORY_DONE")
        })?;
        writer.write_all(b"\x1b[<64;35;8M")?;
        let alternate = wait_for(&screen, "alternate screen wheel routing", |text| {
            text.contains("ALT_WHEEL_OK")
        })?;
        fs::write(output.join("alternate-screen.txt"), alternate)?;
        writer.write_all(b"\r")?;
        wait_for(&screen, "alternate screen exit", |text| {
            text.contains("FX_HISTORY_DONE")
        })?;
        writer.write_all(b"\x1b[<0;5;7M\x1b[<0;5;7m")?;
        wait_for(&screen, "sidebar mouse selection", |text| {
            text.lines().nth(2).is_some_and(|line| {
                line.find("ACTIVE")
                    .is_some_and(|i| line[..i].chars().count() > 94)
            })
        })?;
        writer.write_all(b"\x02?")?;
        wait_for(&screen, "help overlay", |text| {
            text.contains("Keyboard & mouse")
        })?;
        writer.write_all(b"\x1b")?;
        writer.write_all(b"\x02s")?;
        wait_for(&screen, "save", |text| text.contains("Workspace saved"))?;
        writer.write_all(b"\x02v")?;
        wait_for(&screen, "split", |text| text.contains("SESSIONS (3)"))?;
        writer.write_all(b"\x02x")?;
        wait_for(&screen, "close", |text| text.contains("SESSIONS (2)"))?;
        for (cols, rows) in [(80, 24), (100, 30), (120, 40)] {
            screen.lock().unwrap().set_size(rows, cols);
            pty.master
                .resize(PtySize {
                    rows,
                    cols,
                    pixel_width: 0,
                    pixel_height: 0,
                })
                .map_err(io::Error::other)?;
            std::thread::sleep(Duration::from_millis(700));
            let text = wait_for(&screen, "resize", |text| {
                text.contains("NORMAL") && text.contains("Ctrl Q")
            })?;
            fs::write(output.join(format!("{cols}x{rows}.txt")), text)?;
            // Panes must fill their viewports exactly, not merely be redrawn.
            let list = Command::new(binary.join("ferrux.exe"))
                .args(["pane", "list", "--running", "--json", "--no-start"])
                .output()?;
            let list: serde_json::Value = serde_json::from_slice(&list.stdout)?;
            let panes = list["data"]["panes"].as_array().expect("pane list");
            let sidebar = if cols >= 100 { 28 } else { 25 };
            let width: u64 = panes.iter().map(|p| p["cols"].as_u64().unwrap()).sum();
            // Two panes side by side share one of their three borders.
            assert_eq!(width, u64::from(cols - sidebar - 3), "{cols}x{rows}");
            for pane in panes {
                assert_eq!(pane["rows"], rows - 5, "{cols}x{rows}");
            }
        }
        // One exited shell must not take the workspace down with it.
        writer.write_all(b"exit\r")?;
        wait_for(&screen, "exited pane notice", |text| {
            let _ = writer.write_all(b"z");
            std::thread::sleep(Duration::from_millis(200));
            text.contains("has exited")
        })?;
        pty.master
            .resize(PtySize {
                rows: 38,
                cols: 118,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(io::Error::other)?;
        screen.lock().unwrap().set_size(38, 118);
        std::thread::sleep(Duration::from_millis(700));
        wait_for(&screen, "resize with an exited pane", |text| {
            text.contains("NORMAL") && text.contains("SESSIONS (2)")
        })?;
        writer.write_all(b"\x0f")?;
        writer.write_all(b"for /L %i in (1,1,60) do @echo FX_KEPT_%i .\r")?;
        wait_for(&screen, "output before detaching", |text| {
            text.contains("FX_KEPT_60 ")
        })?;
        writer.write_all(b"\x11")?; // Detach, never terminate daemon-owned shells.
        let start = Instant::now();
        while child.try_wait().map_err(io::Error::other)?.is_none() {
            if start.elapsed() > Duration::from_secs(5) {
                return Err(io::Error::other("detach did not exit UI"));
            }
            std::thread::sleep(Duration::from_millis(40));
        }
        Ok(())
    })();
    if result.is_err() {
        fs::write(
            output.join("failure-output.ansi"),
            &*captured.lock().unwrap(),
        )?;
        eprintln!(
            "UI child state: {:?}",
            child.try_wait().map_err(io::Error::other)?
        );
        let _ = child.kill();
    }
    // Reopening must return to the shell left running, not start new ones.
    let resumed = match &result {
        Ok(()) => reopen(&binary, &sessions, &output),
        Err(_) => Ok(()),
    };
    // Clean up only panes on this process's unique endpoint, even on failure.
    let panes = ferrux_tui::daemon_client::list_panes().await?;
    let detached_count = panes
        .iter()
        .filter(|pane| pane.running == Some(true))
        .count();
    for pane in panes {
        ferrux_tui::daemon_client::kill_pane(pane.id).await?;
    }
    result?;
    resumed?;
    assert_eq!(
        detached_count, 1,
        "detach and reopen must keep exactly the shell that was still running"
    );
    println!("PASS: real ConPTY UI, mouse highlighting, native clipboard copy/paste and Unicode, paste targets clicked pane without Enter, chrome rejects paste, mouse/keyboard scrollback, alternate-screen wheel routing, focus, PowerShell/CMD input, help, save, split/close, four sizes, an exited pane leaves the UI running, reopen resumes the running shell");
    Ok(())
}
