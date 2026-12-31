# Terminal compatibility and replay matrix

Scope is the Windows ConPTY stream as delivered to Ferrux. ConPTY can consume or rewrite child modes. A synthetic success does not establish application support on every host.

| Feature | Before | After | Evidence |
|---|---|---|---|
| CSI movement, erase, insertion, deletion, regions, wrapping, origin, reset | Partially supported | Partially supported | vt100 0.16.2 implementation, no comprehensive conformance suite |
| Fragmented UTF-8 beside a second split character | Partially supported | Supported for replay corpus | replay dropped a space before fix |
| Wide CJK, combining accents, spinner, clipping | Partially supported | Supported for tested sequences | direct grid, replay and cache comparison |
| ZWJ, emoji variation selectors, Nerd Fonts | Requires manual validation | Requires manual validation | vt100 assigns scalar widths, 22 bytes per cell, host font can differ |
| Indexed, RGB, default colors, bold, italic, inverse, underline, blank background | Supported | Supported | widget and replay tests |
| Dim | Unsupported in widget | Supported | vt100 cell flag mapped in both paths |
| Strikeout, cursor shape | Unsupported | Unsupported | pinned grid lacks these fields |
| 47, 1049 and hidden primary on attach | Partially supported | Supported for tested screens | replay checks both exits after attach |
| 1047, 1048 | Unsupported | Supported for isolated modes | bridge to grid switch and DEC save/restore |
| 2026 | Unsupported | Partially supported | fragmented begin, end, timeout and restart. Applies to TUI only |
| Cursor visibility and application arrows | Partially supported | Supported | restored visibility, unmodified arrows/Home/End use SS3 under DECCKM |
| Ctrl, Alt, navigation, F1-F12, Unicode | Partially supported | Partially supported | keymap tests. Prefix commands still reserved |
| Modified Enter and enhanced keyboard | Requires manual validation | Partially supported | Enter sends CR, Alt prefixes ESC. No kitty negotiation. Shift/Ctrl can collapse to CR |
| 2004 clipboard paste | Supported | Supported | CRLF/LF become CR. Control filtering and >1 MiB test. No OSC 52 clipboard access |
| 1000/1002/1003, 1005/1006 | Wheel only | Partially supported | viewport-relative buttons, captured drags and releases, best effort hover. Shift selects locally |
| 1007 | Supported | Supported | alternate scroll fallback when ConPTY consumes mode |
| OSC, DA, DSR, color queries | Partially supported | Partially supported | daemon owns startup cursor report, client never answers. No new TERM/COLORTERM claims or general capability responder |
| Lag and reattach | Partially supported | Partially supported | visible primary, alternate, input modes and partial UTF-8. Raw snapshot cannot carry arbitrary unfinished CSI/OSC, original scrollback or all parser state |

## Deterministic replay

Run `cargo test -p ferrux-term --test replay` and `cargo test --workspace`. The fixtures in crates/ferrux-term/tests/replay.rs are synthetic. The harness feeds one byte, 3, 7, 4096, 65536 and seeded variable chunks. Assertions compare serialized state to contiguous input and check individual cells, cursor, mode-driven input, saved grids and resize. Widget tests compare fresh Ratatui buffers over changes in viewport, theme, scrollback, synchronization and alternate mode. To add a recording use reviewed public bytes with replay(), record resize/input at explicit positions and assert expected values separately from chunk equivalence. Never store real prompts, tokens, titles or working directories in fixtures.

## Operating limits

Set FERRUX_SCROLLBACK_LINES or scrollback_lines for TUI history (0 to 100000). Daemon capture retains 1000 rows. Reattach reconstructs visible state. Actual app history belongs to the still-running process or its own persistent storage. Empty viewports skip layout synchronization. Keep at least two columns for wide characters. The emulator floors smaller requests at two columns and clips drawing. Daemon rejects zero dimensions, sides above 4096 or more than 1048576 cells. Avoid conflicting client sizes, since a PTY has one physical size. Mixed private-mode lists and arbitrary in-flight resynchronization still need conformance testing.
