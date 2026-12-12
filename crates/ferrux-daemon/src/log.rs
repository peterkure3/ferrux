use std::fmt;
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::Path;
use std::sync::Mutex;

const MAX_LOG_BYTES: u64 = 1024 * 1024;
const MAX_ENTRY_BYTES: usize = 8192;
static LOG_LOCK: Mutex<()> = Mutex::new(());

macro_rules! daemon_log {
    ($($arg:tt)*) => { crate::log::record(format_args!($($arg)*)) };
}

pub fn record(arguments: fmt::Arguments<'_>) {
    let mut message = arguments.to_string();
    if message.len() > MAX_ENTRY_BYTES {
        let mut boundary = MAX_ENTRY_BYTES;
        while !message.is_char_boundary(boundary) {
            boundary -= 1;
        }
        message.truncate(boundary);
    }
    // Manual invocations retain diagnostics; auto-start redirects stderr to null.
    let _ = writeln!(io::stderr().lock(), "{message}");
    if let Ok(_lock) = LOG_LOCK.lock() {
        let _ = append(&ferrux_ipc::daemon_log_path(), &message, MAX_LOG_BYTES);
    }
}

fn append(path: &Path, message: &str, limit: u64) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let length = match std::fs::metadata(path) {
        Ok(metadata) => metadata.len(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => 0,
        Err(error) => return Err(error),
    };
    let reset = length.saturating_add(message.len() as u64 + 1) > limit;
    // Open with the required disposition instead of resizing an append handle.
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .append(!reset)
        .truncate(reset)
        .open(path)?;
    writeln!(file, "{message}")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn diagnostic_log_discards_old_entries_at_its_bound() {
        let path =
            std::env::temp_dir().join(format!("ferrux-log-bound-{}.log", std::process::id()));
        std::fs::write(&path, b"old entry\n").unwrap();
        append(&path, "new entry", 15).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new entry\n");
        std::fs::remove_file(path).unwrap();
    }
}
