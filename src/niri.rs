use crate::{
    config::{Game, WindowMatch},
    sessions, xwayland,
};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    env, fs,
    io::{self, BufRead, BufReader, Write},
    os::unix::{net::UnixStream, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver},
    },
    thread,
    time::{Duration, Instant},
};

pub fn socket_path() -> Result<PathBuf> {
    env::var_os("NIRI_SOCKET")
        .map(PathBuf::from)
        .context("NIRI_SOCKET is not set. Run Niriplay inside a niri session.")
}

fn connect(path: &Path) -> Result<UnixStream> {
    let sock = UnixStream::connect(path)
        .with_context(|| format!("connecting to niri at {}", path.display()))?;
    sock.set_write_timeout(Some(Duration::from_millis(500)))?;
    Ok(sock)
}

fn request(path: &Path, request: Value) -> Result<Value> {
    let mut sock = connect(path)?;
    sock.set_read_timeout(Some(Duration::from_millis(500)))?;
    writeln!(sock, "{request}")?;
    let mut s = String::new();
    BufReader::new(sock).read_line(&mut s)?;
    reply(serde_json::from_str(&s)?)
}

fn reply(mut value: Value) -> Result<Value> {
    if let Some(o) = value.get_mut("Ok") {
        return Ok(o.take());
    }
    bail!("niri returned {value}");
}

pub fn focused_output(path: &Path) -> Result<Option<String>> {
    let response = request(path, json!("FocusedOutput"))?;
    Ok(response["FocusedOutput"]["name"]
        .as_str()
        .map(str::to_owned))
}

pub fn game_has_focus(path: &Path, id: u64) -> bool {
    request(path, json!("FocusedWindow"))
        .ok()
        .and_then(|reply| reply["FocusedWindow"]["id"].as_u64())
        == Some(id)
}

pub fn close_game(path: PathBuf, id: u64) -> Receiver<Result<()>> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let result = request(&path, json!({"Action": {"CloseWindow": {"id": id}}})).map(|_| ());
        let _ = tx.send(result);
    });
    rx
}

pub fn focus(path: PathBuf, id: u64) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        if let Err(e) = request(&path, json!({"Action": {"FocusWindow": {"id": id}}})) {
            eprintln!("niriplay: couldn't focus window #{id}: {e:#}");
        }
    })
}

#[derive(Debug, Deserialize)]
struct Window {
    id: u64,
    pid: Option<u32>,
    app_id: Option<String>,
    title: Option<String>,
    #[serde(default)]
    is_focused: bool,
    // Missing on niri builds that don't support the launcher IPC.
    is_exclusive: Option<bool>,
}

#[derive(Deserialize)]
enum Event {
    WindowsChanged { windows: Vec<Window> },
    WindowOpenedOrChanged { window: Window },
    WindowClosed { id: u64 },
    WindowFocusChanged { id: Option<u64> },
    Other,
}

impl Event {
    fn decode(value: Value) -> Result<Self> {
        if [
            "WindowsChanged",
            "WindowOpenedOrChanged",
            "WindowClosed",
            "WindowFocusChanged",
        ]
        .into_iter()
        .any(|key| value.get(key).is_some())
        {
            Ok(serde_json::from_value(value)?)
        } else {
            Ok(Self::Other)
        }
    }
}

#[derive(Default)]
struct Windows {
    current: BTreeMap<u64, Window>,
    before: HashSet<u64>,
}

impl Windows {
    fn apply(&mut self, event: Event) {
        match event {
            Event::WindowsChanged { windows } => {
                self.current = windows.into_iter().map(|w| (w.id, w)).collect()
            }
            Event::WindowOpenedOrChanged { window } => {
                if window.is_focused {
                    self.set_focus(Some(window.id));
                }
                self.current.insert(window.id, window);
            }
            Event::WindowFocusChanged { id } => self.set_focus(id),
            Event::WindowClosed { id } => {
                self.current.remove(&id);
            }
            Event::Other => (),
        }
    }

    fn set_focus(&mut self, id: Option<u64>) {
        for window in self.current.values_mut() {
            window.is_focused = Some(window.id) == id;
        }
    }

    fn find(&self, rule: &WindowMatch, root: u32, x11: &mut xwayland::Lookup) -> Option<u64> {
        self.current
            .values()
            .filter(|w| !self.before.contains(&w.id))
            .find(|w| {
                if rule.app_id.is_none() && rule.title_contains.is_none() {
                    return w.pid.is_some_and(|pid| {
                        belongs_to_launch(pid, root)
                            || (is_xwayland(pid)
                                && x11
                                    .pid_for(w.app_id.as_deref(), w.title.as_deref())
                                    .is_some_and(|client_pid| belongs_to_launch(client_pid, root)))
                    });
                }
                rule.app_id.as_ref().is_none_or(|id| {
                    w.app_id
                        .as_ref()
                        .is_some_and(|v| v.eq_ignore_ascii_case(id))
                }) && rule.title_contains.as_ref().is_none_or(|t| {
                    w.title
                        .as_ref()
                        .is_some_and(|v| v.to_lowercase().contains(&t.to_lowercase()))
                })
            })
            .map(|w| w.id)
    }
}

fn process_links(stat: &str) -> Option<(u32, u32)> {
    // The parenthesized comm field can contain spaces and closing parentheses.
    let mut fields = stat.rsplit_once(')')?.1.split_whitespace().skip(1);
    Some((fields.next()?.parse().ok()?, fields.next()?.parse().ok()?))
}

fn is_xwayland(pid: u32) -> bool {
    fs::read_link(format!("/proc/{pid}/exe"))
        .ok()
        .is_some_and(|exe| {
            exe.file_name()
                .is_some_and(|name| name == "xwayland-satellite" || name == "Xwayland")
        })
}

fn belongs_to_launch(mut pid: u32, root: u32) -> bool {
    for _ in 0..64 {
        if pid == root {
            return true;
        }
        if pid <= 1 {
            break;
        }
        let Some((parent, group)) = fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|s| process_links(&s))
        else {
            break;
        };
        // The launch starts a new process group. A script can exit before
        // its game maps a window, reparenting it without changing its group.
        if group == root {
            return true;
        }
        if parent == pid {
            break;
        } // can otherwise loop on a concurrently re-used PID
        pid = parent;
    }
    false
}

struct Stream {
    reader: BufReader<UnixStream>,
    pending: Vec<u8>,
}
impl Stream {
    fn open(path: &Path) -> Result<Self> {
        let mut socket = connect(path)?;
        socket.set_read_timeout(Some(Duration::from_millis(50)))?;
        writeln!(socket, "\"EventStream\"")?;
        Ok(Self {
            reader: BufReader::new(socket),
            pending: Vec::new(),
        })
    }

    fn message(&mut self) -> Result<Option<Value>> {
        match self.reader.read_until(b'\n', &mut self.pending) {
            Ok(0) => bail!("niri disconnected its event stream"),
            Ok(_) => {
                let event = serde_json::from_slice(&self.pending).context("reading niri event")?;
                self.pending.clear();
                Ok(Some(event))
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::TimedOut
                        | io::ErrorKind::WouldBlock
                        | io::ErrorKind::Interrupted
                ) =>
            {
                Ok(None)
            }
            Err(e) => Err(e).context("reading niri event"),
        }
    }
}

pub struct Running {
    pub id: u64,
    pub app_id: Option<String>,
    pub title: Option<String>,
    pub finished: Receiver<Result<()>>,
}

pub struct Attempt {
    cancelled: Arc<AtomicBool>,
    pub result: Receiver<Result<Running>>,
}

impl Drop for Attempt {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

pub fn launch(path: PathBuf, game: Game, timeout: Duration, record: bool) -> Attempt {
    let cancelled = Arc::new(AtomicBool::new(false));
    let flag = cancelled.clone();
    let (tx, result) = mpsc::channel();
    thread::spawn(move || match run(&path, &game, timeout, &flag, record) {
        Ok((start, stream, windows)) => {
            let id = start.window_id;
            let make_running = |finished| Running {
                id,
                app_id: windows.current.get(&id).and_then(|w| w.app_id.clone()),
                title: windows.current.get(&id).and_then(|w| w.title.clone()),
                finished,
            };
            match start.spawn(&path) {
                Ok(finished) => {
                    let _ = tx.send(Ok(make_running(finished)));
                }
                Err(e) => {
                    eprintln!("niriplay: {e:#}; using the existing event stream");
                    let (end_tx, finished) = mpsc::channel();
                    let _ = tx.send(Ok(make_running(finished)));
                    let _ = end_tx.send(track(start, || Ok((stream, windows))));
                }
            }
        }
        Err(e) => {
            let _ = tx.send(Err(e));
        }
    });
    Attempt { cancelled, result }
}

fn subscribe(path: &Path, check_cancel: impl Fn() -> Result<()>) -> Result<(Stream, Windows)> {
    let mut stream = Stream::open(path)?;
    let mut windows = Windows::default();
    let deadline = Instant::now() + Duration::from_secs(2);
    // Subscribe before spawning. The initial snapshot is the set of windows we never claim.
    let mut acked = false;
    loop {
        check_cancel()?;
        ensure!(
            Instant::now() < deadline,
            "niri did not send an initial window list"
        );
        let Some(value) = stream.message()? else {
            continue;
        };
        if !acked {
            reply(value)?;
            acked = true;
            continue;
        }
        let event = Event::decode(value)?;
        let initial = matches!(event, Event::WindowsChanged { .. });
        windows.apply(event);
        if initial {
            break;
        }
    }
    Ok((stream, windows))
}

fn run(
    path: &Path,
    game: &Game,
    timeout: Duration,
    cancelled: &AtomicBool,
    record: bool,
) -> Result<(sessions::Start, Stream, Windows)> {
    let check_cancel = || -> Result<()> {
        ensure!(
            !cancelled.load(Ordering::Relaxed),
            "launch tracking cancelled"
        );
        Ok(())
    };
    // Subscribe before spawning, and ignore existing window IDs for this launch.
    let (mut stream, mut windows) = subscribe(path, check_cancel)?;
    windows.before = windows.current.keys().copied().collect();
    check_cancel()?;
    let mut command = Command::new(&game.command[0]);
    command
        .args(&game.command[1..])
        .env("NIRI_EXCLUSIVE", "1")
        .stdin(Stdio::null())
        .process_group(0);
    if let Some(cwd) = &game.cwd {
        command.current_dir(cwd);
    }
    let mut child = command.spawn().with_context(|| {
        format!(
            "could not start {} for {}",
            game.command[0].to_string_lossy(),
            game.title
        )
    })?;
    let pid = child.id();
    let (done_tx, done) = mpsc::channel();
    // Reap the launcher command without tying its lifetime to the splash.
    thread::spawn(move || {
        let _ = done_tx.send(child.wait());
    });
    let deadline = Instant::now() + timeout;
    let mut candidate: Option<(u64, Instant, u64)> = None;
    let mut failure = None;
    let mut x11 = xwayland::Lookup::default();
    loop {
        check_cancel()?;
        if let Some(value) = stream.message()? {
            windows.apply(Event::decode(value)?);
        }
        let now = Instant::now();
        match (windows.find(&game.window, pid, &mut x11), candidate) {
            (Some(id), Some((previous, since, started_unix_ms))) if id == previous => {
                if now - since >= Duration::from_millis(100) {
                    check_cancel()?;
                    // XWayland does not forward the game's environment. Apply fullscreen and
                    // exclusive input to the matched window without toggling either state.
                    if windows
                        .current
                        .get(&id)
                        .and_then(|w| w.is_exclusive)
                        .is_some()
                        && let Err(e) = request(
                            path,
                            json!({"SetWindowExclusive": {
                                "id": id, "exclusive": true, "fullscreen": true
                            }}),
                        )
                    {
                        eprintln!(
                            "niriplay: couldn't set fullscreen and exclusive input for window #{id}: {e:#}"
                        );
                    }
                    let start = sessions::Start {
                        window_id: id,
                        game_id: game.session_key().into(),
                        title: game.title.clone(),
                        started_unix_ms,
                        already_open_ms: (now - since).as_millis() as u64,
                        initially_focused: windows.current.get(&id).is_some_and(|w| w.is_focused),
                        record,
                    };
                    return Ok((start, stream, windows));
                }
            }
            (Some(id), _) => candidate = Some((id, now, sessions::now_ms())),
            (None, _) => candidate = None,
        }
        if let Ok(status) = done.try_recv() {
            let status = status.context("checking game command status")?;
            if !status.success() {
                failure = Some((status, now));
            }
        }
        if let Some((status, exited)) = failure
            && candidate.is_none()
            && now - exited >= Duration::from_millis(250)
        {
            bail!("The game command exited with {status}.");
        }
        if now >= deadline {
            bail!(
                "No matching window after {}s. Check [games.window] in your config with `niri msg windows`.",
                timeout.as_secs()
            );
        }
    }
}

pub fn monitor(path: &Path, start: sessions::Start) -> Result<()> {
    track(start, || subscribe(path, || Ok(())))
}

fn track(
    start: sessions::Start,
    subscribe: impl FnOnce() -> Result<(Stream, Windows)>,
) -> Result<()> {
    let id = start.window_id;
    let mut timer = sessions::Timer::new(Instant::now(), start.initially_focused);
    let wait_for_close = || -> Result<()> {
        let (mut stream, mut windows) = subscribe()?;
        stream.reader.get_ref().set_read_timeout(None)?;
        loop {
            let Some(window) = windows.current.get(&id) else {
                return Ok(());
            };
            timer.focus(Instant::now(), window.is_focused);
            if let Some(value) = stream.message()? {
                windows.apply(Event::decode(value)?);
            }
        }
    };
    let outcome = wait_for_close();
    if start.record {
        let record = timer.finish(start, Instant::now(), outcome.is_err());
        if let Err(e) = sessions::state_dir().and_then(|dir| sessions::save(&dir, id, &record)) {
            eprintln!("niriplay: could not save session: {e:#}");
        }
    }
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;
    fn event(v: Value) -> Event {
        Event::decode(v).unwrap()
    }

    #[test]
    fn baseline_and_all_configured_fields_must_match() {
        let mut w = Windows::default();
        w.apply(event(
            json!({"WindowsChanged": {"windows":[{"id":1, "app_id":"Game", "title":"Play"}]}}),
        ));
        w.before = w.current.keys().copied().collect();
        let rule = WindowMatch {
            app_id: Some("game".into()),
            title_contains: Some("play".into()),
        };
        for (id, app, title) in [
            (2, "game-helper", "Play"),
            (3, "game", "Updating"),
            (4, "GAME", "Let's Play"),
        ] {
            w.apply(event(
                json!({"WindowOpenedOrChanged":{"window":{"id":id,"app_id":app,"title":title}}}),
            ));
        }
        let mut x11 = xwayland::Lookup::default();
        assert_eq!(w.find(&rule, 1, &mut x11), Some(4));
        w.apply(event(json!({"WindowClosed":{"id":4}})));
        w.apply(event(json!({"WindowFocusChanged":{"id":1}})));
        assert_eq!(w.find(&rule, 1, &mut x11), None);
    }

    #[test]
    fn pid_fallback_and_stat_parsing() {
        let mut w = Windows::default();
        w.apply(event(
            json!({"WindowOpenedOrChanged":{"window":{"id":9,"pid":std::process::id()}}}),
        ));
        let mut x11 = xwayland::Lookup::default();
        assert_eq!(
            w.find(&WindowMatch::default(), std::process::id(), &mut x11),
            Some(9)
        );
        assert_eq!(
            process_links("504 (a tough) comm) R 30 60 0"),
            Some((30, 60))
        );
    }
}
