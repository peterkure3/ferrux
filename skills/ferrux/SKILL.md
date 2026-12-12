---
name: ferrux
description: Control Ferrux terminal panes from Codex on Windows when asked to create, inspect, read, or send input to a Ferrux pane.
---

Use the Ferrux CLI and its exit codes. Run `ferrux doctor --json` and
`ferrux pane list --json --no-start` to discover the daemon and target.
Use the installed executable or the source build under `target/debug`.
Run `ferrux pane --help` for command discovery and consult the
[agent guide](../../docs/agents.md) in the source checkout for recovery and examples.

- Keep the full qualified reference returned by Ferrux. If it becomes stale,
  discover the new target and verify its identity before acting.
- Use `pane ensure` with a unique name for a pane you own. For create or write
  retries, choose an instance-scoped request ID before sending anything. Reuse
  it only with identical input and inspect state if the outcome is ambiguous.
- Use `pane write REF --stdin` with explicit input. For a PowerShell pipeline,
  `--mode paste` normalizes its newline. Add `--enter` only when an extra
  Enter is intended. Check the pane before opting into shared input.
- Use a bounded capture to verify an expected result. With `pane events`,
  resume from the capture's cursor and capture again after a gap. An input
  receipt confirms delivery to the terminal. A process exit describes the
  pane process.
- Preview cleanup with `pane kill REF --dry-run --json`. Apply with `--yes`
  only when cleanup is authorized, using the exact qualified reference.
