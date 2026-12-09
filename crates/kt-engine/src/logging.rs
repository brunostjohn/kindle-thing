//! Synchronized engine log file writer with size-based single-generation rotation.

use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::Path,
    sync::Mutex,
};

pub(crate) const MAX_LOG_BYTES: u64 = 512 * 1024;

pub(crate) fn append_log(log_lock: &Mutex<()>, log_path: &Path, line: &str) {
    let _guard = log_lock.lock();
    if fs::metadata(log_path)
        .map(|m| m.len() >= MAX_LOG_BYTES)
        .unwrap_or(false)
    {
        let backup = log_path.with_extension("log.old");
        let _ = kt_core::fs_util::replace_file(log_path, &backup);
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(log_path) {
        let _ = writeln!(file, "{line}");
    }
}
