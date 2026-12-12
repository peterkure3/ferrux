# Agent-friendly Ferrux: Codex first

Status: Phases 1 and 2 are complete. Phase 3 includes the opt-in skill and bounded events. Fresh-session Codex acceptance awaits local sign-in. See
[the agent guide](agents.md) for the currently delivered interface.
Commands below describe the target interface unless explicitly marked current.

## Goal and scope

Let an AI agent discover Ferrux, inspect panes, create a pane, send deliberate
input, read bounded output, and recover from errors through shell commands without
operating the TUI. Codex is the first consumer and acceptance workflow; the public
contract must work for any agent with local shell access on Windows.

Keep the existing terminal UI and legacy commands. Start with a CLI over the
existing named-pipe daemon. Defer an MCP server, remote access, other operating
systems, and a general agent scheduler until a concrete workflow needs them.

Distinguish two workflows:

- **Agent controls Ferrux:** Codex calls Ferrux from its shell tools. This is the
  first release's required workflow.
- **Ferrux hosts an agent:** a pane runs Codex or another executable. Interactive
  hosting remains supported; structured automated Codex runs are a later adapter.

## Findings in the current source

| Area | Evidence | Consequence |
| --- | --- | --- |
| Output | `crates/ferrux-cli/src/main.rs` prints tables and prose; no JSON flag | Agents must parse display text |
| Failures | Several `Response::Error` and unexpected-response branches return `Ok(())`; workspace-list errors are also swallowed | Failure can exit 0 |
| Input/output | `AttachPane` switches from framed messages to raw duplex bytes; CLI attachment enables raw mode | No finite, noninteractive read or write operation |
| Terminal state | Daemon owns an emulator and output broadcast; attach already snapshots and subscribes under one lock | Reuse this foundation for capture and race-free streaming |
| History | Daemon retains 1,000 scrollback lines; UI history has separate limits | UI history cannot serve as an agent transcript API |
| Identity | Supervisor allocates numeric IDs from 1 on each start | A stale ID can address a different pane after restart |
| Workspaces | Saved TOML layouts are managed by the TUI session store | A saved layout is not a daemon-owned live workspace |
| Agent information | Process detection identifies Codex/Claude names; `AgentStatus` is not exposed through IPC | Process detection does not establish task completion or approval state |
| Connection | CLI auto-starts the daemon on any initial connection error; daemon can load `./ferrux.json` at startup | A read command can indirectly spawn processes |
| Compatibility | IPC declares protocol version 2, but requests do not negotiate it | Mixed binaries cannot reliably discover incompatibility |

## Apply the blog selectively

Adopt structured output, meaningful exits, retry-safe operations, rich help,
composition, previews, actionable errors, and a consistent noun/verb tree from
[Writing CLI Tools That AI Agents Actually Want to Use](https://dev.to/uenyioha/writing-cli-tools-that-ai-agents-actually-want-to-use-39no).

Use shallow, consistent result objects, while retaining natural arrays and error
objects. Do not flatten everything or copy arbitrary exit numbers without a
documented contract. Support confirmations through `--yes`, rather than treating
`--force` as a synonym: force should never imply broader permissions. Do not
automatically approve an action just because stdin is redirected.

## Phase 1: reliable discovery and command results

Deliver this as the first implementation PR.

1. Split CLI parsing, command execution, output formatting, errors, and daemon
   connection handling into small modules. Fix swallowed failures first.
2. Add global `--json`, `--timeout <duration>`, and `--no-start`. Make JSON output
   independent of terminal width and TTY detection. Use a finite 10-second default
   control-command deadline; streaming operations get separate bounds.
3. Define JSON schema version 1 separately from the IPC version. Success is
   `{"schema_version":1,"ok":true,"data":{...}}`; failure is
   `{"schema_version":1,"ok":false,"error":{"code":"pane_not_found",
   "message":"...","retryable":false,"suggestion":"..."}}`.
   One complete JSON document goes to stdout, including failures in JSON mode.
   Human diagnostics go to stderr. No ANSI, banners, or progress on JSON stdout.
4. Introduce typed errors across CLI/IPC/daemon; preserve not-found, permission,
   conflict, timeout, and protocol errors instead of parsing message strings.
   Catch Clap usage errors so `--json` errors follow the contract too; help and
   version remain documented text exceptions.
5. Add canonical commands and preserve existing spellings as compatibility paths:

   | Canonical command | Existing command |
   | --- | --- |
   | `pane create` | `new` |
   | `pane list` | `ls` |
   | `pane attach` | `attach` |
   | `pane view` | `view` |
   | `pane kill` | `kill-pane` |
   | `workspace list` | `workspaces` |
   | `workspace open` | `open` |

6. Add `daemon status --json --no-start` and `doctor --json` for executable/build
   versions, endpoint, connectivity, protocol compatibility, and actionable
   recovery. Read-only diagnostics must not start the daemon or load manifests.
   Spawn the daemon with its output redirected to bounded logs, never inherited
   CLI stdout. Distinguish unavailable, busy, denied, and incompatible connections;
   only an absent endpoint should trigger normal auto-start.
7. Negotiate protocol/capabilities before new operations. Update both binaries
   together and reject incompatible versions with a clear recovery action.
   Compatibility tests must cover old clients and new daemons, and the reverse;
   do not assume the existing version constant provides negotiation.
8. Add examples to each help page, including PowerShell JSON parsing. Reject
   incompatible formats and reject TUI/raw commands in JSON or noninteractive
   use with a suggested replacement. Keep interactive update installation outside
   the automation contract initially; report unsupported combinations explicitly.

Proposed exit contract:

| Exit | Meaning |
| --- | --- |
| 0 | Success, including an explicitly requested no-op |
| 1 | Other failure |
| 2 | Invalid arguments or input |
| 3 | Resource not found |
| 4 | Permission denied |
| 5 | Conflict or stale target |
| 6 | Deadline exceeded |
| 7 | Daemon unavailable or incompatible |

Acceptance: real subprocess tests request JSON through public command spellings,
parse stdout, and assert both payload and exit code. Cover missing panes, bad
arguments, unavailable daemon, unexpected responses, and redirected stdout.

## Phase 2: finite pane automation

Depends on Phase 1. Implement the smallest useful observe/act loop.

- `pane list --json [--agent codex] [--running] [--limit N] [--cursor TOKEN]`:
  deterministic ordering, bounded results, explicit continuation. Add `--quiet`
  for qualified pane references only. Emit stable lowercase agent values and
  explicit unknown lifecycle values.
- `pane inspect <ref> --json`: return cwd, dimensions, process lifecycle, detected
  agent kind and evidence source. Separate process lifecycle from agent task state.
- `pane capture <ref> --json [--tail N] [--max-bytes N]`: return plain UTF-8 text
  from the daemon emulator, dimensions, capture time, and explicit truncation.
  Default to the visible screen, cap responses at 64 KiB, and validate all limits.
  This is terminal state, not a complete log or proof a command finished.
- `pane write <ref> --stdin [--enter] --json`: read a bounded UTF-8 payload and send
  it once. No implicit Enter. Document CR/LF handling and literal versus bracketed
  paste behavior. Acknowledgment means bytes accepted, not command success.
  Reject competing input writers or require explicit shared-input opt-in; a human
  and agent must not silently interleave commands.
- `pane create --cwd PATH --shell EXE --json`: validate cwd and dimensions. Extend
  the PTY launch specification with an executable and argument vector, never a
  concatenated shell command. Keep shell evaluation an explicit caller choice.
- `pane kill <ref> --dry-run --json` previews the exact target and effects without
  starting the daemon or changing state. Canonical kill requires `--yes` when
  applying, and fails immediately without it in noninteractive use. Preserve the
  existing legacy kill behavior during migration and document the difference.
- `pane ensure --name NAME ... --json`: daemon performs atomic lookup/create;
  compatible matches return `changed:false`, incompatible specs return conflict.
  Resolve names within an explicit instance scope, never by incidental cwd.
- Mutation retries: create supports request keys, with bounded deduplication in
  the daemon. Write supports deduplicated request IDs; callers must not blindly
  retry an ambiguous write. Document deduplication lifetime and loss on restart.
  `kill --if-exists` is the explicit idempotent deletion variant.

Add a daemon instance UUID and qualified pane references containing that UUID and
the pane ID. Automation mutations require a qualified reference; reject stale
instances. Existing numeric references remain available to legacy commands.
Include a process generation when addressing restartable panes so delayed writes
cannot reach a replacement process. Export `FERRUX_PANE_REF` to hosted children.

Keep reads and writes as framed IPC operations. Extend the supervisor rather than
creating a hidden raw attachment for each CLI call. Separate session persistence
from the TUI only when headless workspace operations are implemented; until then,
`workspace list` explicitly lists saved layouts and `workspace open` is interactive.
Validate workspace names before constructing paths.

Acceptance: isolated Windows tests use `FERRUX_PIPE_NAME` and `FERRUX_SESSION_DIR`.
Create a pane, send a harmless marker, poll capture within a deadline, and kill
only that pane. Cover Unicode, multiline input, output bounds, simultaneous
ensure calls, stale references, daemon/process restarts, duplicate writes, blocked
PTY input, and a human attachment alongside capture.

## Phase 3: Codex adoption and bounded events

The portable guide, opt-in skill, repository guidance, and bounded events are implemented. The Windows smoke and Codex workspace session passed. The standalone CLI is signed out, so fresh-session skill discovery remains unverified.

1. Publish `docs/agents.md` as the portable usage guide, plus a small opt-in Codex
   skill with progressive links to help. Its workflow is: discover capabilities,
   inspect exact targets, act once, observe within a deadline, recover by error
   code. Do not depend on a global Codex configuration or rewrite another
   repository's instructions. Add a concise repository `AGENTS.md` separately for
   agents developing Ferrux; distinguish contributor guidance from product usage.
2. Test Codex calling the CLI in a disposable repository. Prompt it to create a
   pane, print/read a marker, handle a nonexistent pane, repeat an ensure operation,
   preview deletion, and clean up its own resource. It should discover the workflow
   from help and the usage guide without parsing UI labels.
3. Add `pane events <ref> --output jsonl --since CURSOR --timeout 30s
   --max-events 100`. Use a bounded daemon ring with sequence numbers; identify
   retention gaps and require capture/resynchronization after a gap. Terminate
   with a documented end event. Expose process exit separately from task completion.
   Preserve the existing atomic snapshot/subscription pattern and avoid unbounded
   transcript storage or slow-consumer backpressure on the PTY reader.
4. If structured hosted runs are needed, add an optional Codex adapter using
   `codex exec --json` over ordinary process pipes, with a direct executable/argv
   launch and explicit cwd. Keep vendor events separate from Ferrux events and
   preserve the process exit status. Detect the installed Codex version/capabilities
   and document the tested version. Never infer approvals or success from terminal
   silence, process names, or rendered text; unsupported states remain unknown.
   Do not automatically restart a task that could repeat edits.

The current official [Codex noninteractive guide](https://learn.chatgpt.com/docs/non-interactive-mode)
documents `codex exec --json` as a JSONL event stream. Its
[AGENTS.md guide](https://learn.chatgpt.com/docs/agent-configuration/agents-md)
documents project instruction discovery. Verify these again when implementing the
adapter, because vendor interfaces can change independently of Ferrux.

Acceptance: record a Codex smoke run and compare it with a PowerShell script using
the same public commands. Core Ferrux automation tests require neither a Codex
installation nor credentials. Run the optional adapter against synthetic event
fixtures before a separate authenticated smoke test.

## Release gates and follow-up

- Every automatable command documents inputs, output shape, side effects, timeout,
  exits, and at least one realistic example. Contract fixtures cover registration
  through the executable, not only serializer helpers.
- Unit/integration checks cover typed error mapping and IPC compatibility. Run
  `cargo fmt --all -- --check`, workspace Clippy with warnings denied, and
  `cargo test --workspace --locked` on Windows before release.
- Preserve attach/view/open behavior and test that capture/events do not consume
  or disrupt the existing UI stream. Measure idle CPU, memory per pane, and capture
  latency against the existing performance baseline.
- Ship CLI and daemon together. Link the agent guide from README and help; include
  the schema version and compatibility policy in release notes.
- Follow later with headless workspace apply/preview, explicit-target batch
  operations with per-target results, field selection, and additional agent
  adapters only as validated workflows require them. Batch mutations must preserve
  the same target identity, confirmation, and retry guarantees.

The first usable milestone (Phases 1 and 2 plus the agent usage guide and native smoke
workflow) is delivered. Streaming and a hosted Codex adapter should not delay that milestone.
