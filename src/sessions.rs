use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    env,
    fs::{self, DirBuilder, OpenOptions},
    io::{self, BufReader, Write},
    os::unix::{
        fs::{DirBuilderExt, OpenOptionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub fn now_ms() -> u64 {
    millis(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default(),
    )
}

fn millis(duration: Duration) -> u64 {
    duration.as_millis().min(u64::MAX as u128) as u64
}

pub fn state_dir() -> Result<PathBuf> {
    let base = env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/state")))
        .context("set XDG_STATE_HOME or HOME to save playtime")?;
    Ok(base.join("niriplay/sessions"))
}

#[derive(Deserialize, Serialize)]
pub struct Start {
    pub window_id: u64,
    pub game_id: String,
    pub title: String,
    pub started_unix_ms: u64,
    pub already_open_ms: u64,
    pub initially_focused: bool,
    pub record: bool,
}

impl Start {
    pub fn spawn(&self, socket: &Path) -> Result<Receiver<Result<()>>> {
        let mut child = Command::new(env::current_exe()?)
            .arg("--track-session")
            .arg(serde_json::to_string(self)?)
            .env("NIRI_SOCKET", socket)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .process_group(0)
            .spawn()
            .context("starting the background session tracker")?;
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let result = child
                .wait()
                .context("waiting for the game-window watcher")
                .and_then(|status| {
                    ensure!(status.success(), "game-window watcher exited with {status}");
                    Ok(())
                });
            let _ = tx.send(result);
        });
        Ok(rx)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Session {
    pub game_id: String,
    pub title: String,
    pub started_unix_ms: u64,
    pub ended_unix_ms: u64,
    pub open_ms: u64,
    pub focused_ms: u64,
    pub interrupted: bool,
}

pub struct Timer {
    since: Instant,
    focus_since: Option<Instant>,
    focused: Duration,
}

impl Timer {
    pub fn new(now: Instant, focused: bool) -> Self {
        Self {
            since: now,
            focus_since: focused.then_some(now),
            focused: Duration::ZERO,
        }
    }

    pub fn focus(&mut self, now: Instant, active: bool) {
        match (self.focus_since, active) {
            (None, true) => self.focus_since = Some(now),
            (Some(since), false) => {
                self.focused += now.saturating_duration_since(since);
                self.focus_since = None;
            }
            _ => (),
        }
    }

    pub fn finish(mut self, start: Start, now: Instant, interrupted: bool) -> Session {
        self.focus(now, false);
        let open_ms = start
            .already_open_ms
            .saturating_add(millis(now.saturating_duration_since(self.since)));
        Session {
            game_id: start.game_id,
            title: start.title,
            started_unix_ms: start.started_unix_ms,
            ended_unix_ms: now_ms(),
            open_ms,
            focused_ms: millis(self.focused).min(open_ms),
            interrupted,
        }
    }
}

pub fn save(dir: &Path, window: u64, session: &Session) -> Result<()> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .with_context(|| format!("creating {}", dir.display()))?;
    let name = format!(
        "{}-{}-{window}",
        session.started_unix_ms,
        std::process::id()
    );
    // A file per session avoids a shared writable database or locking between launches.
    // Readers never observe a partially written record.
    let temp = dir.join(format!(".{name}.tmp"));
    let dest = dir.join(format!("{name}.json"));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)?;
    let result: Result<()> = (|| {
        serde_json::to_writer(&mut file, session)?;
        writeln!(&mut file)?;
        file.sync_all()?;
        fs::rename(&temp, &dest)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result.with_context(|| format!("saving session to {}", dest.display()))
}

pub fn load(dir: &Path) -> Result<Vec<Session>> {
    let files = match fs::read_dir(dir) {
        Ok(files) => files,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", dir.display())),
    };
    let mut history = Vec::new();
    for entry in files {
        let entry = entry?;
        let path = entry.path();
        if path.extension().is_none_or(|ext| ext != "json") || !entry.file_type()?.is_file() {
            continue;
        }
        match read_session(&path) {
            Ok(session) => history.push(session),
            Err(e) => eprintln!("niriplay: ignoring session {}: {e:#}", path.display()),
        }
    }
    history.sort_unstable_by_key(|session| std::cmp::Reverse(session.started_unix_ms));
    Ok(history)
}

fn read_session(path: &Path) -> Result<Session> {
    let session: Session = serde_json::from_reader(BufReader::new(fs::File::open(path)?))?;
    ensure!(
        session.focused_ms <= session.open_ms,
        "focused time exceeds open time"
    );
    Ok(session)
}

#[derive(Default, Debug, PartialEq, Eq)]
pub struct Totals {
    pub count: usize,
    pub open_ms: u64,
    pub focused_ms: u64,
    pub last_open_ms: u64,
    pub last_focused_ms: u64,
    pub last_ended_unix_ms: u64,
}

pub type Summary = HashMap<String, Totals>;

fn summarize(history: Vec<Session>) -> Summary {
    let mut summary: Summary = Summary::new();
    for session in history {
        let totals = summary.entry(session.game_id).or_default();
        if totals.count == 0 {
            totals.last_open_ms = session.open_ms;
            totals.last_focused_ms = session.focused_ms;
            totals.last_ended_unix_ms = session.ended_unix_ms;
        }
        totals.count += 1;
        totals.open_ms = totals.open_ms.saturating_add(session.open_ms);
        totals.focused_ms = totals.focused_ms.saturating_add(session.focused_ms);
    }
    summary
}

pub fn load_summary() -> Receiver<Result<Summary>> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _ = tx.send(state_dir().and_then(|dir| load(&dir)).map(summarize));
    });
    rx
}

pub fn duration(ms: u64) -> String {
    match ms / 1000 {
        0 if ms > 0 => "<1s".into(),
        seconds @ 0..=59 => format!("{seconds}s"),
        seconds @ 60..=3599 => format!("{}m {:02}s", seconds / 60, seconds % 60),
        seconds => format!("{}h {:02}m", seconds / 3600, seconds / 60 % 60),
    }
}

/// "5 mins ago" style text for a Unix-millisecond timestamp.
pub fn ago(then_ms: u64, now_ms: u64) -> String {
    let secs = now_ms.saturating_sub(then_ms) / 1000;
    let (n, unit) = match secs {
        0..=59 => return "Just now".into(),
        60..=3599 => (secs / 60, "min"),
        3600..=86_399 => (secs / 3600, "hr"),
        86_400..=604_799 => (secs / 86_400, "day"),
        604_800..=2_591_999 => (secs / 604_800, "week"),
        2_592_000..=31_535_999 => (secs / 2_592_000, "month"),
        _ => (secs / 31_536_000, "year"),
    };
    format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn start() -> Start {
        Start {
            window_id: 1,
            game_id: "arcade".into(),
            title: "Arcade".into(),
            started_unix_ms: 100,
            already_open_ms: 100,
            initially_focused: false,
            record: true,
        }
    }

    #[test]
    fn focus_intervals_are_monotonic_and_duplicate_events_are_idempotent() {
        let now = Instant::now();
        let at = |secs| now + Duration::from_secs(secs);
        let mut timer = Timer::new(now, false);
        timer.focus(at(1), true);
        timer.focus(at(2), true);
        timer.focus(at(4), false);
        timer.focus(at(5), false);
        timer.focus(at(7), true);
        let result = timer.finish(start(), at(9), false);
        assert_eq!(result.focused_ms, 5000);
        assert_eq!(result.open_ms, 9100);
    }

    #[test]
    fn round_trip_and_summarize_newest_session_first() {
        let now = Instant::now();
        let mut session = Timer::new(now, false).finish(start(), now, true);
        let dir = env::temp_dir().join(format!(
            "niriplay-session-test-{}-{}",
            std::process::id(),
            now_ms()
        ));
        fs::create_dir(&dir).unwrap();
        save(&dir, 1, &session).unwrap();
        session.started_unix_ms += 1;
        session.open_ms = 5000;
        session.focused_ms = 4000;
        save(&dir, 1, &session).unwrap();
        let history = load(&dir).unwrap();
        fs::remove_dir_all(&dir).unwrap();
        assert!(history[1].interrupted);
        assert_eq!(
            summarize(history)["arcade"],
            Totals {
                count: 2,
                open_ms: 5100,
                focused_ms: 4000,
                last_open_ms: 5000,
                last_focused_ms: 4000,
                last_ended_unix_ms: session.ended_unix_ms,
            }
        );
    }

    #[test]
    fn ago_picks_a_readable_unit() {
        assert_eq!(ago(10_000, 10_500), "Just now");
        assert_eq!(ago(0, 60_000), "1 min ago");
        assert_eq!(ago(0, 3 * 3_600_000), "3 hrs ago");
        assert_eq!(ago(0, 3 * 86_400_000), "3 days ago");
        assert_eq!(ago(5, 0), "Just now");
    }
}
