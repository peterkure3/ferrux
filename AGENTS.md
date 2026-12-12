# Repository guidance

Read `MEMORY.md` before any other repository work at the start of each run.
Skip items recorded as done. Do not repeat a failed approach recorded there;
use its explanation to choose a different approach.

Before ending each run, update `MEMORY.md` with the four short entries requested
by the user: Done, Worked, Failed - don't retry (with cause), and Next.

Ferrux targets native Windows MSVC Rust. Build the CLI and daemon together.
The delivered agent interface is documented in `docs/agents.md`; planned work is
in `docs/agent-cli-plan.md`. Preserve legacy commands and IPC request encodings.
