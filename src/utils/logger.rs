//! Minimal logger that writes structured messages to stderr and an optional file.

use std::fs::OpenOptions;
use std::io::{BufWriter, Write};
use std::path::Path;
use std::sync::{Mutex, OnceLock};

type LogSink = BufWriter<std::fs::File>;

static LOG_FILE: OnceLock<Mutex<Option<LogSink>>> = OnceLock::new();

/// Start writing log lines to `path` as well as stderr.
pub fn init_file(path: impl AsRef<Path>) {
    let path = path.as_ref();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .ok()
        .map(BufWriter::new);
    let _ = LOG_FILE.set(Mutex::new(file));
}

fn write(level: &str, msg: &str) {
    eprintln!("[{level}] {msg}");
    if let Some(lock) = LOG_FILE.get() {
        if let Ok(mut guard) = lock.lock() {
            if let Some(file) = guard.as_mut() {
                // Buffered: a log line costs one memory copy, not a syscall.
                let _ = writeln!(file, "[{level}] {msg}");
            }
        }
    }
}

pub fn info(msg: &str) {
    write("info", msg);
}

pub fn warn(msg: &str) {
    write("warn", msg);
}

pub fn error(msg: &str) {
    write("error", msg);
}

/// Push buffered lines to disk. A crash hook calls this before the process
/// aborts; `try_lock` keeps a panic that happened while the log was locked
/// from deadlocking here.
pub fn flush() {
    if let Some(lock) = LOG_FILE.get() {
        if let Ok(mut guard) = lock.try_lock() {
            if let Some(file) = guard.as_mut() {
                let _ = file.flush();
            }
        }
    }
}
