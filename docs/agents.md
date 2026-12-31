# Using Ferrux from an AI agent

Ferrux exposes finite pane operations through its native Windows CLI. Codex and
other agents with shell access use the same interface; no MCP server or vendor
configuration is required. Start with:

```powershell
ferrux --help
ferrux doctor --json
ferrux pane list --json --no-start
```

Build both binaries from the same checkout with `cargo build --workspace --locked`.
Source builds are under `target/debug`. The automation CLI requires matching IPC
protocol 5 binaries. JSON envelope schema version 1 remains unchanged. Older clients
can still send the original spawn/list/kill/attach requests to the new daemon.
The new CLI rejects older daemons before performing operations.

## Discover, inspect, act, observe

`pane create`, `pane ensure`, and `pane list` support daemon auto-start unless
`--no-start` is supplied. Startup can launch `ferrux.json` panes from the current
directory, but only after a person has approved that exact file with `ferrux trust`.
Do not approve one on a user's behalf without asking. `daemon stop` returns conflict
while panes are running unless `--yes` is supplied. Doctor/status and commands targeting a qualified reference never start
a daemon. Access-denied or busy endpoints never cause another daemon to start.

| Command | Result / effect |
| --- | --- |
| `pane create --shell EXE [--arg ARG] [--cwd PATH]` | Start an executable with separate arguments and return its qualified reference |
| `pane ensure --name NAME ...` | Atomically create/reuse a compatible named pane in this daemon instance |
| `pane list [--agent codex] [--running] [--limit 50] [--cursor TOKEN]` | Sorted bounded page, qualified references, and explicit next cursor |
| `pane inspect REF` | Cwd, dimensions, process state, agent detection evidence, and input attachment count |
| `pane capture REF [--tail 100] [--max-bytes 65536]` | Plain UTF-8 terminal state, timestamp, and truncation information |
| `pane write REF --stdin [--enter] [--mode literal\|paste]` | Accept at most 16 KiB UTF-8 and write it once; no implicit Enter |
| `pane kill REF --dry-run` | Describe the exact target without changing it |
| `pane kill REF --yes [--if-exists]` | Stop the exact process incarnation; optionally accept an absent pane |
| `config [show]` / `config set KEY VALUE` / `config unset KEY` | Settings, their file and installed shells; `set` changes the user's defaults, so ask first |
| `workspace list` | Saved layout names, not live daemon sessions |
| `doctor` / `daemon status` | Versions, instance ID, protocol, capabilities, endpoint, diagnostic log path |

All commands in this table accept `--json`. `pane list --quiet` emits only
qualified references, one per line, and cannot be combined with `--json`. Quiet
output does not expose a continuation cursor; use JSON when paging through all
panes. Limits are 1-100 entries and approximately 512 KiB of pane metadata per
page; a page can contain fewer entries than requested. Cursors are tied to the
daemon instance and filters. Pages describe live state, not a frozen snapshot.

A reference has the form `DAEMON-UUID/PANE-ID/PROCESS-GENERATION`. Treat it as
opaque. Daemon restart changes the UUID; supervised process restart advances the
generation. Stale targets return conflict, even with `kill --if-exists`. Hosted
children receive their own reference in `FERRUX_PANE_REF`.

Named panes use a daemon-wide namespace. Ensure returns `changed:false` for an
existing compatible live pane. Different arguments, cwd, requested dimensions, or a
stopped process return conflict. A client resizing the pane later does not affect
reuse. Removing the pane releases its name. Cwd must be an
existing directory. Executable arguments are passed directly; shell evaluation
happens only when you explicitly launch a shell with its execution arguments.
Agent launches allow up to 64 arguments/16 KiB, dimensions up to 1000 in either
axis, and at most 40,000 cells.

## Input and terminal capture

Literal input preserves every UTF-8 byte, including CR/LF and escape sequences.
Paste mode normalizes CRLF and LF to CR and wraps input in bracketed paste when
the child requests it. Paste rejects escape characters, preventing an embedded
paste terminator. `--enter` appends one CR after the payload/paste wrapper. Piped
PowerShell strings normally already include a newline; omit `--enter` when that
newline is intended to execute the command. Configure UTF-8 stdin in your calling
environment when sending non-ASCII text.

An attached TUI/raw client owns interactive input. Automation writes fail with
conflict while one is attached unless `--shared-input` is explicit. Capture and
inspect work alongside attachments without claiming input or consuming output.
Simultaneous automation writes conflict instead of interleaving silently. A write
receipt means bytes accepted by the PTY, not successful command execution.

Capture defaults to the visible screen. `--tail` selects 1-1000 lines from retained
history plus the visible screen. The daemon retains 1000 scrollback lines; UI
history settings do not change that daemon limit. `max-bytes` caps the UTF-8 text
at 1-65536 bytes and keeps the newest complete characters. JSON escaping/envelope
bytes are additional. `truncated`, `scope`, and `history_limit_reached` make omitted
context explicit. Capture never scrolls the live viewport and is not a transcript
or proof of task completion. `task_state` remains null: process-name detection
cannot establish approvals or successful agent work.

## Bounded pane events

Use `pane events REF --output jsonl --since CURSOR --timeout 30s --max-events 100`
to follow a pane. Each line has the usual schema version 1 envelope. An
`event` record provides a cursor and an `event` object. `output_changed`
reports the number of bytes processed by the terminal. Run `pane capture`
to get the rendered text. `process_exited` reports the child exit code.
It describes the pane process lifecycle. Continue to verify the requested
task outcome separately.

Start with `pane capture REF --json` and pass its `data.event_cursor` to
`--since`. This includes output processed between capture and subscription.
Omitting `--since` starts at the current end of the stream. Cursors are opaque
and scoped to the pane generation. Reuse the final `next_cursor` or the last
event cursor for that exact reference.

Output that no client has seen yet is merged into one `output_changed` notice.
The daemon retains 256 notices per generation. A `gap` record reports how
many notices were missed, followed by an `end` record with reason `gap` and
no resume cursor. Capture again to establish a new cursor. If the pane restarts
during a stream, the stream ends with `reference_changed`. List panes to find
and verify the replacement. The other end reasons are `limit`, `timeout`,
`process_exited`, and `terminal_closed` (when an exit code is unavailable).
These end records are successful stream outcomes. Setup or transport failures
have a nonzero exit and a JSON error on stdout for an accepted events command.

## Retries and deadlines

Create and write return a scoped `request_id`. Supply your own `--request-id
INSTANCE/KEY` when you need to retain the key before invoking a mutation. Reuse a
key only for identical input. Keys are shared across mutation types and bound to
the daemon UUID, so an old key cannot silently replay against a restarted daemon.

The daemon retains up to 256 mutation receipts, including failures. Pending
requests stay pinned; completed receipts are evicted oldest first. A repeated
completed write reports `deduplicated:true`; repeated create returns the original
reference with `changed:false`. Changed input or an in-progress duplicate returns
conflict. Cache contents disappear on daemon shutdown. After receipt eviction,
reusing a key can apply again; inspect state before retrying an old/ambiguous
operation. Never infer failure from a timeout or a disconnected caller: an accepted
write can finish later. Kill can terminate the process independently of a blocked
PTY writer.

Global `--timeout 10s` bounds connection, stdin reading, and each CLI control
operation. Accepted units are `ms`, `s`, and `m`, up to one hour. It does not cancel
already accepted daemon mutations. `--no-start` prohibits daemon auto-start.
Canonical kill requires `--dry-run` or `--yes` and never waits for a confirmation.
No flag grants additional OS or agent permissions.

## JSON and recovery

Successful JSON commands emit one stdout document:

```json
{"schema_version":1,"ok":true,"data":{"type":"page","panes":[],"next_cursor":null,"instance_id":"11111111-1111-4111-8111-111111111111"}}
```

Failures also emit one stdout document, with a nonzero exit code:

```json
{"schema_version":1,"ok":false,"error":{"code":"conflict","message":"pane process generation changed; inspect a fresh reference","retryable":false,"suggestion":"Inspect the resource before choosing a different target."}}
```

| Exit | Error code / meaning |
| --- | --- |
| 0 | Success, including requested no-op |
| 1 | `failure` |
| 2 | `invalid_input` |
| 3 | `not_found` |
| 4 | `permission_denied` |
| 5 | `conflict` (including stale identity) |
| 6 | `timeout` |
| 7 | `daemon_unavailable` or `protocol_mismatch` |

Check both exit status and `error.code`; avoid parsing prose. `error.details` in
failed diagnostics includes local paths/version information when available.
Unknown fields may be added; consumers should tolerate them. Breaking output
changes require a new schema version. Agent kinds are `codex`, `claude_code`,
`unknown`, or null. Unknown state stays null.

Original commands remain available: `new`, `ls`, `kill-pane`, `workspaces`,
`attach`, `view`, and `open`. `new` and `ls` retain their original numeric-ID
behavior; `kill-pane ID` retains immediate deletion without confirmation. Use
canonical commands for qualified identities and retry protection.

Attach/view/open require interactive stdin/stdout and reject JSON mode. Connection
setup is bounded; the live terminal session is not. Update rejects JSON;
installation requires a terminal. `update --check` remains a text-only check
outside the control deadline. Help/version always return text and exit 0.
Saved workspace names are validated as single Windows filenames, including when
loading/saving through the TUI; traversal and reserved device names are rejected.

## Example for Codex or a PowerShell caller

```powershell
$ready = ferrux pane ensure --name agent-worker --shell cmd.exe --arg /d --arg /q --json | ConvertFrom-Json
if ($LASTEXITCODE -ne 0) { throw $ready.error.message }
$ref = $ready.data.reference
'echo ferrux-marker' | ferrux pane write $ref --stdin --mode paste --json
ferrux pane capture $ref --tail 50 --json
ferrux pane kill $ref --dry-run --json
# After reviewing the target:
ferrux pane kill $ref --yes --json
```

This workflow uses the caller's existing permission settings. Use a finite polling
deadline if the marker has not appeared yet.

## Opt-in Codex skill

Use [the Ferrux skill](../skills/ferrux/SKILL.md) directly from this checkout,
or copy its folder to `.agents/skills/ferrux` in a project where you want
Codex to discover it. Start a new session in that project and invoke `$ferrux`.
See [OpenAI's project skill installation example](https://developers.openai.com/api/reference/cli).

For a fresh-session acceptance run, use a signed-in Codex CLI with the project
skill and matching Ferrux binaries available. Set `FERRUX_PIPE_NAME` to an
isolated daemon before running `codex exec`. Give Codex this task in a disposable
repository:

> Use $ferrux and discover commands from help. Ensure a new named cmd.exe pane
> on the isolated endpoint. Ensure it again and check the same reference is
> returned. Write a harmless echo command once, then capture and verify the
> executed marker. Inspect an absent pane and report the exit code. Preview
> killing your pane, then apply cleanup to that exact reference.

The Codex workspace session exercised these operations on Windows in a disposable
repository and observed the executed marker. The native PowerShell smoke script
also passed. Fresh-session skill discovery remains unverified because the local
standalone Codex CLI reported that it was signed out.

## Development validation and logs

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked -- --test-threads=1
cargo build --workspace --locked
.\scripts\test-agent-cli.ps1
```

Tests cover native child restart, stale identities, atomic ensure, mutation
receipts, input sharing, blocked writes, Unicode/capture bounds, command-line
registration and legacy IPC. The smoke script uses its own daemon/pane on a unique
pipe and restores environment overrides afterward. No Codex credentials or network
are required.

Doctor reports a per-endpoint daemon log capped at 1 MiB. It resets when the next
entry would exceed that size; it is not a terminal transcript. Auto-started daemons
inherit neither CLI stdout nor stderr. Manually launched daemons also log to stderr.

Retain the notification crate's explicit SDK synchronization link. It prevents
legacy WinRT imports from binding Rust's thread-parking calls through
`vertdll.dll`, a [documented Rust 1.100 linking issue](https://github.com/rust-lang/rust/issues/165915).
