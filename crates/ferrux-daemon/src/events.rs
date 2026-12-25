use std::collections::VecDeque;
use std::io;
use std::sync::Mutex;
use std::time::Duration;

use ferrux_ipc::{
    write_message, EventEnd, EventFrame, PaneEvent, Response, MAX_EVENTS, MAX_EVENT_WAIT_MS,
};
use tokio::io::AsyncWrite;
use tokio::sync::watch;
use tokio::time::{sleep_until, Instant};

use crate::supervisor::Supervisor;

const RETAINED: usize = 256;

pub(crate) struct Events {
    state: Mutex<State>,
    changed: watch::Sender<()>,
}

struct State {
    generation: u64,
    next: u64,
    /// Highest sequence a client may already hold a cursor for. Output is only
    /// merged into newer entries, so a delivered event never changes.
    exposed: u64,
    entries: VecDeque<PaneEvent>,
    end: Option<EventEnd>,
}

impl Default for Events {
    fn default() -> Self {
        Self {
            state: Mutex::new(State {
                generation: 1,
                next: 1,
                exposed: 0,
                entries: VecDeque::new(),
                end: None,
            }),
            changed: watch::channel(()).0,
        }
    }
}

impl Events {
    pub fn push(&self, event: PaneEvent) {
        let mut state = self.state.lock().unwrap();
        state.push(event);
        self.changed.send_replace(());
    }

    pub fn finish(&self, exit_code: Option<u32>) {
        let mut state = self.state.lock().unwrap();
        state.end = Some(if let Some(exit_code) = exit_code {
            state.push(PaneEvent::ProcessExited { exit_code });
            EventEnd::ProcessExited
        } else {
            EventEnd::TerminalClosed
        });
        self.changed.send_replace(());
    }

    pub fn restart(&self, generation: u64) {
        *self.state.lock().unwrap() = State {
            generation,
            next: 1,
            exposed: 0,
            entries: VecDeque::new(),
            end: None,
        };
        self.changed.send_replace(());
    }

    pub fn cursor(&self, reference: &str) -> String {
        cursor(reference, self.state.lock().unwrap().expose_latest())
    }
}

enum Read {
    Item(PaneEvent),
    Gap(u64),
    End(EventEnd),
    Wait,
}

impl State {
    fn expose_latest(&mut self) -> u64 {
        self.exposed = self.next - 1;
        self.exposed
    }

    fn push(&mut self, event: PaneEvent) {
        if self.exposed < self.next - 1 {
            if let (
                Some(PaneEvent::OutputChanged { bytes: total }),
                PaneEvent::OutputChanged { bytes },
            ) = (self.entries.back_mut(), &event)
            {
                *total += bytes;
                return;
            }
        }
        if self.entries.len() == RETAINED {
            self.entries.pop_front();
        }
        self.entries.push_back(event);
        self.next += 1;
    }

    fn read(&mut self, generation: u64, after: u64) -> Read {
        if self.generation != generation {
            return Read::End(EventEnd::ReferenceChanged);
        }
        let first = self.next - self.entries.len() as u64;
        let wanted = after + 1;
        if wanted < first {
            return Read::Gap(first - wanted);
        }
        if let Some(event) = self.entries.get((wanted - first) as usize) {
            self.exposed = self.exposed.max(wanted);
            return Read::Item(event.clone());
        }
        self.end.clone().map_or(Read::Wait, Read::End)
    }
}

fn cursor(reference: &str, sequence: u64) -> String {
    format!("{reference}/{sequence}")
}

pub(crate) async fn stream<W: AsyncWrite + Unpin>(
    pipe: &mut W,
    supervisor: &Supervisor,
    reference: &str,
    since: Option<&str>,
    max_events: u16,
    timeout_ms: u64,
) -> io::Result<()> {
    let (entry, generation, mut after) =
        match prepare(supervisor, reference, since, max_events, timeout_ms) {
            Ok(prepared) => prepared,
            Err(error) => return write_message(pipe, &Response::error(error)).await,
        };
    let mut changed = entry.events.changed.subscribe();
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    write_message(pipe, &Response::Ok).await?;
    let mut sent = 0;
    let reason = loop {
        let read = entry.events.state.lock().unwrap().read(generation, after);
        match read {
            Read::Item(event) => {
                after += 1;
                write_message(
                    pipe,
                    &EventFrame::Event {
                        cursor: cursor(reference, after),
                        event,
                    },
                )
                .await?;
                sent += 1;
                if sent == max_events {
                    break EventEnd::Limit;
                }
            }
            Read::Gap(missed) => {
                write_message(pipe, &EventFrame::Gap { missed }).await?;
                break EventEnd::Gap;
            }
            Read::End(reason) => break reason,
            Read::Wait => {
                tokio::select! {
                    _ = sleep_until(deadline) => break EventEnd::Timeout,
                    _ = changed.changed() => {}
                }
            }
        }
        if Instant::now() >= deadline {
            break EventEnd::Timeout;
        }
    };
    let next_cursor = (!matches!(reason, EventEnd::Gap | EventEnd::ReferenceChanged))
        .then(|| cursor(reference, after));
    write_message(
        pipe,
        &EventFrame::End {
            reason,
            next_cursor,
        },
    )
    .await
}

fn prepare(
    supervisor: &Supervisor,
    reference: &str,
    since: Option<&str>,
    max_events: u16,
    timeout_ms: u64,
) -> io::Result<(std::sync::Arc<crate::supervisor::PaneEntry>, u64, u64)> {
    let invalid = |message| io::Error::new(io::ErrorKind::InvalidInput, message);
    if !(1..=MAX_EVENTS).contains(&max_events) || !(1..=MAX_EVENT_WAIT_MS).contains(&timeout_ms) {
        return Err(invalid("event limits are 1-100 events and 1ms-1h"));
    }
    let (entry, parsed) = supervisor.resolve(reference)?;
    let generation = parsed.generation;
    let mut state = entry.events.state.lock().unwrap();
    if state.generation != generation {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "pane process generation changed; inspect a fresh reference",
        ));
    }
    let after = if let Some(since) = since {
        let (target, sequence) = since
            .rsplit_once('/')
            .ok_or_else(|| invalid("invalid event cursor"))?;
        if target != reference {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "event cursor belongs to a different reference",
            ));
        }
        sequence
            .parse::<u64>()
            .ok()
            .filter(|seq| *seq < state.next)
            .ok_or_else(|| invalid("invalid or future event cursor"))?
    } else {
        state.expose_latest()
    };
    Ok((entry.clone(), generation, after))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unseen_output_is_merged_but_delivered_events_never_change() {
        let events = Events::default();
        for _ in 0..RETAINED * 4 {
            events.push(PaneEvent::OutputChanged { bytes: 2 });
        }
        let total = RETAINED * 8;
        assert!(matches!(
            events.state.lock().unwrap().read(1, 0),
            Read::Item(PaneEvent::OutputChanged { bytes }) if bytes == total
        ));
        events.push(PaneEvent::OutputChanged { bytes: 5 });
        let mut state = events.state.lock().unwrap();
        assert!(matches!(
            state.read(1, 0),
            Read::Item(PaneEvent::OutputChanged { bytes }) if bytes == total
        ));
        assert!(matches!(
            state.read(1, 1),
            Read::Item(PaneEvent::OutputChanged { bytes: 5 })
        ));
    }

    #[test]
    fn retained_ring_detects_gaps_and_generation_changes() {
        let events = Events::default();
        for _ in 0..RETAINED + 1 {
            events.push(PaneEvent::OutputChanged { bytes: 8 });
            events.cursor("pane"); // A held cursor prevents merging.
        }
        let mut state = events.state.lock().unwrap();
        assert!(matches!(state.read(1, 0), Read::Gap(1)));
        assert!(matches!(
            state.read(1, 1),
            Read::Item(PaneEvent::OutputChanged { bytes: 8 })
        ));
        drop(state);
        events.finish(Some(7));
        assert!(matches!(
            events.state.lock().unwrap().read(1, RETAINED as u64 + 1),
            Read::Item(PaneEvent::ProcessExited { exit_code: 7 })
        ));
        events.restart(2);
        assert!(matches!(
            events.state.lock().unwrap().read(1, 1),
            Read::End(EventEnd::ReferenceChanged)
        ));
    }
}
