//! Diagnostics accept a fixed vocabulary. Never pass user data, panic payloads or error strings.
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;
static LOG_DIR: OnceLock<PathBuf> = OnceLock::new();
static LOG_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, Copy)]
pub enum Event {
    Startup,
    Shutdown,
    WindowsReady,
    WindowInitFailed,
    ControllerRecovered,
    ControllerStopped,
    SecretLocked,
    SaveFailed,
    RecognitionFailed,
    UpdateCheckFailed,
    UpdateDownloadFailed,
    UpdateApplyFailed,
    HookFailed,
    Panic {
        file: &'static str,
        line: u32,
        column: u32,
    },
}

pub fn init() {
    let Some(base) = std::env::var_os("LOCALAPPDATA").filter(|s| !s.is_empty()) else {
        return;
    };
    let dir = PathBuf::from(base).join("OddlyVoice").join("logs");
    if fs::create_dir_all(&dir).is_err() || LOG_DIR.set(dir).is_err() {
        return;
    }
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let (file, line, column) = info
            .location()
            .map(|l| (l.file(), l.line(), l.column()))
            .unwrap_or(("", 0, 0));
        record(Event::Panic { file, line, column });
        previous(info);
    }));
    record(Event::Startup);
}

fn sanitize_source_file(file: &str) -> String {
    if file.is_empty() {
        return "unknown".into();
    }
    let norm = file.replace('\\', "/");
    for marker in ["crates/", "vendor/"] {
        if let Some(pos) = norm.find(marker) {
            return norm[pos..].to_string();
        }
    }
    norm.rsplit('/').next().unwrap_or("unknown").to_string()
}

pub fn record(event: Event) {
    let Some(dir) = LOG_DIR.get() else { return };
    // A panic can occur on a thread that already owns the writer lock.
    let Ok(_lock) = LOG_LOCK.try_lock() else {
        return;
    };
    let _ = append(dir, event);
}

fn append(dir: &Path, event: Event) -> io::Result<()> {
    let time = oddly_core::util::now_ms();
    let version = env!("CARGO_PKG_VERSION");
    let line = match event {
        Event::Panic { file, line, column } => {
            let loc = sanitize_source_file(file);
            format!("{time} v{version} panic {loc}:{line}:{column}\n")
        }
        _ => format!("{time} v{version} {event:?}\n"),
    };
    let path = dir.join("oddlyvoice.log");
    if fs::metadata(&path).is_ok_and(|m| m.len().saturating_add(line.len() as u64) > MAX_LOG_BYTES)
    {
        fs::rename(&path, dir.join("oddlyvoice.log.1"))?;
    }
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?
        .write_all(line.as_bytes())
}

pub fn open_logs() {
    if let Some(dir) = LOG_DIR.get() {
        oddly_platform::open_folder(dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rotates_during_execution_and_never_records_panic_payloads() {
        let dir = std::env::current_exe().unwrap().with_extension("log-test");
        fs::create_dir_all(&dir).unwrap();
        let current = dir.join("oddlyvoice.log");
        fs::File::create(&current)
            .unwrap()
            .set_len(MAX_LOG_BYTES)
            .unwrap();
        fs::write(dir.join("oddlyvoice.log.1"), "obsolete").unwrap();
        append(
            &dir,
            Event::Panic {
                file: r"C:\Users\alice\OddlyVoice\crates\app\src\ui\mod.rs",
                line: 42,
                column: 9,
            },
        )
        .unwrap();
        assert_eq!(
            fs::metadata(dir.join("oddlyvoice.log.1")).unwrap().len(),
            MAX_LOG_BYTES
        );
        let line = fs::read_to_string(&current).unwrap();
        assert!(line.ends_with(" panic crates/app/src/ui/mod.rs:42:9\n"));
        assert!(!line.contains("alice") && line.len() < 128);
        let _ = fs::remove_dir_all(&dir);
    }
}
