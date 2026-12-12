use crate::error::{AppError, Result};
use serde_json::{json, Value};
use std::io::{self, Write};

pub fn success(data: Value, text: &str, as_json: bool) -> Result<()> {
    if as_json {
        emit(&json!({"schema_version": 1, "ok": true, "data": data}))?;
    } else if !text.is_empty() {
        let mut out = io::stdout().lock();
        writeln!(out, "{text}")?;
    }
    Ok(())
}

pub fn failure(error: &AppError, as_json: bool) {
    if as_json {
        let _ = emit(&json!({"schema_version": 1, "ok": false, "error": error}));
    } else {
        let _ = writeln!(
            io::stderr().lock(),
            "error: {}\n{}",
            error.message,
            error.suggestion
        );
    }
}

fn emit(value: &Value) -> io::Result<()> {
    let mut out = io::stdout().lock();
    serde_json::to_writer(&mut out, value)?;
    writeln!(out)
}
