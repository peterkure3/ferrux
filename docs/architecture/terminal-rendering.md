# Rendering, IPC and frame scheduling

```mermaid
flowchart LR
  Create[Workspace or agent request] --> Supervisor --> ConPTY --> Child
  Child --> Reader --> Locked[Parse and broadcast under pane mutex]
  Locked --> History[Daemon grid and retained rows]
  Locked --> Broadcast[Bounded shared chunks]
  Broadcast --> Pipe[Named pipe raw stream]
  Pipe --> Client[Client emulator]
  Client --> Revision[Generation and viewport]
  Revision --> Direct[Changed pane direct cells]
  Revision --> Cache[Stable pane cached rows]
  Direct --> Frame[Ratatui buffer]
  Cache --> Frame
  Frame --> Diff[Host cell diff]
  Child --> Exit[Exit status and bounded retention]
```

```mermaid
flowchart TD
  Host --> Input[Bounded event queue]
  Input --> Prefix{Workspace command}
  Prefix -->|yes| Layout
  Prefix -->|no| Mode[Focused keys or viewport mouse and paste]
  Mode --> Writer[Ordered input] --> Lease[Daemon ownership check] --> PTY
  Output --> Dirty[One pending pane notification]
  Dirty --> Focus{Focused}
  Focus -->|yes| Fast[16 ms frame spacing]
  Focus -->|no| Slow[80 ms background deadline]
  Layout --> Fast
  Fast --> Draw
  Slow --> Draw
  Draw --> Wait[Wait for change or pending synchronized frame]
```

```mermaid
sequenceDiagram
  participant C as Attaching client
  participant D as Daemon
  participant R as Reader
  C->>D: Resize and AttachPane
  D->>D: Lock emulator, subscribe and serialize
  D->>D: Unlock
  D->>C: Visible snapshot
  R->>D: Parse and publish next chunk
  D->>C: Ordered bytes
  C-->>D: Disconnect
  R->>D: Continue detached
  Note over C,D: New attach or broadcast lag repeats snapshot and subscription
```

No wire changes. Raw reads remain ordered, snapshot formatting holds the pane lock but pipe writes occur after unlock. Alternate restoration currently clones the screen including retained history once to expose primary and saved cursor. This can stall ingestion during a large attach. A sequence boundary protects complete chunks, not every parser substate.

The display parser keeps an independent visible frame for at most 150 ms during 2026. Input and live decoding continue. A timed-out update becomes visible and a later enable can freeze again. No unconditional idle draw. Background notifications coalesce and focused events can advance a pending background frame. These are targets, with additional cost from actual drawing and system scheduling.

Each attachment owns a cache. First draw of a generation writes directly, the second populates a reusable viewport, and later frames copy full rows into Ratatui's cleared buffer. Parsed output and resize advance generation. Area, theme defaults and scroll offset are also keys. Frozen and clipped views bypass reuse. Borders, focus, selection and cursor are composed separately. Ratatui handles final cell damage. There is no changed-row index within an active streaming pane. A future GUI can consume ferrux-term screen(), display(), generation() and vt100 cells independently of this cache.
