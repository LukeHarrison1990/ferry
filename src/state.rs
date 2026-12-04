//! State shared between the server tasks and the window: the activity log and the list of
//! connected sessions.

use chrono::{DateTime, Local};
use std::collections::{BTreeMap, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

const MAX_LOG_LINES: usize = 5000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Info,
    Success,
    Transfer,
    Warn,
    Error,
}

impl Level {
    pub fn tag(self) -> &'static str {
        match self {
            Level::Info => "INFO",
            Level::Success => "OK",
            Level::Transfer => "XFER",
            Level::Warn => "WARN",
            Level::Error => "ERROR",
        }
    }
}

#[derive(Debug, Clone)]
pub struct LogEntry {
    pub time: DateTime<Local>,
    pub level: Level,
    pub text: String,
}

#[derive(Debug, Clone)]
pub struct Session {
    pub id: u64,
    pub protocol: &'static str,
    pub user: String,
    pub peer: String,
    pub since: DateTime<Local>,
    pub downloaded: u64,
    pub uploaded: u64,
    pub last_action: String,
}

#[derive(Default)]
pub struct Inner {
    pub log: VecDeque<LogEntry>,
    /// Counts every line ever logged, so the window can tell when new lines arrive.
    pub log_serial: u64,
    pub sessions: BTreeMap<u64, Session>,
    next_session: u64,
    pub total_downloaded: u64,
    pub total_uploaded: u64,
    pub total_logins: u64,
}

type Notifier = Box<dyn Fn() + Send + Sync>;

/// Cheap to clone; every clone refers to the same state.
#[derive(Clone, Default)]
pub struct Shared(Arc<SharedInner>);

#[derive(Default)]
struct SharedInner {
    inner: Mutex<Inner>,
    notifier: Mutex<Option<Notifier>>,
    log_file: Mutex<Option<File>>,
    echo_stdout: AtomicBool,
}

impl Shared {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Called whenever something changes, so the window can redraw.
    pub fn set_notifier(&self, f: impl Fn() + Send + Sync + 'static) {
        *self.0.notifier.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(f));
    }

    pub fn set_echo_stdout(&self, on: bool) {
        self.0.echo_stdout.store(on, Ordering::Relaxed);
    }

    /// Starts (or stops, with `None`) copying the log to a file.
    pub fn set_log_file(&self, path: Option<&Path>) -> std::io::Result<()> {
        let file = match path {
            Some(p) => {
                if let Some(parent) = p.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                Some(OpenOptions::new().create(true).append(true).open(p)?)
            }
            None => None,
        };
        *self.0.log_file.lock().unwrap_or_else(|e| e.into_inner()) = file;
        Ok(())
    }

    fn notify(&self) {
        if let Some(f) = self.0.notifier.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            f();
        }
    }

    pub fn log(&self, level: Level, text: impl Into<String>) {
        let entry = LogEntry { time: Local::now(), level, text: text.into() };
        let line = format!("{} {:<5} {}", entry.time.format("%Y-%m-%d %H:%M:%S"), level.tag(), entry.text);
        if self.0.echo_stdout.load(Ordering::Relaxed) {
            println!("{line}");
        }
        if let Some(f) = self.0.log_file.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            let _ = writeln!(f, "{line}");
        }
        {
            let mut g = self.lock();
            g.log.push_back(entry);
            g.log_serial += 1;
            while g.log.len() > MAX_LOG_LINES {
                g.log.pop_front();
            }
        }
        self.notify();
    }

    pub fn info(&self, t: impl Into<String>) {
        self.log(Level::Info, t)
    }
    pub fn success(&self, t: impl Into<String>) {
        self.log(Level::Success, t)
    }
    pub fn warn(&self, t: impl Into<String>) {
        self.log(Level::Warn, t)
    }
    pub fn error(&self, t: impl Into<String>) {
        self.log(Level::Error, t)
    }

    pub fn clear_log(&self) {
        self.lock().log.clear();
        self.notify();
    }

    pub fn add_session(&self, protocol: &'static str, user: impl Into<String>, peer: impl Into<String>) -> u64 {
        let id = {
            let mut g = self.lock();
            g.next_session += 1;
            g.total_logins += 1;
            let id = g.next_session;
            g.sessions.insert(
                id,
                Session {
                    id,
                    protocol,
                    user: user.into(),
                    peer: peer.into(),
                    since: Local::now(),
                    downloaded: 0,
                    uploaded: 0,
                    last_action: "Logged in".into(),
                },
            );
            id
        };
        self.notify();
        id
    }

    pub fn update_session(&self, id: u64, f: impl FnOnce(&mut Session)) {
        {
            let mut g = self.lock();
            if let Some(s) = g.sessions.get_mut(&id) {
                f(s);
            }
        }
        self.notify();
    }

    pub fn record_transfer(&self, id: Option<u64>, downloaded: u64, uploaded: u64, action: String) {
        {
            let mut g = self.lock();
            g.total_downloaded += downloaded;
            g.total_uploaded += uploaded;
            if let Some(s) = id.and_then(|id| g.sessions.get_mut(&id)) {
                s.downloaded += downloaded;
                s.uploaded += uploaded;
                s.last_action = action;
            }
        }
        self.notify();
    }

    pub fn remove_session(&self, id: u64) -> Option<Session> {
        let s = self.lock().sessions.remove(&id);
        self.notify();
        s
    }

    pub fn clear_sessions(&self) {
        self.lock().sessions.clear();
        self.notify();
    }
}

/// Formats a byte count for people: 1.4 MB, 820 KB and so on.
pub fn human_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 { format!("{n} B") } else { format!("{v:.1} {}", UNITS[u]) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes() {
        assert_eq!(human_bytes(512), "512 B");
        assert_eq!(human_bytes(1536), "1.5 KB");
        assert_eq!(human_bytes(5 * 1024 * 1024), "5.0 MB");
    }

    #[test]
    fn log_is_capped() {
        let s = Shared::new();
        for i in 0..(MAX_LOG_LINES + 10) {
            s.info(format!("line {i}"));
        }
        let g = s.lock();
        assert_eq!(g.log.len(), MAX_LOG_LINES);
        assert_eq!(g.log_serial, (MAX_LOG_LINES + 10) as u64);
    }
}
