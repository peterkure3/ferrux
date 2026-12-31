use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use tokio::sync::{broadcast, watch, Notify};

use ferrux_agent_detect::ProcessNameDetector;
use ferrux_core::domain::agent::AgentKind;
use ferrux_core::ports::notification_sink::{Notification, NotificationSink};
use ferrux_core::ports::pty_backend::{PtyBackend, PtySize};
use ferrux_ipc::PaneInfo;
use ferrux_pty::{ConPtyBackend, PtyHandle};
use ferrux_term::Emulator;

const OUTPUT_CHANNEL_CAPACITY: usize = 1024;
fn validate_size(cols: u16, rows: u16) -> io::Result<()> {
    if cols == 0
        || rows == 0
        || cols > 4096
        || rows > 4096
        || u32::from(cols) * u32::from(rows) > 1_048_576
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid terminal dimensions",
        ));
    }
    Ok(())
}

const SCROLLBACK_LINES: usize = 1000;
const AGENT_POLL_INTERVAL: Duration = Duration::from_secs(2);
/// Exited panes stay available for capture and exit codes, but only this many.
const MAX_EXITED_PANES: usize = 32;

/// A Device Status Report / Cursor Position Report query (`ESC[6n`).
/// ConPTY's conhost sends this on startup and blocks further rendering
/// until it gets a reply — without answering it, panes on Windows appear
/// to hang forever. Real terminal emulators answer this; since we stand
/// in as "the terminal" from the PTY's point of view, we must too.
const CURSOR_POSITION_QUERY: &[u8] = b"\x1b[6n";

fn answer_cursor_position_queries(
    tail: &mut Vec<u8>,
    chunk: &[u8],
    emulator: &Arc<Mutex<Emulator>>,
    writer: &Arc<Mutex<Box<dyn Write + Send>>>,
) {
    if !contains_cursor_query(tail, chunk) {
        return;
    }
    let (row, col) = emulator.lock().unwrap().screen().cursor_position();
    let response = format!("\x1b[{};{}R", row + 1, col + 1);
    let _ = writer.lock().unwrap().write_all(response.as_bytes());
}

/// `tail` carries the last bytes of the previous read, because a query can be
/// split across two reads.
fn contains_cursor_query(tail: &mut Vec<u8>, chunk: &[u8]) -> bool {
    tail.extend_from_slice(chunk);
    let found = tail
        .windows(CURSOR_POSITION_QUERY.len())
        .any(|window| window == CURSOR_POSITION_QUERY);
    let keep = tail.len().min(CURSOR_POSITION_QUERY.len() - 1);
    tail.drain(..tail.len() - keep);
    found
}

/// Takes a freshly-constructed `Arc<Mutex<T>>` (refcount 1) and returns
/// its inner value. Used to pull the child/master/writer out of a newly
/// spawned `PtyHandle` so they can be swapped into an existing one.
fn take_uniquely_owned<T>(arc: Arc<Mutex<T>>) -> T {
    Arc::try_unwrap(arc)
        .unwrap_or_else(|_| unreachable!("freshly constructed Arc must be uniquely owned"))
        .into_inner()
        .unwrap()
}

pub struct PaneEntry {
    pub(crate) events: crate::events::Events,
    pub(crate) generation: RwLock<u64>,
    pub(crate) input: Mutex<crate::agent_control::InputState>,
    pub(crate) instance_id: String,
    pub(crate) id: u64,
    pub(crate) args: Vec<String>,
    pub(crate) name: Option<String>,
    pub shell: String,
    pub cwd: Option<String>,
    pub handle: PtyHandle,
    pub output_tx: broadcast::Sender<Arc<[u8]>>,
    /// Kept in sync with every byte the pane has produced, so a new
    /// attach can replay the current screen instead of starting blank.
    /// Reset to a blank screen on restart.
    pub emulator: Arc<Mutex<Emulator>>,
    /// Refreshed periodically by process-name sniffing; `None` means no
    /// known agent CLI is currently running under this pane's shell.
    pub agent_kind: Arc<Mutex<Option<AgentKind>>>,
    /// The OS pid of whichever process incarnation is currently running
    /// under this pane — changes across restarts.
    pub(crate) current_pid: Mutex<Option<u32>>,
    pub(crate) current_size: Mutex<(u16, u16)>,
    /// Size asked for at creation. Attached clients change `current_size`.
    pub(crate) requested_size: (u16, u16),
    /// Becomes true once no process will run in this pane again and all of
    /// its output has been published.
    pub(crate) closed: watch::Sender<bool>,
    exited_at: Mutex<Option<std::time::Instant>>,
    /// Whether the reader thread should relaunch `shell` when the
    /// process dies rather than ending the pane.
    pub(crate) restart: bool,
    /// Cleared by an explicit `kill`, which distinguishes "the user
    /// asked for this pane to stop" from "the process merely died and
    /// should be restarted."
    pub(crate) alive: Arc<AtomicBool>,
}

pub struct Supervisor {
    pub(crate) instance_id: String,
    pub(crate) shutdown: Notify,
    pub(crate) automation: Mutex<crate::agent_control::AutomationState>,
    backend: ConPtyBackend,
    pub(crate) panes: Mutex<HashMap<u64, Arc<PaneEntry>>>,
    next_id: AtomicU64,
    notifier: Arc<dyn NotificationSink + Send + Sync>,
}

impl Supervisor {
    pub fn new(notifier: Arc<dyn NotificationSink + Send + Sync>) -> Self {
        Self {
            instance_id: crate::agent_control::new_instance_id(),
            shutdown: Notify::new(),
            automation: Mutex::new(crate::agent_control::AutomationState::default()),
            backend: ConPtyBackend::new(),
            panes: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
            notifier,
        }
    }

    pub fn spawn_pane(
        &self,
        shell: &str,
        cols: u16,
        rows: u16,
        cwd: Option<String>,
    ) -> io::Result<u64> {
        self.spawn_pane_with_restart(shell, cols, rows, false, cwd)
    }

    /// Like `spawn_pane`, but if `restart` is set the daemon relaunches
    /// `shell` in place whenever the process dies on its own (not when
    /// killed via `kill`). Used for panes declared in a `ferrux.json`
    /// manifest.
    pub fn spawn_pane_with_restart(
        &self,
        shell: &str,
        cols: u16,
        rows: u16,
        restart: bool,
        cwd: Option<String>,
    ) -> io::Result<u64> {
        self.spawn_config(shell, &[], cols, rows, restart, cwd, None)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn spawn_config(
        &self,
        shell: &str,
        args: &[String],
        cols: u16,
        rows: u16,
        restart: bool,
        cwd: Option<String>,
        name: Option<String>,
    ) -> io::Result<u64> {
        validate_size(cols, rows)?;
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let reference = format!("{}/{id}/1", self.instance_id);
        let handle = self.backend.spawn_with_options(
            shell,
            args,
            PtySize { cols, rows },
            cwd.as_deref(),
            &[("FERRUX_PANE_REF", &reference)],
        )?;
        let child_pid = handle.child.lock().unwrap().process_id();

        let (output_tx, _rx) = broadcast::channel(OUTPUT_CHANNEL_CAPACITY);
        let emulator = Arc::new(Mutex::new(Emulator::new(rows, cols, SCROLLBACK_LINES)));
        let agent_kind = Arc::new(Mutex::new(None));
        let alive = Arc::new(AtomicBool::new(true));

        let entry = Arc::new(PaneEntry {
            generation: RwLock::new(1),
            events: crate::events::Events::default(),
            input: Mutex::new(crate::agent_control::InputState::default()),
            instance_id: self.instance_id.clone(),
            id,
            args: args.to_vec(),
            name,
            shell: shell.to_string(),
            cwd,
            handle,
            output_tx,
            emulator,
            agent_kind,
            current_pid: Mutex::new(child_pid),
            current_size: Mutex::new((cols, rows)),
            requested_size: (cols, rows),
            closed: watch::channel(false).0,
            exited_at: Mutex::new(None),
            restart,
            alive,
        });

        let reader = entry
            .handle
            .master
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .try_clone_reader()
            .map_err(io::Error::other);
        let reader = match reader {
            Ok(reader) => reader,
            Err(error) => {
                let _ = entry.handle.child.lock().unwrap().kill();
                return Err(error);
            }
        };
        spawn_reader_thread(entry.clone(), reader);
        spawn_exit_monitor(entry.clone());

        let mut panes = self.panes.lock().unwrap();
        panes.insert(id, entry);
        evict_exited(&mut panes, MAX_EXITED_PANES);
        Ok(id)
    }

    pub fn list(&self) -> Vec<PaneInfo> {
        self.panes
            .lock()
            .unwrap()
            .iter()
            .map(|(id, entry)| PaneInfo {
                id: *id,
                shell: entry.shell.clone(),
                agent_kind: *entry.agent_kind.lock().unwrap(),
                running: Some(
                    entry.alive.load(Ordering::SeqCst)
                        && entry.current_pid.lock().unwrap().is_some(),
                ),
            })
            .collect()
    }

    pub fn resize(&self, id: u64, cols: u16, rows: u16) -> io::Result<()> {
        validate_size(cols, rows)?;
        let entry = self.panes.lock().unwrap().get(&id).cloned();
        match entry {
            Some(entry) => {
                // Serialize resize requests for this pane without holding the screen lock over ConPTY.
                let mut dimensions = entry.current_size.lock().unwrap();
                if *dimensions == (cols, rows) {
                    return Ok(());
                }
                self.backend.resize(&entry.handle, PtySize { cols, rows })?;
                entry.emulator.lock().unwrap().set_size(rows, cols);
                *dimensions = (cols, rows);
                Ok(())
            }
            None => Err(io::Error::new(io::ErrorKind::NotFound, "pane not found")),
        }
    }

    /// Permanently stops a pane: even if it was declared `restart`, it
    /// will not come back.
    pub fn kill(&self, id: u64) -> io::Result<()> {
        let entry = self
            .get(id)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "pane not found"))?;
        let _generation = entry.generation.read().unwrap();
        self.stop_entry(id, &entry)
    }
    /// Stops every pane ahead of a daemon shutdown.
    pub fn stop_all(&self, force: bool) -> io::Result<()> {
        let entries: Vec<_> = self
            .panes
            .lock()
            .unwrap()
            .iter()
            .map(|(id, entry)| (*id, entry.clone()))
            .collect();
        let running = entries
            .iter()
            .filter(|(_, entry)| {
                entry.alive.load(Ordering::SeqCst) && entry.current_pid.lock().unwrap().is_some()
            })
            .count();
        if running > 0 && !force {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("{running} pane(s) still running; use --yes to stop them too"),
            ));
        }
        for (id, entry) in entries {
            self.stop_entry(id, &entry)?;
        }
        Ok(())
    }

    pub(crate) fn stop_entry(&self, id: u64, entry: &Arc<PaneEntry>) -> io::Result<()> {
        entry.alive.store(false, Ordering::SeqCst);
        self.backend.kill(&entry.handle)?;
        self.panes.lock().unwrap().remove(&id);
        Ok(())
    }

    /// Kills the pane's current process without marking it dead — if
    /// `restart` is set, the reader thread relaunches it. Used by the
    /// watchdog to bounce a misbehaving process.
    pub fn kill_for_restart(&self, id: u64) -> io::Result<()> {
        let entry = self.panes.lock().unwrap().get(&id).cloned();
        match entry {
            Some(entry) => entry.handle.child.lock().unwrap().kill(),
            None => Err(io::Error::new(io::ErrorKind::NotFound, "pane not found")),
        }
    }

    pub fn get(&self, id: u64) -> Option<Arc<PaneEntry>> {
        self.panes.lock().unwrap().get(&id).cloned()
    }

    /// Snapshot of `(pane id, current pid, restart enabled)` for every
    /// live pane, used by the memory watchdog.
    pub fn pane_snapshot(&self) -> Vec<(u64, Option<u32>, bool)> {
        self.panes
            .lock()
            .unwrap()
            .iter()
            .map(|(id, entry)| (*id, *entry.current_pid.lock().unwrap(), entry.restart))
            .collect()
    }

    pub fn notify(&self, notification: Notification) {
        self.notifier.notify(notification);
    }
}

/// Drops the longest-exited panes beyond `limit`; running panes are never touched.
fn evict_exited(panes: &mut HashMap<u64, Arc<PaneEntry>>, limit: usize) {
    let mut exited: Vec<_> = panes
        .iter()
        .filter_map(|(id, entry)| entry.exited_at.lock().unwrap().map(|at| (at, *id)))
        .collect();
    exited.sort_unstable();
    let excess = exited.len().saturating_sub(limit);
    for (_, id) in exited.into_iter().take(excess) {
        panes.remove(&id);
    }
}

/// ConPTY stays open until its master is dropped, even after child exit.
/// Poll the child independently so the reader can drain and observe EOF.
fn spawn_exit_monitor(entry: Arc<PaneEntry>) {
    std::thread::spawn(move || {
        let mut observed_exit = None;
        loop {
            {
                let generation = entry.generation.read().unwrap();
                if observed_exit != Some(*generation) {
                    let exited = match entry.handle.child.lock().unwrap().try_wait() {
                        Ok(status) => status.is_some(),
                        Err(error) => {
                            daemon_log!("pane exit check failed: {error}");
                            false
                        }
                    };
                    if exited || !entry.alive.load(Ordering::SeqCst) {
                        observed_exit = Some(*generation);
                        *entry.current_pid.lock().unwrap() = None;
                        let master = entry.handle.master.lock().unwrap().take();
                        // ClosePseudoConsole may wait for output to drain. Never
                        // hold the lifecycle/master lock while dropping it.
                        drop(generation);
                        drop(master);
                        if !entry.restart || !entry.alive.load(Ordering::SeqCst) {
                            return;
                        }
                    }
                }
            }
            if !entry.alive.load(Ordering::SeqCst) {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    });
}

/// Streams a pane's PTY output for its lifetime, including across
/// restarts. Exits for good once the process dies without `restart`, or
/// once `kill` has marked the pane no longer alive.
fn spawn_reader_thread(entry: Arc<PaneEntry>, mut reader: Box<dyn Read + Send>) {
    std::thread::spawn(move || {
        loop {
            let mut buf = [0u8; 4096];
            let mut query_tail = Vec::new();
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let chunk = &buf[..n];
                        // Serialize screen updates and publication with attach
                        // snapshots: a subscriber sees each byte exactly once.
                        {
                            let mut emulator = entry.emulator.lock().unwrap();
                            emulator.process(chunk);
                            entry
                                .events
                                .push(ferrux_ipc::PaneEvent::OutputChanged { bytes: n });
                            if entry.output_tx.receiver_count() != 0 {
                                let _ = entry.output_tx.send(Arc::from(chunk));
                            }
                        }
                        answer_cursor_position_queries(
                            &mut query_tail,
                            chunk,
                            &entry.emulator,
                            &entry.handle.writer,
                        );
                        // No subscribers is fine; keep draining so the pane
                        // doesn't block on a full pipe.
                    }
                    Err(_) => break,
                }
            }

            let exit_code = entry
                .handle
                .child
                .lock()
                .unwrap()
                .try_wait()
                .ok()
                .flatten()
                .map(|status| status.exit_code());
            entry.events.finish(exit_code);

            if !entry.restart || !entry.alive.load(Ordering::SeqCst) {
                break;
            }

            // A fast-crashing shell must not create an unbounded restart storm.
            std::thread::sleep(Duration::from_millis(250));
            if !entry.alive.load(Ordering::SeqCst) {
                break;
            }

            let mut generation = entry.generation.write().unwrap();
            if !entry.alive.load(Ordering::SeqCst) {
                break;
            }
            let reference = format!("{}/{}/{}", entry.instance_id, entry.id, *generation + 1);
            let (cols, rows) = *entry.current_size.lock().unwrap();
            match ConPtyBackend::new().spawn_with_options(
                &entry.shell,
                &entry.args,
                PtySize { cols, rows },
                entry.cwd.as_deref(),
                &[("FERRUX_PANE_REF", &reference)],
            ) {
                Ok(new_handle) => {
                    let cloned = new_handle
                        .master
                        .lock()
                        .unwrap()
                        .as_ref()
                        .unwrap()
                        .try_clone_reader();
                    reader = match cloned {
                        Ok(reader) => reader,
                        Err(error) => {
                            let _ = new_handle.child.lock().unwrap().kill();
                            daemon_log!("replacement pane reader failed: {error}");
                            break;
                        }
                    };
                    *generation += 1;
                    entry.events.restart(*generation);
                    let new_pid = new_handle.child.lock().unwrap().process_id();
                    *entry.handle.child.lock().unwrap() = take_uniquely_owned(new_handle.child);
                    *entry.handle.master.lock().unwrap() = take_uniquely_owned(new_handle.master);
                    *entry.handle.writer.lock().unwrap() = take_uniquely_owned(new_handle.writer);
                    *entry.current_pid.lock().unwrap() = new_pid;
                    *entry.emulator.lock().unwrap() = Emulator::new(rows, cols, SCROLLBACK_LINES);
                    *entry.agent_kind.lock().unwrap() = None;
                }
                Err(e) => {
                    daemon_log!("pane restart failed: {e}");
                    break;
                }
            }
        }
        entry.alive.store(false, Ordering::SeqCst);
        *entry.current_pid.lock().unwrap() = None;
        *entry.exited_at.lock().unwrap() = Some(std::time::Instant::now());
        entry.closed.send_replace(true);
    });
}

/// Shares one process snapshot across all panes and notifies on agent
/// transitions. Re-reads current PIDs each tick to handle exit/restart;
/// an empty daemon does not enumerate OS processes.
pub async fn run_agent_detection(supervisor: Arc<Supervisor>) {
    loop {
        tokio::time::sleep(AGENT_POLL_INTERVAL).await;
        let entries: Vec<_> = supervisor
            .panes
            .lock()
            .unwrap()
            .iter()
            .map(|(id, entry)| (*id, entry.clone(), *entry.current_pid.lock().unwrap()))
            .collect();
        let roots: Vec<_> = entries.iter().filter_map(|(_, _, pid)| *pid).collect();
        let detected = match tokio::task::spawn_blocking(move || {
            ProcessNameDetector::new().detect_many(&roots)
        })
        .await
        {
            Ok(detected) => detected,
            Err(error) => {
                daemon_log!("agent detection failed: {error}");
                continue;
            }
        };
        let mut detected = detected.into_iter();
        for (id, entry, pid) in entries {
            let detected = if pid.is_some() {
                detected.next().flatten()
            } else {
                None
            };
            // Do not publish a stale classification across a restart.
            if *entry.current_pid.lock().unwrap() != pid {
                continue;
            }
            let last = *entry.agent_kind.lock().unwrap();
            if detected != last {
                *entry.agent_kind.lock().unwrap() = detected;
                match (last, detected) {
                    (None, Some(kind)) => supervisor.notify(Notification {
                        title: format!("{} — pane {id}", entry.shell),
                        body: format!("{kind:?} started"),
                    }),
                    (Some(kind), None) => supervisor.notify(Notification {
                        title: format!("{} — pane {id}", entry.shell),
                        body: format!("{kind:?} ended"),
                    }),
                    _ => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Silent;
    impl NotificationSink for Silent {
        fn notify(&self, _: Notification) {}
    }

    #[test]
    fn cursor_queries_split_across_reads_are_answered_once() {
        for split in 1..CURSOR_POSITION_QUERY.len() {
            let mut tail = Vec::new();
            let (first, second) = CURSOR_POSITION_QUERY.split_at(split);
            assert!(!contains_cursor_query(&mut tail, first));
            assert!(contains_cursor_query(&mut tail, second));
            assert!(!contains_cursor_query(&mut tail, b"text"));
        }
    }

    #[test]
    fn stopping_everything_needs_force_while_panes_run() {
        let supervisor = Supervisor::new(Arc::new(Silent));
        supervisor.stop_all(false).unwrap();
        supervisor.spawn_pane("cmd.exe", 80, 24, None).unwrap();
        let error = supervisor.stop_all(false).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(supervisor.list().len(), 1);
        supervisor.stop_all(true).unwrap();
        assert!(supervisor.list().is_empty());
    }

    #[test]
    fn only_the_longest_exited_panes_are_evicted() {
        let supervisor = Supervisor::new(Arc::new(Silent));
        let ids: Vec<_> = (0..3)
            .map(|_| supervisor.spawn_pane("cmd.exe", 80, 24, None).unwrap())
            .collect();
        let now = std::time::Instant::now();
        for (age, id) in [(1, ids[0]), (9, ids[1])] {
            *supervisor.get(id).unwrap().exited_at.lock().unwrap() =
                Some(now - Duration::from_millis(age));
        }
        evict_exited(&mut supervisor.panes.lock().unwrap(), 2);
        assert_eq!(supervisor.list().len(), 3);
        let evicted = supervisor.get(ids[1]).unwrap();
        evict_exited(&mut supervisor.panes.lock().unwrap(), 1);
        assert!(supervisor.get(ids[1]).is_none());
        let _ = supervisor.stop_entry(ids[1], &evicted);
        for id in [ids[0], ids[2]] {
            supervisor.kill(id).unwrap();
        }
    }
}
