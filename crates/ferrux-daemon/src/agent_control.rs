use crate::supervisor::{PaneEntry, Supervisor};
use ferrux_core::domain::agent::AgentKind;
use ferrux_ipc::{AutomationRequest as A, AutomationResult as R, *};
use std::collections::{HashMap, VecDeque};
use std::io::{self, Write};
use std::sync::atomic::Ordering;
use std::sync::{Arc, RwLockReadGuard};

#[derive(Default)]
pub(crate) struct InputState {
    clients: usize,
    writing: bool,
    shared: bool,
}

pub(crate) struct InputLease {
    entry: Arc<PaneEntry>,
    writer: bool,
}
impl Drop for InputLease {
    fn drop(&mut self) {
        let mut state = self.entry.input.lock().unwrap();
        if self.writer {
            state.writing = false;
            state.shared = false;
        } else {
            state.clients -= 1;
        }
    }
}
impl PaneEntry {
    pub(crate) fn attach_input(self: &Arc<Self>) -> io::Result<InputLease> {
        let mut state = self.input.lock().unwrap();
        if state.writing && !state.shared {
            return Err(conflict("an exclusive automation write is in progress"));
        }
        state.clients += 1;
        Ok(InputLease {
            entry: self.clone(),
            writer: false,
        })
    }
    fn write_input(self: &Arc<Self>, shared: bool) -> io::Result<InputLease> {
        let mut state = self.input.lock().unwrap();
        if state.writing || (state.clients > 0 && !shared) {
            return Err(conflict("pane has competing input; detach interactive clients or explicitly use --shared-input"));
        }
        state.writing = true;
        state.shared = shared;
        Ok(InputLease {
            entry: self.clone(),
            writer: true,
        })
    }
    pub(crate) fn checked_generation(
        &self,
        reference: &PaneReference,
    ) -> io::Result<RwLockReadGuard<'_, u64>> {
        let generation = self.generation.read().unwrap();
        if *generation != reference.generation {
            return Err(conflict(
                "pane process generation changed; inspect a fresh reference",
            ));
        }
        Ok(generation)
    }
    fn details(&self, generation: u64) -> PaneDetails {
        let (cols, rows) = *self.current_size.lock().unwrap();
        let agent_kind = self
            .agent_kind
            .lock()
            .unwrap()
            .map(agent_name)
            .map(str::to_owned);
        PaneDetails {
            reference: format!("{}/{}/{generation}", self.instance_id, self.id),
            instance_id: self.instance_id.clone(),
            id: self.id,
            generation,
            name: self.name.clone(),
            shell: self.shell.clone(),
            args: self.args.clone(),
            cwd: self.cwd.clone(),
            cols,
            rows,
            running: self.alive.load(Ordering::SeqCst)
                && self.current_pid.lock().unwrap().is_some(),
            agent_kind,
            agent_evidence: "process_name".into(),
            task_state: None,
            input_clients: self.input.lock().unwrap().clients,
        }
    }
}

struct CacheEntry {
    fingerprint: String,
    result: Option<Response>,
}
#[derive(Default)]
pub(crate) struct AutomationState {
    cache: HashMap<String, CacheEntry>,
    order: VecDeque<String>,
}
impl AutomationState {
    fn begin(&mut self, key: &str, fingerprint: String) -> io::Result<Option<Response>> {
        if let Some(entry) = self.cache.get(key) {
            if entry.fingerprint != fingerprint {
                return Err(conflict("request ID was already used for different input"));
            }
            let mut result = entry.result.clone().ok_or_else(|| {
                conflict("request is still in progress; inspect state before retrying")
            })?;
            if let Response::Automation { result } = &mut result {
                match result {
                    R::Written { deduplicated, .. } => *deduplicated = true,
                    R::Created { changed, .. } => *changed = false,
                    _ => {}
                }
            }
            return Ok(Some(result));
        }
        if self.cache.len() >= MUTATION_CACHE_SIZE {
            let index = self
                .order
                .iter()
                .position(|key| self.cache[key].result.is_some())
                .ok_or_else(|| conflict("mutation cache is full of pending requests"))?;
            let oldest = self.order.remove(index).unwrap();
            self.cache.remove(&oldest);
        }
        self.order.push_back(key.to_owned());
        self.cache.insert(
            key.to_owned(),
            CacheEntry {
                fingerprint,
                result: None,
            },
        );
        Ok(None)
    }
}

impl Supervisor {
    pub(crate) fn automation_request(&self, instance: &str, request: A) -> Response {
        let response = || -> io::Result<Response> {
            if instance != self.instance_id {
                return Err(conflict(
                    "daemon instance changed; obtain fresh pane references",
                ));
            }
            let key = match &request {
                A::Create { request_id, .. } | A::Write { request_id, .. } => {
                    Some(request_id.clone())
                }
                _ => None,
            };
            if let Some(key) = &key {
                if key.len() > 180
                    || !key.starts_with(&format!("{}/", self.instance_id))
                    || key.len() <= 37
                    || !key
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"/-_.".contains(&c))
                {
                    return Err(conflict("request ID must be INSTANCE/KEY for the current daemon; use a fresh scoped key"));
                }
                let fingerprint = serde_json::to_string(&request)?;
                if fingerprint.len() > 128 * 1024 {
                    return Err(invalid("mutation input exceeds its bound"));
                }
                if let Some(cached) = self.automation.lock().unwrap().begin(key, fingerprint)? {
                    return Ok(cached);
                }
            }
            let result = self
                .perform(request)
                .map(|result| Response::Automation { result })
                .unwrap_or_else(Response::error);
            if let Some(key) = key {
                if let Some(entry) = self.automation.lock().unwrap().cache.get_mut(&key) {
                    entry.result = Some(result.clone());
                }
            }
            Ok(result)
        };
        response().unwrap_or_else(Response::error)
    }

    fn perform(&self, request: A) -> io::Result<R> {
        match request {
            A::Create {
                mut spec,
                request_id,
            } => {
                validate_launch_spec(&mut spec)?;
                let pane = self.create_agent_pane(&spec, None)?;
                Ok(R::Created {
                    pane: Box::new(pane),
                    changed: true,
                    request_id: Some(request_id),
                })
            }
            A::Ensure { name, mut spec } => {
                validate_name(&name)?;
                validate_launch_spec(&mut spec)?;
                // Serialize lookup and spawn, including simultaneous ensure calls.
                let _state = self.automation.lock().unwrap();
                let existing = self
                    .panes
                    .lock()
                    .unwrap()
                    .values()
                    .find(|p| p.name.as_deref() == Some(&name))
                    .cloned();
                if let Some(entry) = existing {
                    let generation = *entry.generation.read().unwrap();
                    let pane = entry.details(generation);
                    if pane.shell != spec.shell
                        || pane.args != spec.args
                        || pane.cwd.as_deref() != Some(&spec.cwd)
                        || entry.requested_size != (spec.cols, spec.rows)
                        || !pane.running
                    {
                        return Err(conflict(
                            "named pane exists with a different launch spec or stopped process",
                        ));
                    }
                    return Ok(R::Created {
                        pane: Box::new(pane),
                        changed: false,
                        request_id: None,
                    });
                }
                Ok(R::Created {
                    pane: Box::new(self.create_agent_pane(&spec, Some(name))?),
                    changed: true,
                    request_id: None,
                })
            }
            A::List {
                agent,
                running,
                limit,
                cursor,
            } => {
                if !(1..=MAX_PAGE_SIZE).contains(&limit) {
                    return Err(invalid("limit must be 1-100"));
                }
                if agent
                    .as_deref()
                    .is_some_and(|a| !["codex", "claude_code", "unknown"].contains(&a))
                {
                    return Err(invalid("unsupported agent filter"));
                }
                let after = if let Some(cursor) = cursor {
                    let fields: Vec<_> = cursor.split('/').collect();
                    if fields.len() != 4
                        || fields[0] != self.instance_id
                        || fields[2] != agent.as_deref().unwrap_or("all")
                        || fields[3] != if running { "running" } else { "all" }
                    {
                        return Err(conflict(
                            "cursor belongs to another instance or filter; start a new list",
                        ));
                    }
                    fields[1]
                        .parse::<u64>()
                        .map_err(|_| invalid("invalid cursor"))?
                } else {
                    0
                };
                let mut entries: Vec<_> = self
                    .panes
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|(id, _)| **id > after)
                    .map(|(_, p)| p.clone())
                    .collect();
                entries.sort_by_key(|p| p.id);
                let mut panes = Vec::new();
                let mut response_bytes = 0;
                let mut more = false;
                for entry in entries {
                    let generation = entry.generation.read().unwrap();
                    let pane = entry.details(*generation);
                    if running && !pane.running
                        || agent
                            .as_ref()
                            .is_some_and(|a| pane.agent_kind.as_ref() != Some(a))
                    {
                        continue;
                    }
                    let bytes = serde_json::to_vec(&pane)?.len();
                    if bytes > 512 * 1024 {
                        return Err(invalid("pane metadata exceeds the list byte limit"));
                    }
                    if panes.len() == limit as usize || response_bytes + bytes > 512 * 1024 {
                        more = true;
                        break;
                    }
                    response_bytes += bytes;
                    panes.push(pane);
                }
                let next_cursor = if more {
                    Some(format!(
                        "{}/{}/{}/{}",
                        self.instance_id,
                        panes.last().unwrap().id,
                        agent.as_deref().unwrap_or("all"),
                        if running { "running" } else { "all" }
                    ))
                } else {
                    None
                };
                Ok(R::Page {
                    panes,
                    next_cursor,
                    instance_id: self.instance_id.clone(),
                })
            }
            A::Inspect { reference } => {
                let (entry, parsed) = self.resolve(&reference)?;
                let generation = entry.checked_generation(&parsed)?;
                Ok(R::Pane {
                    pane: Box::new(entry.details(*generation)),
                })
            }
            A::Capture {
                reference,
                tail,
                max_bytes,
            } => {
                if max_bytes == 0
                    || max_bytes > MAX_CAPTURE_BYTES
                    || tail.is_some_and(|n| n == 0 || n > 1000)
                {
                    return Err(invalid(
                        "capture requires max-bytes 1-65536 and tail 1-1000",
                    ));
                }
                let (entry, parsed) = self.resolve(&reference)?;
                let _generation = entry.checked_generation(&parsed)?;
                let emulator = entry.emulator.lock().unwrap();
                let (mut text, mut truncated, history_limit_reached) = emulator.capture(tail);
                let (rows, cols) = emulator.screen().size();
                if text.len() > max_bytes as usize {
                    let mut start = text.len() - max_bytes as usize;
                    while !text.is_char_boundary(start) {
                        start += 1;
                    }
                    text = text[start..].to_owned();
                    truncated = true;
                }
                let event_cursor = entry.events.cursor(&reference);
                Ok(R::Capture {
                    event_cursor,
                    reference,
                    text,
                    cols,
                    rows,
                    truncated,
                    history_limit_reached,
                    captured_at_unix_ms: std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_millis() as u64,
                    scope: if tail.is_some() {
                        "retained_tail"
                    } else {
                        "screen"
                    }
                    .into(),
                })
            }
            A::Write {
                reference,
                text,
                enter,
                shared_input,
                mode,
                request_id,
            } => {
                if text.len() > MAX_INPUT_BYTES {
                    return Err(invalid("stdin exceeds 16384 UTF-8 bytes"));
                }
                let (entry, parsed) = self.resolve(&reference)?;
                let _generation = entry.checked_generation(&parsed)?;
                if !entry.alive.load(Ordering::SeqCst)
                    || entry.current_pid.lock().unwrap().is_none()
                {
                    return Err(conflict("pane process has stopped"));
                }
                let _lease = entry.write_input(shared_input)?;
                let bytes = input_bytes(
                    &text,
                    enter,
                    mode,
                    entry.emulator.lock().unwrap().screen().bracketed_paste(),
                )?;
                // Runs on a blocking worker; kill uses a separate child handle and
                // can unblock a stuck writer without acquiring the writer mutex.
                entry
                    .handle
                    .writer
                    .lock()
                    .unwrap()
                    .write_all(&bytes)
                    .map_err(|e| {
                        io::Error::new(
                            e.kind(),
                            format!("PTY write failed; some bytes may have been accepted: {e}"),
                        )
                    })?;
                Ok(R::Written {
                    reference,
                    request_id,
                    bytes_accepted: bytes.len(),
                    deduplicated: false,
                })
            }
            A::Kill {
                reference,
                dry_run,
                if_exists,
            } => {
                let parsed: PaneReference = reference.parse()?;
                if parsed.instance_id != self.instance_id {
                    return Err(conflict("reference belongs to another daemon instance"));
                }
                let entry = self.get(parsed.id);
                let Some(entry) = entry else {
                    if if_exists {
                        return Ok(R::Killed {
                            reference,
                            killed: false,
                            dry_run,
                            pane: None,
                        });
                    }
                    return Err(io::Error::new(
                        io::ErrorKind::NotFound,
                        format!("pane {} not found", parsed.id),
                    ));
                };
                let generation = entry.checked_generation(&parsed)?;
                let pane = entry.details(*generation);
                if !dry_run {
                    self.stop_entry(parsed.id, &entry)?;
                }
                Ok(R::Killed {
                    reference,
                    killed: !dry_run,
                    dry_run,
                    pane: Some(Box::new(pane)),
                })
            }
        }
    }
    pub(crate) fn resolve(&self, value: &str) -> io::Result<(Arc<PaneEntry>, PaneReference)> {
        let reference: PaneReference = value.parse()?;
        if reference.instance_id != self.instance_id {
            return Err(conflict("reference belongs to another daemon instance"));
        }
        let entry = self.get(reference.id).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("pane {} not found", reference.id),
            )
        })?;
        Ok((entry, reference))
    }
    fn create_agent_pane(
        &self,
        spec: &LaunchSpec,
        name: Option<String>,
    ) -> io::Result<PaneDetails> {
        let id = self.spawn_config(
            &spec.shell,
            &spec.args,
            spec.cols,
            spec.rows,
            false,
            Some(spec.cwd.clone()),
            name,
        )?;
        let entry = self
            .get(id)
            .ok_or_else(|| conflict("pane was removed during creation"))?;
        let generation = *entry.generation.read().unwrap();
        Ok(entry.details(generation))
    }
}

pub(crate) fn new_instance_id() -> String {
    let mut guid: windows_sys::core::GUID = unsafe { std::mem::zeroed() };
    let status = unsafe { windows_sys::Win32::System::Com::CoCreateGuid(&mut guid) };
    assert!(
        status >= 0,
        "Windows could not allocate a daemon instance GUID: {status}"
    );
    format!(
        "{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{}",
        guid.data1,
        guid.data2,
        guid.data3,
        guid.data4[0],
        guid.data4[1],
        guid.data4[2..]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    )
}
fn agent_name(kind: AgentKind) -> &'static str {
    match kind {
        AgentKind::Codex => "codex",
        AgentKind::ClaudeCode => "claude_code",
        AgentKind::Unknown => "unknown",
    }
}
fn conflict(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::AlreadyExists, message)
}
fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}
fn input_bytes(text: &str, enter: bool, mode: InputMode, bracketed: bool) -> io::Result<Vec<u8>> {
    let mut bytes = match mode {
        InputMode::Literal => text.as_bytes().to_vec(),
        InputMode::Paste => {
            if text.contains('\x1b') {
                return Err(invalid("paste input cannot contain escape bytes"));
            }
            let normalized = text
                .replace("\r\n", "\n")
                .replace('\r', "\n")
                .replace('\n', "\r");
            if bracketed {
                format!("\x1b[200~{normalized}\x1b[201~").into_bytes()
            } else {
                normalized.into_bytes()
            }
        }
    };
    if enter {
        bytes.push(b'\r');
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrux_core::ports::notification_sink::{Notification, NotificationSink};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    struct Silent;
    impl NotificationSink for Silent {
        fn notify(&self, _: Notification) {}
    }
    struct Fixture(Arc<Supervisor>);
    impl Fixture {
        fn new() -> Self {
            Self(Arc::new(Supervisor::new(Arc::new(Silent))))
        }
        fn spec(&self) -> LaunchSpec {
            LaunchSpec {
                shell: "cmd.exe".into(),
                args: vec!["/d".into(), "/q".into()],
                cwd: std::env::current_dir()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned(),
                cols: 100,
                rows: 25,
            }
        }
        fn call(&self, request: A) -> Response {
            self.0.automation_request(&self.0.instance_id, request)
        }
        fn key(&self, name: &str) -> String {
            format!("{}/{name}", self.0.instance_id)
        }
        fn create(&self) -> PaneDetails {
            match self.call(A::Create {
                spec: self.spec(),
                request_id: self.key("create"),
            }) {
                Response::Automation {
                    result: R::Created { pane, .. },
                } => *pane,
                other => panic!("create failed: {other:?}"),
            }
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let ids: Vec<_> = self.0.list().iter().map(|p| p.id).collect();
            for id in ids {
                let _ = self.0.kill(id);
            }
        }
    }
    fn error(response: Response, code: ErrorCode) {
        assert!(
            matches!(response, Response::Error { code: Some(actual), .. } if actual == code),
            "expected {code:?}"
        );
    }
    fn capture(fixture: &Fixture, reference: &str, max_bytes: u32) -> (String, bool) {
        match fixture.call(A::Capture {
            reference: reference.into(),
            tail: None,
            max_bytes,
        }) {
            Response::Automation {
                result: R::Capture {
                    text, truncated, ..
                },
            } => (text, truncated),
            other => panic!("capture failed: {other:?}"),
        }
    }
    /// Only bounds a failing test; a loaded machine can take seconds to start a shell.
    const PATIENCE: Duration = Duration::from_secs(30);
    fn wait_for_marker(fixture: &Fixture, reference: &str, marker: &str) {
        let end = Instant::now() + PATIENCE;
        while Instant::now() < end {
            if capture(fixture, reference, MAX_CAPTURE_BYTES)
                .0
                .contains(marker)
            {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!(
            "marker {marker:?} did not appear: {}",
            capture(fixture, reference, MAX_CAPTURE_BYTES).0
        );
    }

    #[test]
    fn ensure_is_atomic_and_rejects_different_specs() {
        let fixture = Fixture::new();
        let mut workers = Vec::new();
        for _ in 0..4 {
            let owner = fixture.0.clone();
            let spec = fixture.spec();
            workers.push(std::thread::spawn(move || {
                owner.automation_request(
                    &owner.instance_id,
                    A::Ensure {
                        name: "worker".into(),
                        spec,
                    },
                )
            }));
        }
        let mut changed = 0;
        let mut references = Vec::new();
        for worker in workers {
            match worker.join().unwrap() {
                Response::Automation {
                    result:
                        R::Created {
                            pane, changed: c, ..
                        },
                } => {
                    changed += usize::from(c);
                    references.push(pane.reference);
                }
                other => panic!("ensure failed: {other:?}"),
            }
        }
        assert_eq!(changed, 1);
        assert!(references.iter().all(|r| r == &references[0]));
        // An attached client resizing the pane must not break later reuse.
        fixture.0.resize(fixture.0.list()[0].id, 90, 20).unwrap();
        assert!(matches!(
            fixture.call(A::Ensure {
                name: "worker".into(),
                spec: fixture.spec(),
            }),
            Response::Automation {
                result: R::Created { changed: false, .. }
            }
        ));
        let mut spec = fixture.spec();
        spec.args.push("different".into());
        error(
            fixture.call(A::Ensure {
                name: "worker".into(),
                spec,
            }),
            ErrorCode::Conflict,
        );
    }
    #[test]
    fn create_retries_return_original_resource_and_detect_changed_input() {
        let fixture = Fixture::new();
        let pane = fixture.create();
        match fixture.call(A::Create {
            spec: fixture.spec(),
            request_id: fixture.key("create"),
        }) {
            Response::Automation {
                result:
                    R::Created {
                        pane: again,
                        changed,
                        ..
                    },
            } => {
                assert_eq!(pane.reference, again.reference);
                assert!(!changed);
            }
            other => panic!("retry failed: {other:?}"),
        }
        assert_eq!(fixture.0.list().len(), 1);
        let mut spec = fixture.spec();
        spec.rows += 1;
        error(
            fixture.call(A::Create {
                spec,
                request_id: fixture.key("create"),
            }),
            ErrorCode::Conflict,
        );
        error(
            fixture.call(A::Create {
                spec: fixture.spec(),
                request_id: "stale/request".into(),
            }),
            ErrorCode::Conflict,
        );
    }
    #[test]
    fn terminal_capture_is_bounded_and_does_not_change_an_attached_view() {
        let fixture = Fixture::new();
        let pane = fixture.create();
        let entry = fixture.0.get(pane.id).unwrap();
        wait_for_marker(&fixture, &pane.reference, ">");
        let _attachment = entry.attach_input().unwrap();
        {
            let mut emulator = entry.emulator.lock().unwrap();
            emulator.process(
                "\x1b[2J\x1b[H\x1b[32m\u{5de5}\u{7a0b} caf\u{e9} \u{1f44b}\x1b[0m".as_bytes(),
            );
        }
        let (text, truncated) = capture(&fixture, &pane.reference, 7);
        assert!(truncated);
        assert!(text.len() <= 7);
        assert!(!text.contains('\x1b'));
        let full = capture(&fixture, &pane.reference, MAX_CAPTURE_BYTES).0;
        assert!(full.contains("\u{5de5}\u{7a0b} caf\u{e9} \u{1f44b}"));
        assert_eq!(entry.input.lock().unwrap().clients, 1);
    }
    #[test]
    fn stale_instances_generations_and_numeric_targets_never_write_or_kill() {
        let fixture = Fixture::new();
        let pane = fixture.create();
        let other = Fixture::new();
        error(
            other.call(A::Kill {
                reference: pane.reference.clone(),
                dry_run: false,
                if_exists: true,
            }),
            ErrorCode::Conflict,
        );
        error(
            fixture.call(A::Inspect {
                reference: pane.id.to_string(),
            }),
            ErrorCode::InvalidInput,
        );
        *fixture.0.get(pane.id).unwrap().generation.write().unwrap() += 1;
        error(
            fixture.call(A::Kill {
                reference: pane.reference.clone(),
                dry_run: false,
                if_exists: true,
            }),
            ErrorCode::Conflict,
        );
        error(
            fixture.call(A::Write {
                reference: pane.reference,
                text: "echo should-not-run".into(),
                enter: true,
                shared_input: false,
                mode: InputMode::Literal,
                request_id: fixture.key("stale-write"),
            }),
            ErrorCode::Conflict,
        );
        assert_eq!(fixture.0.list().len(), 1);
    }
    #[test]
    fn preview_has_no_effect_and_if_exists_is_an_explicit_noop() {
        let fixture = Fixture::new();
        let pane = fixture.create();
        match fixture.call(A::Kill {
            reference: pane.reference.clone(),
            dry_run: true,
            if_exists: false,
        }) {
            Response::Automation {
                result:
                    R::Killed {
                        killed,
                        dry_run,
                        pane: Some(target),
                        ..
                    },
            } => {
                assert!(!killed);
                assert!(dry_run);
                assert_eq!(target.id, pane.id);
            }
            other => panic!("bad preview: {other:?}"),
        }
        assert_eq!(fixture.0.list().len(), 1);
        fixture.0.kill(pane.id).unwrap();
        match fixture.call(A::Kill {
            reference: pane.reference,
            dry_run: false,
            if_exists: true,
        }) {
            Response::Automation {
                result: R::Killed { killed, pane, .. },
            } => {
                assert!(!killed);
                assert!(pane.is_none());
            }
            other => panic!("bad noop: {other:?}"),
        }
    }
    #[test]
    fn cursor_pages_are_sorted_and_bound_to_instance_and_filters() {
        let fixture = Fixture::new();
        fixture.create();
        fixture.call(A::Ensure {
            name: "second".into(),
            spec: fixture.spec(),
        });
        let cursor = match fixture.call(A::List {
            agent: None,
            running: false,
            limit: 1,
            cursor: None,
        }) {
            Response::Automation {
                result:
                    R::Page {
                        panes,
                        next_cursor: Some(cursor),
                        ..
                    },
            } => {
                assert_eq!(panes.len(), 1);
                cursor
            }
            other => panic!("bad page: {other:?}"),
        };
        match fixture.call(A::List {
            agent: None,
            running: false,
            limit: 1,
            cursor: Some(cursor.clone()),
        }) {
            Response::Automation {
                result: R::Page {
                    panes, next_cursor, ..
                },
            } => {
                assert_eq!(panes.len(), 1);
                assert!(next_cursor.is_none());
            }
            other => panic!("bad next page: {other:?}"),
        }
        error(
            fixture.call(A::List {
                agent: Some("codex".into()),
                running: false,
                limit: 1,
                cursor: Some(cursor),
            }),
            ErrorCode::Conflict,
        );
    }
    #[test]
    fn write_receipts_deduplicate_and_attached_input_requires_opt_in() {
        let fixture = Fixture::new();
        let pane = fixture.create();
        let entry = fixture.0.get(pane.id).unwrap();
        // Wait until ConPTY's startup exchange has completed before sending input.
        wait_for_marker(&fixture, &pane.reference, ">");
        let attachment = entry.attach_input().unwrap();
        let request = |shared, key: &str| A::Write {
            reference: pane.reference.clone(),
            text: "echo ferrux-write-marker".into(),
            enter: true,
            shared_input: shared,
            mode: InputMode::Literal,
            request_id: fixture.key(key),
        };
        error(
            fixture.call(request(false, "exclusive")),
            ErrorCode::Conflict,
        );
        match fixture.call(request(true, "shared")) {
            Response::Automation {
                result: R::Written { deduplicated, .. },
            } => assert!(!deduplicated),
            other => panic!("write failed: {other:?}"),
        }
        match fixture.call(request(true, "shared")) {
            Response::Automation {
                result: R::Written { deduplicated, .. },
            } => assert!(deduplicated),
            other => panic!("retry failed: {other:?}"),
        }
        wait_for_marker(&fixture, &pane.reference, "ferrux-write-marker");
        drop(attachment);
        assert_eq!(entry.input.lock().unwrap().clients, 0);
    }
    #[test]
    fn launch_args_and_child_reference_survive_real_process_restarts() {
        let fixture = Fixture::new();
        let id = fixture
            .0
            .spawn_config(
                "cmd.exe",
                &["/d".into(), "/c".into(), "echo %FERRUX_PANE_REF%".into()],
                100,
                25,
                true,
                Some(fixture.spec().cwd),
                None,
            )
            .unwrap();
        let entry = fixture.0.get(id).unwrap();
        let end = Instant::now() + PATIENCE;
        while *entry.generation.read().unwrap() < 2 && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(10));
        }
        let generation = *entry.generation.read().unwrap();
        assert!(generation >= 2);
        let stale = format!("{}/{id}/1", fixture.0.instance_id);
        error(
            fixture.call(A::Inspect { reference: stale }),
            ErrorCode::Conflict,
        );
        let held_generation = entry.generation.read().unwrap();
        let reference = format!("{}/{id}/{}", fixture.0.instance_id, *held_generation);
        // Keep the lifecycle stable while examining the replacement's output.
        let end = Instant::now() + PATIENCE;
        while !entry
            .emulator
            .lock()
            .unwrap()
            .screen()
            .contents()
            .contains(&reference)
            && Instant::now() < end
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(entry
            .emulator
            .lock()
            .unwrap()
            .screen()
            .contents()
            .contains(&reference));
    }
    #[test]
    fn kill_can_complete_while_a_write_is_blocked_and_duplicate_pending_is_rejected() {
        struct Blocked {
            entered: mpsc::Sender<()>,
            release: mpsc::Receiver<()>,
        }
        impl Write for Blocked {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                self.entered.send(()).unwrap();
                self.release.recv_timeout(PATIENCE).unwrap();
                Ok(bytes.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let fixture = Fixture::new();
        let pane = fixture.create();
        wait_for_marker(&fixture, &pane.reference, ">");
        let entry = fixture.0.get(pane.id).unwrap();
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let original = std::mem::replace(
            &mut *entry.handle.writer.lock().unwrap(),
            Box::new(Blocked {
                entered: entered_tx,
                release: release_rx,
            }),
        );
        let request = A::Write {
            reference: pane.reference.clone(),
            text: "x".into(),
            enter: false,
            shared_input: false,
            mode: InputMode::Literal,
            request_id: fixture.key("blocked"),
        };
        let owner = fixture.0.clone();
        let in_flight = request.clone();
        let worker =
            std::thread::spawn(move || owner.automation_request(&owner.instance_id, in_flight));
        entered_rx.recv_timeout(PATIENCE).unwrap();
        error(fixture.call(request), ErrorCode::Conflict);
        let killed = fixture.call(A::Kill {
            reference: pane.reference,
            dry_run: false,
            if_exists: false,
        });
        release_tx.send(()).unwrap();
        assert!(matches!(
            killed,
            Response::Automation {
                result: R::Killed { killed: true, .. }
            }
        ));
        assert!(matches!(
            worker.join().unwrap(),
            Response::Automation {
                result: R::Written { .. }
            }
        ));
        drop(original);
    }
    #[test]
    fn input_modes_preserve_literal_and_deliberately_normalize_paste() {
        assert_eq!(
            input_bytes("a\r\nb\nc", false, InputMode::Literal, true).unwrap(),
            b"a\r\nb\nc"
        );
        assert_eq!(
            input_bytes("a\r\nb\nc", true, InputMode::Paste, true).unwrap(),
            b"\x1b[200~a\rb\rc\x1b[201~\r"
        );
        assert!(input_bytes("\x1b[201~", false, InputMode::Paste, true).is_err());
    }
}

#[cfg(test)]
mod cache_tests {
    use super::*;
    #[test]
    fn completed_receipts_are_bounded_without_evicting_pending_mutations() {
        let mut state = AutomationState::default();
        state.begin("pending", "original".into()).unwrap();
        for index in 0..MUTATION_CACHE_SIZE + 10 {
            let key = format!("completed-{index}");
            state.begin(&key, "same".into()).unwrap();
            state.cache.get_mut(&key).unwrap().result = Some(Response::Ok);
        }
        assert_eq!(state.cache.len(), MUTATION_CACHE_SIZE);
        assert!(state.cache.contains_key("pending"));
        assert!(state.begin("pending", "original".into()).is_err());
        assert!(state.begin("pending", "changed".into()).is_err());
        assert!(!state.cache.contains_key("completed-0"));
    }
}
