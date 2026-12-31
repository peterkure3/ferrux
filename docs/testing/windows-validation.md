# Windows and agent validation

On Windows NT 10.0.26300, native Rust 1.100.1, run the following from a developer shell.

```powershell
cargo fmt --all -- --check
cargo check --workspace --all-targets
cargo clippy --workspace --all-targets -- -D warnings
cargo build --workspace
cargo test --workspace --no-fail-fast
cargo build --workspace --release
.\scripts\test-agent-cli.ps1
```

The CI job also runs windows_ui_smoke. It writes to the clipboard, so use a disposable environment. Local workspace validation used a temporary Cargo override after Windows denied execution of the windows_x86_64_msvc 0.24 build script. Insert `--config profile.dev.package.windows_x86_64_msvc.opt-level=1` after cargo for debug checks and builds, or replace dev with release for release builds. The project profiles are unchanged. The sandbox denied daemon startup in contract tests, so verification used native permissions.

## Codex and Claude

A local isolated release daemon with a unique FERRUX_PIPE_NAME, temporary session/config paths and empty working directory launched each installed executable using pane create. Captures after 12 seconds contained Codex branding and a Claude trust prompt, respectively. No permission was granted and no prompt or captured text was saved. This exercised startup through ConPTY and daemon capture before the last widget cache change. It did not verify the outer display. The Codex login command indicated a ChatGPT session. Claude authentication was not established.

For full manual validation on a disposable already trusted workspace with authorized inference:

1. Open each tool in a separate pane. Compare its native terminal with Ferrux under the same font, size, color settings and shell. Check borders, dim text, footer, cursor and spinner.
2. Enter a two-line Markdown prompt using the application's documented binding. Test paste with CRLF, LF, JSON, fenced code and wide text. Check that approval remains pending, arrows navigate and Escape cancels.
3. Request a harmless temporary-file change. Inspect Markdown, streaming progress, syntax highlighting, execution and the proposed diff. Deny an approval. Repeat in Claude fullscreen mode and check tool and thinking indicators.
4. Resize during streaming, toggle sidebar, split, move focus, drag across borders, Shift-select locally and scroll in both screens. Detach during output and again at an approval. Confirm the same process, screen, colors and keys on return.
5. Interrupt with Ctrl+C, exit, reconnect to an exited pane, then restart. Check for leaked processes and handles. Repeat with Neovim mouse enabled, Vim, Git interactive menus, PowerShell and cmd. Gemini, OpenCode, Copilot and Aider remain manual.

No authenticated workflow completion, paid prompt, or sustained leak-test result is claimed.
