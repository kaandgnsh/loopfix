//! Local, private, bounded persistence: one directory per session with an
//! atomically rewritten `state.json` and an append-only, size-rotated
//! `events.jsonl` of normalized (fingerprinted, redacted) events.
//! Concurrent hook processes are serialized with an advisory file lock.

use crate::event::Event;
use crate::state::{SessionState, STATE_VERSION};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

const EVENTS_ROTATE_BYTES: u64 = 4 * 1024 * 1024;
const LOCK_WAIT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone)]
pub struct Store {
    pub root: PathBuf,
}

#[derive(Debug, serde::Serialize)]
pub struct SessionSummary {
    pub session_id: String,
    pub provider: String,
    pub last_ms: i64,
    pub tool_calls: u64,
    pub findings: usize,
    pub interventions_emitted: usize,
    pub ended: bool,
}

/// Map an arbitrary session id to a safe directory name.
pub fn safe_name(id: &str) -> String {
    let ok = !id.is_empty()
        && id.len() <= 128
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if ok {
        id.to_string()
    } else {
        format!("h-{}", crate::text::hash(&["sid", id]))
    }
}

#[cfg(unix)]
fn restrict(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode));
}
#[cfg(not(unix))]
fn restrict(_: &Path, _: u32) {}

impl Store {
    /// `$LOOPFIX_HOME`, else `$XDG_DATA_HOME/loopfix`, else `~/.local/share/loopfix`.
    pub fn resolve() -> io::Result<Store> {
        let root = if let Some(h) = std::env::var_os("LOOPFIX_HOME") {
            PathBuf::from(h)
        } else if let Some(x) = std::env::var_os("XDG_DATA_HOME") {
            PathBuf::from(x).join("loopfix")
        } else if let Some(h) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))
        {
            PathBuf::from(h)
                .join(".local")
                .join("share")
                .join("loopfix")
        } else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "cannot determine a data directory; set LOOPFIX_HOME",
            ));
        };
        Ok(Store { root })
    }

    pub fn at(root: impl Into<PathBuf>) -> Store {
        Store { root: root.into() }
    }

    fn ensure_dir(&self, p: &Path) -> io::Result<()> {
        fs::create_dir_all(p)?;
        restrict(p, 0o700);
        Ok(())
    }

    pub fn sessions_dir(&self) -> PathBuf {
        self.root.join("sessions")
    }

    pub fn session_dir(&self, id: &str) -> PathBuf {
        self.sessions_dir().join(safe_name(id))
    }

    /// Lock the session, load (or recover) state, run `f`, persist atomically.
    pub fn with_session<R>(
        &self,
        id: &str,
        f: impl FnOnce(&mut SessionState) -> R,
    ) -> io::Result<R> {
        self.ensure_dir(&self.root)?;
        self.ensure_dir(&self.sessions_dir())?;
        let dir = self.session_dir(id);
        self.ensure_dir(&dir)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join(".lock"))?;
        let start = Instant::now();
        loop {
            match lock.try_lock() {
                Ok(()) => break,
                Err(fs::TryLockError::WouldBlock) => {
                    if start.elapsed() > LOCK_WAIT {
                        return Err(io::Error::new(io::ErrorKind::TimedOut, "session lock busy"));
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(fs::TryLockError::Error(e)) => return Err(e),
            }
        }
        let mut st = self.load_unlocked(&dir, id);
        let r = f(&mut st);
        self.save_unlocked(&dir, &st)?;
        drop(lock);
        Ok(r)
    }

    fn load_unlocked(&self, dir: &Path, id: &str) -> SessionState {
        let path = dir.join("state.json");
        match fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<SessionState>(&bytes) {
                Ok(mut st) if st.version == STATE_VERSION => {
                    st.rehydrate();
                    st
                }
                _ => {
                    // Corrupt or incompatible state: keep it for inspection, start fresh.
                    let ts = SystemTime::now()
                        .duration_since(SystemTime::UNIX_EPOCH)
                        .map(|d| d.as_secs())
                        .unwrap_or(0);
                    let _ = fs::rename(&path, dir.join(format!("state.corrupt-{ts}.json")));
                    SessionState::new(id)
                }
            },
            Err(_) => SessionState::new(id),
        }
    }

    fn save_unlocked(&self, dir: &Path, st: &SessionState) -> io::Result<()> {
        let tmp = dir.join(format!("state.json.tmp-{}", std::process::id()));
        {
            // Serialize in memory and write once: a raw File writer issues one syscall per JSON
            // token (~47k writes for a full window, most of the hook's latency).
            let bytes = serde_json::to_vec(st).map_err(io::Error::other)?;
            let mut f = File::create(&tmp)?;
            restrict(&tmp, 0o600);
            f.write_all(&bytes)?;
        }
        fs::rename(&tmp, dir.join("state.json"))
    }

    pub fn append_event(&self, id: &str, ev: &Event) -> io::Result<()> {
        let dir = self.session_dir(id);
        self.ensure_dir(&dir)?;
        let path = dir.join("events.jsonl");
        if fs::metadata(&path)
            .map(|m| m.len() > EVENTS_ROTATE_BYTES)
            .unwrap_or(false)
        {
            let _ = fs::rename(&path, dir.join("events.1.jsonl"));
        }
        let mut f = OpenOptions::new().create(true).append(true).open(&path)?;
        restrict(&path, 0o600);
        let mut line = serde_json::to_string(ev).map_err(io::Error::other)?;
        line.push('\n');
        f.write_all(line.as_bytes())
    }

    pub fn log_error(&self, msg: &str) {
        let _ = self.ensure_dir(&self.root);
        let path = self.root.join("errors.log");
        if fs::metadata(&path)
            .map(|m| m.len() > 1024 * 1024)
            .unwrap_or(false)
        {
            let _ = fs::rename(&path, self.root.join("errors.1.log"));
        }
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&path) {
            restrict(&path, 0o600);
            let ts = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let _ = writeln!(f, "{ts} {}", crate::text::preview(msg, 500));
        }
    }

    pub fn load(&self, id: &str) -> Option<SessionState> {
        let bytes = fs::read(self.session_dir(id).join("state.json")).ok()?;
        let mut st: SessionState = serde_json::from_slice(&bytes).ok()?;
        st.rehydrate();
        Some(st)
    }

    pub fn list(&self) -> Vec<SessionSummary> {
        let mut out = Vec::new();
        let Ok(rd) = fs::read_dir(self.sessions_dir()) else {
            return out;
        };
        for entry in rd.flatten() {
            let Ok(bytes) = fs::read(entry.path().join("state.json")) else {
                continue;
            };
            let Ok(st) = serde_json::from_slice::<SessionState>(&bytes) else {
                continue;
            };
            out.push(SessionSummary {
                session_id: st.session_id.clone(),
                provider: st.provider.clone(),
                last_ms: st.last_ms,
                tool_calls: st.stats.tool_calls,
                findings: st.findings.len(),
                interventions_emitted: st
                    .interventions
                    .iter()
                    .filter(|i| i.status != crate::state::InterventionStatus::Recorded)
                    .count(),
                ended: st.ended,
            });
        }
        out.sort_by_key(|s| std::cmp::Reverse(s.last_ms));
        out
    }

    pub fn latest(&self) -> Option<SessionState> {
        let first = self.list().into_iter().next()?;
        self.load(&first.session_id)
    }

    /// Delete session directories whose state is older than `days`. Returns count removed.
    pub fn purge_older_than(&self, days: u32) -> usize {
        let cutoff = SystemTime::now() - Duration::from_secs(days as u64 * 86_400);
        let mut n = 0;
        let Ok(rd) = fs::read_dir(self.sessions_dir()) else {
            return 0;
        };
        for entry in rd.flatten() {
            let modified = fs::metadata(entry.path().join("state.json"))
                .and_then(|m| m.modified())
                .ok();
            if modified.is_some_and(|m| m < cutoff) && fs::remove_dir_all(entry.path()).is_ok() {
                n += 1;
            }
        }
        n
    }

    pub fn remove_session(&self, id: &str) -> io::Result<()> {
        fs::remove_dir_all(self.session_dir(id))
    }
}
