use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System};

use ferrux_core::ports::notification_sink::Notification;

use crate::supervisor::Supervisor;

const CHECK_INTERVAL: Duration = Duration::from_secs(5);

/// Periodically checks every pane's process tree against a memory ceiling,
/// killing (and, for `restart` panes, thereby triggering a relaunch of)
/// anything over the limit — the init-system-style resilience half of
/// the supervisor, complementing pane auto-restart.
pub async fn run(supervisor: Arc<Supervisor>, limit: u64) {
    loop {
        tokio::time::sleep(CHECK_INTERVAL).await;
        check_memory_pressure(&supervisor, limit).await;
    }
}

/// Memory of `root` and everything started under it: an agent launched from a
/// shell counts the same as one launched directly.
fn tree_memory(processes: &HashMap<u32, (Option<u32>, u64)>, root: u32) -> u64 {
    let mut seen = HashSet::new();
    let mut pending = vec![root];
    let mut total = 0u64;
    while let Some(pid) = pending.pop() {
        if !seen.insert(pid) {
            continue;
        }
        if let Some((_, memory)) = processes.get(&pid) {
            total = total.saturating_add(*memory);
        }
        pending.extend(
            processes
                .iter()
                .filter(|(_, (parent, _))| *parent == Some(pid))
                .map(|(child, _)| *child),
        );
    }
    total
}

async fn check_memory_pressure(supervisor: &Arc<Supervisor>, limit: u64) {
    let panes = supervisor.pane_snapshot();
    let pids: Vec<_> = panes.iter().filter_map(|(_, pid, _)| *pid).collect();
    if pids.is_empty() {
        return;
    }
    let memory = match tokio::task::spawn_blocking(move || {
        let mut system = System::new();
        system.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing().with_memory(),
        );
        let processes = system
            .processes()
            .iter()
            .map(|(pid, process)| {
                let parent = process.parent().map(|parent| parent.as_u32());
                (pid.as_u32(), (parent, process.memory()))
            })
            .collect();
        pids.into_iter()
            .map(|pid| (pid, tree_memory(&processes, pid)))
            .collect::<HashMap<_, _>>()
    })
    .await
    {
        Ok(memory) => memory,
        Err(error) => {
            daemon_log!("memory watchdog failed: {error}");
            return;
        }
    };

    for (id, pid, restart) in panes {
        let memory_bytes = pid.and_then(|pid| memory.get(&pid).copied()).unwrap_or(0);

        if memory_bytes > limit {
            if let Err(error) = supervisor.kill_for_restart(id) {
                daemon_log!("watchdog failed to kill pane {id}: {error}");
                continue;
            }
            let restart_note = if restart { " (restarting)" } else { "" };
            supervisor.notify(Notification {
                title: format!("pane {id}"),
                body: format!(
                    "killed: {}MB exceeds the {}MB memory limit{restart_note}",
                    memory_bytes / (1024 * 1024),
                    limit / (1024 * 1024),
                ),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descendants_count_towards_a_pane_even_with_recycled_parent_cycles() {
        let processes = HashMap::from([
            (1, (Some(3), 10)),
            (2, (Some(1), 20)),
            (3, (Some(2), 30)),
            (4, (None, 500)),
        ]);
        assert_eq!(tree_memory(&processes, 1), 60);
        assert_eq!(tree_memory(&processes, 4), 500);
        assert_eq!(tree_memory(&processes, 99), 0);
    }
}
