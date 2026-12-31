# Engine decision

Retain the locked MIT vt100 0.16.2 for this change. Replay exposes a real vte fragmentation issue addressed at read edges. Existing visible serialization, bounded history, Windows contracts and raw access are valuable. The renderer borrows vt100 cells, so replacing the parser would require adapting capture, mode access, width rules and snapshot serialization together.

[vt100 releases](https://docs.rs/crate/vt100/latest) list 0.18.1, newer than the lock. [alacritty_terminal](https://docs.rs/crate/alacritty_terminal/latest) lists 0.26.0 and has a terminal model and damage tracking worth trialing. [WezTerm's term manifest](https://github.com/wezterm/wezterm/blob/main/term/Cargo.toml) declares MIT and workspace integration. Neither candidate was integrated or timed. Check their exact pinned licensing, Windows build footprint, damage API and compatibility with the entire replay suite before migration. This is a conservative retention decision, not a finding that vt100 outperforms the alternatives.

[Performance results](../performance/baseline.md) compare dual parsing with an ANSI state-diff prototype. A real structured cell protocol would additionally need versioned dimensions, cursor and mode metadata, sequencing and gap recovery. No production transport change is justified by these measurements.
