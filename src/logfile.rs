//! The app has no console, so messages go to a small log file in the data folder.

use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    path::Path,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Mutex, OnceLock,
    },
};

static FILE: OnceLock<Mutex<File>> = OnceLock::new();
/// Devices on the network can cause log lines, so one run writes only so many.
const MAX_LINES: usize = 20_000;
static LINES: AtomicUsize = AtomicUsize::new(0);

pub fn open(dir: &Path) {
    let path = dir.join("t2remote.log");
    // Start over once it grows past a megabyte.
    if fs::metadata(&path).is_ok_and(|m| m.len() > 1_000_000) {
        let _ = fs::rename(&path, dir.join("t2remote.old.log"));
    }
    if let Ok(file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = FILE.set(Mutex::new(file));
    }
}

pub fn line(message: &str) {
    println!("{message}");
    if LINES.fetch_add(1, Ordering::Relaxed) >= MAX_LINES {
        return;
    }
    if let Some(Ok(mut file)) = FILE.get().map(Mutex::lock) {
        let seconds = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let _ = writeln!(file, "{seconds} {message}");
    }
}
