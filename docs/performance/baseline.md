# Terminal measurements and remaining work

The initial [baseline](base.csv) is d4f08f3 plus the grid harness before production edits. [After](after.csv) also measures full redraws, the pane cache, fanout and transport prototypes. Intel Core i7-8565U, 25,645,797,376 bytes reported RAM, Windows NT 10.0.26300, Rust 1.100.1 MSVC, optimized release with fat LTO. Run `cargo run --release -p ferrux-tui --example grid -- --soak`. CSV timings are nanoseconds, 101 samples sorted at zero-based indexes 50/95/99. The five grid sizes range from 80x24 to 320x100. This is a short local run without CPU isolation. Different system load and thermal throttling can dominate comparisons. Use the same-process cache comparison for the optimization decision.

| 160x50 metric, microseconds P95 | Before | After | Change in latency |
|---|---:|---:|---:|
| Stable pane, direct vs cached in final executable | 586.2 | 157.9 | -73.1% |
| CR and spinner plus direct widget | 291.6 | 608.0 | +108.5% |
| Visible snapshot generation | 46.1 | 187.5 | +306.7% |
| New emulator plus restoration | 74.7 | 186.1 | +149.1% |
| Parse 128 colored Unicode lines | 337.6 | 610.8 | +80.9% |
| Resize one column down and back | 1.2 | 2.0 | +66.7% |
| Full ASCII fill, parse and render | ? | 1460.9 | ? |
| 32 emulator updates in sequence | ? | 224.5 | ? |

These are in-process costs, excluding host presentation, child execution and named pipe latency. A previous final-path run before adding cache cases measured spinner P95 323.3 us. Snapshot and restore input preparation also differs slightly because the extended harness rebuilds the fixture after full fill. The 4 ms widget and 50 ms synthetic restore budgets were met. The 30% spinner improvement was missed. Active panes still walk the whole visible grid. Profile row invalidation against a paired reference before adding a second cell index.

The final generated 1, 10 and 100 MiB plain colored bursts took 81 ms, 987 ms and 12.066 s (8.29 MiB/s at 100 MiB). This is a finite stress workload. Fanout uses independent emulators updated serially. It excludes concurrent task contention.

## IPC decision

Each of 101 iterations feeds one colored line into the server. Raw parses again on the client. Diff computes vt100 state_diff against the client's last state and replays that ANSI. Hybrid counts the additional raw payload. Comparison assumes an ideal shared previous state and omits network and serialization costs.

| Path | Total payload bytes | Median us | P95 us |
|---|---:|---:|---:|
| Raw | 3030 | 4.3 | 45.9 |
| ANSI diff | 1421 | 366.6 | 440.6 |
| Diff and raw | 4451 | 394.2 | 559.7 |

Retain raw ordered IPC and independent emulation. This does not benchmark a binary cell implementation. No request encoding or dependencies changed.

## Memory and scheduling

A separate isolated release daemon with four idle cmd.exe shells, no attached TUI, consumed 171.875 ms process CPU over 10022 ms wall (1.71% of one logical CPU), working set 12029952 to 12034048 bytes, ending with 165 handles. This excludes children. The daemon still samples process state. The four-attached-pane idle target remains unverified. One short sample cannot establish bounded long-term growth.

vt100 cells occupy 32 bytes. At 160 columns, 1000 full history rows take roughly 4.88 MiB per emulator before row overhead. Both daemon and attached TUI pay for their own histories. A cache holds one viewport per attachment after reuse. Resize may keep peak capacity. A 2026 update adds a visible snapshot. Input channels bound message count, not total paste bytes. The exit retention cap is 32 panes. Large histories increase temporary clone costs during capture and alternate snapshots.

## Open measurements

High priority: address incomplete control-sequence recovery and measure actual input-to-host latency, idle UI CPU and frame cadence. Medium: compare paired full builds, allocator counts, named pipe throughput, lock waits and long multi-agent soak with handle/process tracking. Low: evaluate alternative engine dependencies and build profiles against the [prior build study](benchmarks.md). No new clean-build, input latency, allocator or long-running memory result is inferred from these samples.

## Final Windows build

The last source-edit release rebuild took 126 seconds with the documented local override. CLI size was 3507712 bytes and daemon size 1680384 bytes. Cargo.lock still has 256 package entries including workspace crates. The existing target tree plus experiments totaled 16069207434 logical bytes, including prior artifacts and duplicate paths. No comparable clean pre-change sample was available. The native release agent CLI smoke passed create, ensure, list, preview, write/capture, events, deduplication, stale references, typed errors, kill, daemon stop and manifest trust.
