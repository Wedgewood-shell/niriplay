mod art;
mod assets;
mod config;
mod game_menu;
mod layer;
mod meta;
mod niri;
mod sessions;
mod shape;
mod toplevel;
mod ui;
mod xwayland;

use anyhow::{Context, Result, anyhow, bail, ensure};
use config::Config;
use sdl3::{
    event::{Event, WindowEvent},
    gamepad::{Axis, Button, Gamepad},
    keyboard::Keycode,
    mouse::MouseButton,
    pixels::Color,
    render::{Canvas, FPoint, FRect, WindowCanvas},
    sys::joystick::SDL_JoystickID as JoystickId,
    video::Window,
};
use std::{
    collections::HashMap,
    env,
    path::{Path, PathBuf},
    sync::mpsc::TryRecvError,
    time::{Duration, Instant},
};
use ui::{Frame, Hit, Screen, Ui};

const HELP: &str = "Niriplay — the big-screen game launcher for niri\n\n\
    Usage: niriplay [--config PATH] [--check]\n\
    \x20      niriplay --demo | --sessions\n\n\
    --config PATH    Read this TOML file instead of ~/.config/niriplay/config.toml\n\
    --check          Validate the config and scan the library without opening a window\n\
    --demo           Browse a sample library and test the niri handoff\n\
    --sessions       Print local session history as JSON (newest first)\n\
    --help           Print help\n\
    --version        Print version";

fn main() -> std::process::ExitCode {
    if let Err(e) = run() {
        eprintln!("niriplay: {e:#}");
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}

fn run() -> Result<()> {
    let mut args = env::args_os().skip(1);
    let mut path = None;
    let mut check = false;
    let mut demo = false;
    let mut history = false;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--help" | "-h") => {
                println!("{HELP}");
                return Ok(());
            }
            Some("--version" | "-V") => {
                println!("niriplay {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            Some("--config") => {
                path = Some(PathBuf::from(args.next().context("--config needs a path")?))
            }
            Some("--check") => check = true,
            Some("--demo") => demo = true,
            Some("--sessions") => history = true,
            Some("--track-session") if !demo && !check && !history && path.is_none() => {
                let payload = args
                    .next()
                    .and_then(|arg| arg.into_string().ok())
                    .context("missing session data")?;
                return niri::monitor(&niri::socket_path()?, serde_json::from_str(&payload)?);
            }
            Some("--demo-game") if !demo && !check && !history && path.is_none() => {
                let title = args.next().context("--demo-game needs a title")?;
                return demo_game(&title.to_string_lossy());
            }
            _ => bail!("unknown argument {:?}; see --help", arg),
        }
    }
    ensure!(
        !(demo || history) || (path.is_none() && !check && !(demo && history)),
        "--demo and --sessions cannot be combined with other options"
    );
    if history {
        let history = sessions::load(&sessions::state_dir()?)?;
        println!("{}", serde_json::to_string_pretty(&history)?);
        return Ok(());
    }
    let allow_missing = path.is_none() && !check;
    let path = path.unwrap_or_else(config::default_path);
    let cfg = if demo {
        config::demo()?
    } else {
        let mut cfg = config::load(&path, allow_missing)?;
        cfg.add_discovered_games()?;
        cfg
    };
    if check {
        println!("{}: valid ({} games)", path.display(), cfg.games.len());
        return Ok(());
    }
    launcher(&cfg, &path, !demo)
}

fn sdl<T, E: std::fmt::Display>(r: std::result::Result<T, E>) -> Result<T> {
    r.map_err(|e| anyhow!("{e}"))
}

fn renderer(window: Window) -> Result<WindowCanvas> {
    // SAFETY: SDL creates a fresh renderer for a live window; Canvas owns it.
    let raw = unsafe { sdl3::sys::render::SDL_CreateRenderer(window.raw(), std::ptr::null()) };
    ensure!(
        !raw.is_null(),
        "creating SDL renderer: {}",
        sdl3::get_error()
    );
    Ok(unsafe { Canvas::from_window_and_renderer(window, raw) })
}

enum View {
    Library,
    Queued,
    Waiting {
        started: Instant,
        attempt: niri::Attempt,
        ready: Option<niri::Running>,
    },
    Fade {
        started: Instant,
    },
    Playing,
    Failed(String),
}

#[derive(Clone, Copy)]
enum Action {
    Move(isize),
    First,
    Last,
    Confirm,
    Back,
    Guide(u32),
    Click(Hit),
}

struct Navigation {
    selected: usize,
    focus: f32,
    reveal: f32,
    with_pad: bool,
    view: View,
}

impl Navigation {
    fn handle(&mut self, action: Action, games: usize) -> bool {
        match (&self.view, action) {
            (View::Library, Action::Back) => return false,
            (View::Library, _) if games == 0 => (),
            (View::Library, Action::Confirm | Action::Click(Hit::Play)) => self.view = View::Queued,
            (View::Library, Action::Click(Hit::Card(index))) if index == self.selected => {
                self.view = View::Queued
            }
            (View::Library, action) => {
                let next = match action {
                    Action::Move(delta) => {
                        self.selected.saturating_add_signed(delta).min(games - 1)
                    }
                    Action::First => 0,
                    Action::Last => games - 1,
                    Action::Click(Hit::Card(index)) => index.min(games - 1),
                    _ => self.selected,
                };
                if next != self.selected {
                    self.selected = next;
                    self.reveal = 0.25;
                }
            }
            (View::Waiting { .. } | View::Queued, Action::Back | Action::Click(Hit::Back))
            | (View::Failed(_), Action::Confirm | Action::Back | Action::Click(Hit::Back)) => {
                self.view = View::Library
            }
            _ => (),
        }
        true
    }

    fn animate(&mut self, games: usize, dt: f32) -> bool {
        let target = self.selected.min(games.saturating_sub(1)) as f32;
        let delta = target - self.focus;
        let change = delta != 0. || self.reveal < 1.;
        self.focus = if delta.abs() < 0.005 {
            target
        } else if delta.abs() > 5. {
            target - delta.signum() * 2.
        } else {
            target - delta * (-16. * dt).exp()
        };
        self.reveal = (self.reveal + dt * 4.4).min(1.);
        change
    }
}

fn launcher(cfg: &Config, path: &Path, record: bool) -> Result<()> {
    let socket = niri::socket_path()?;
    let output = niri::focused_output(&socket).context("contacting niri")?;
    sdl3::hint::set("SDL_VIDEO_DRIVER", "wayland");
    // SDL does not always see a Wayland layer's keyboard focus as toplevel focus.
    sdl3::hint::set("SDL_JOYSTICK_ALLOW_BACKGROUND_EVENTS", "1");
    let sdl_ctx = sdl(sdl3::init())?;
    let video = sdl(sdl_ctx.video())?;
    let mut history_query = (record && !cfg.games.is_empty()).then(sessions::load_summary);
    let mut history = None;
    let (mut canvas, mut layer) = layer::Layer::new(video, output)?;
    let creator = canvas.texture_creator();
    let mut ui = Ui::new(
        &creator,
        cfg.theme.font.as_deref(),
        cfg.theme.wallpaper.as_deref(),
        cfg.theme.wallpaper_blur,
    )?;
    let mut events = sdl(sdl_ctx.event_pump())?;
    let gamepads = sdl_ctx.gamepad().ok();
    let mut pads: HashMap<JoystickId, Gamepad> = HashMap::new();
    let mut axes: HashMap<JoystickId, i16> = HashMap::new();
    if let Some(g) = &gamepads {
        for id in g.gamepads().unwrap_or_default() {
            if let Ok(pad) = g.open(id) {
                pads.insert(id, pad);
            }
        }
    }
    let mut nav = Navigation {
        selected: 0,
        focus: 0.,
        reveal: 1.,
        with_pad: !pads.is_empty(),
        view: View::Library,
    };
    let mut last = Instant::now();
    let mut dirty = true;
    let mut wait_ms = 0;
    let mut focus_task = None;
    let mut running: Option<niri::Running> = None;
    let mut fade_frame = None;
    let mut last_output = None;
    let mut parked = None;
    let mut matched = None;
    let mut menu: Option<game_menu::Menu> = None;
    let mut telemetry = game_menu::Telemetry::default();
    let mut next_telemetry = Instant::now();
    let mut bar = game_menu::Telemetry::read(None);
    let mut next_bar = Instant::now() + Duration::from_secs(5);
    let mut close_request: Option<std::sync::mpsc::Receiver<Result<()>>> = None;
    'window: loop {
        let first = if wait_ms > 0 {
            events.wait_event_timeout_ms(wait_ms)
        } else {
            None
        };
        if !layer.sync(canvas.window_mut())? {
            break;
        }
        let output = sdl(canvas.output_size())?;
        dirty |= last_output.replace(output) != Some(output);
        for event in first.into_iter().chain(events.poll_iter()) {
            let action = match event {
                Event::Quit { .. }
                | Event::Window {
                    win_event: WindowEvent::CloseRequested,
                    ..
                } => break 'window,
                Event::Window { .. } => {
                    dirty = true;
                    None
                }
                Event::ControllerDeviceAdded { which, .. } => {
                    if let std::collections::hash_map::Entry::Vacant(slot) =
                        pads.entry(JoystickId(which))
                        && let Some(pad) = gamepads
                            .as_ref()
                            .and_then(|g| g.open(JoystickId(which)).ok())
                    {
                        slot.insert(pad);
                    }
                    None
                }
                Event::ControllerDeviceRemoved { which, .. } => {
                    pads.remove(&JoystickId(which));
                    axes.remove(&JoystickId(which));
                    if pads.is_empty() && nav.with_pad {
                        nav.with_pad = false;
                        dirty = true;
                    }
                    None
                }
                Event::ControllerButtonDown { button, which, .. } => {
                    nav.with_pad = true;
                    match button {
                        Button::Guide => Some(Action::Guide(which)),
                        Button::DPadLeft | Button::DPadUp => Some(Action::Move(-1)),
                        Button::DPadRight | Button::DPadDown => Some(Action::Move(1)),
                        Button::LeftShoulder => Some(Action::Move(-5)),
                        Button::RightShoulder => Some(Action::Move(5)),
                        Button::South | Button::Start => Some(Action::Confirm),
                        Button::East | Button::Back => Some(Action::Back),
                        _ => {
                            dirty = true;
                            None
                        }
                    }
                }
                Event::ControllerAxisMotion {
                    axis: Axis::LeftX,
                    which,
                    value,
                    ..
                } => {
                    let old = axes.entry(JoystickId(which)).or_insert(0);
                    let direction = if value < -17_000 {
                        -1
                    } else if value > 17_000 {
                        1
                    } else if value.abs_diff(0) < 9_000 {
                        0
                    } else {
                        *old
                    };
                    let crossed = direction != *old && direction != 0;
                    *old = direction;
                    if crossed {
                        nav.with_pad = true;
                        Some(Action::Move(direction.into()))
                    } else {
                        None
                    }
                }
                Event::KeyDown {
                    keycode, repeat, ..
                } => {
                    if nav.with_pad {
                        nav.with_pad = false;
                        dirty = true;
                    }
                    match keycode {
                        Some(Keycode::Left | Keycode::Up) => Some(Action::Move(-1)),
                        Some(Keycode::Right | Keycode::Down) => Some(Action::Move(1)),
                        Some(Keycode::PageUp) => Some(Action::Move(-5)),
                        Some(Keycode::PageDown) => Some(Action::Move(5)),
                        Some(Keycode::Home) => Some(Action::First),
                        Some(Keycode::End) => Some(Action::Last),
                        Some(Keycode::Return | Keycode::KpEnter | Keycode::Space) if !repeat => {
                            Some(Action::Confirm)
                        }
                        Some(Keycode::Escape) if !repeat => Some(Action::Back),
                        _ => None,
                    }
                }
                Event::MouseButtonUp {
                    mouse_btn: MouseButton::Left,
                    x,
                    y,
                    ..
                } => {
                    nav.with_pad = false;
                    ui.hit(&canvas, x, y).map(Action::Click)
                }
                Event::MouseWheel { x, y, .. } if x != 0. || y != 0. => {
                    nav.with_pad = false;
                    Some(Action::Move(if x > 0. || (x == 0. && y < 0.) {
                        1
                    } else {
                        -1
                    }))
                }
                _ => None,
            };
            let Some(action) = action else {
                continue;
            };
            if matches!(nav.view, View::Playing) {
                use game_menu::{Effect, Input};
                let game = running.as_ref().expect("running game after handoff");
                let effect = match (menu.as_mut(), action) {
                    (None, Action::Guide(controller)) if niri::game_has_focus(&socket, game.id) => {
                        menu = Some(game_menu::Menu::new(controller));
                        next_telemetry = Instant::now();
                        layer.resume_input();
                        dirty = true;
                        Effect::Stay
                    }
                    (Some(_), Action::Guide(_)) => Effect::Hide,
                    (Some(menu), action) => {
                        let input = match action {
                            Action::Move(direction) => Some(Input::Select(direction > 0)),
                            Action::Confirm => Some(Input::Activate),
                            Action::Back => Some(Input::Back),
                            Action::Click(Hit::MenuButton(right)) => Some(Input::Click(right)),
                            _ => None,
                        };
                        if let Some(input) = input {
                            dirty = true;
                            menu.handle(input)
                        } else {
                            Effect::Stay
                        }
                    }
                    _ => Effect::Stay,
                };
                match effect {
                    Effect::Stay => (),
                    Effect::Hide => {
                        menu = None;
                        layer.release_input();
                        parked = None;
                    }
                    Effect::CloseGame => {
                        close_request = Some(niri::close_game(socket.clone(), game.id))
                    }
                }
            } else {
                if !nav.handle(action, cfg.games.len()) {
                    break 'window;
                }
                dirty = true;
            }
        }
        let now = Instant::now();
        let dt = (now - last).as_secs_f32().min(0.05);
        last = now;
        let moving = nav.animate(cfg.games.len(), dt);
        let browsing = matches!(nav.view, View::Library);
        if browsing && now >= next_bar {
            let data = game_menu::Telemetry::read(None);
            dirty |= data != bar;
            bar = data;
            next_bar = now + Duration::from_secs(5);
        }
        dirty |= moving | ui.supply(cfg, nav.selected, nav.focus)?;
        if let Some(rx) = &history_query {
            match rx.try_recv() {
                Ok(Ok(summary)) => {
                    history = Some(summary);
                    history_query = None;
                    dirty = true;
                }
                Ok(Err(e)) => {
                    eprintln!("niriplay: could not load sessions: {e:#}");
                    history_query = None;
                }
                Err(TryRecvError::Disconnected) => history_query = None,
                Err(TryRecvError::Empty) => (),
            }
        }
        dirty |= matches!(nav.view, View::Waiting { .. } | View::Queued);
        if let View::Waiting { attempt, ready, .. } = &mut nav.view {
            if ready.is_none() {
                match attempt.result.try_recv() {
                    Ok(Ok(game)) => *ready = Some(game),
                    Ok(Err(e)) => nav.view = View::Failed(format!("{e:#}")),
                    Err(TryRecvError::Disconnected) => {
                        nav.view = View::Failed("The launch watcher stopped unexpectedly.".into())
                    }
                    Err(TryRecvError::Empty) => (),
                }
            }
            if let View::Waiting { ready, started, .. } = &mut nav.view
                && now - *started >= Duration::from_millis(cfg.splash.min_ms)
                && let Some(game) = ready.take()
            {
                layer.release_input();
                focus_task = Some(niri::focus(socket.clone(), game.id));
                running = Some(game);
                nav.view = View::Fade { started: now };
            }
        }
        if let View::Fade { started } = nav.view {
            let fade = cfg.splash.fade_ms;
            let t = if fade == 0 {
                1.
            } else {
                (now - started).as_secs_f32() * 1000. / fade as f32
            };
            if t >= 1. {
                fade_frame = None;
                nav.view = View::Playing;
            } else {
                if fade_frame.is_none() {
                    fade_frame = Some(ui.snapshot(
                        &mut canvas,
                        Frame {
                            config: cfg,
                            path,
                            selected: nav.selected,
                            focus: nav.focus,
                            status: &bar,
                            reveal: nav.reveal,
                            pad: nav.with_pad,
                            history: None,
                            screen: Screen::Splash {
                                seconds: 0.,
                                ready: true,
                            },
                        },
                    )?);
                }
                if let Some(frame) = &mut fade_frame {
                    ui::draw_fade(&mut canvas, frame, t)?;
                }
                wait_ms = 16;
                continue;
            }
        }
        if matches!(nav.view, View::Playing) {
            let game = running.as_ref().expect("running game after handoff");
            match game.finished.try_recv() {
                Err(TryRecvError::Empty) => {
                    if let Some(menu) = menu.as_mut() {
                        if let Some(rx) = &close_request {
                            match rx.try_recv() {
                                Ok(result) => {
                                    if let Err(e) = result {
                                        eprintln!("niriplay: could not close game: {e:#}");
                                        menu.close_failed(
                                            "Couldn't request exit. Try again or resume.",
                                        );
                                        dirty = true;
                                    }
                                    close_request = None;
                                }
                                Err(TryRecvError::Disconnected) => {
                                    menu.close_failed(
                                        "Couldn't request exit. Try again or resume.",
                                    );
                                    close_request = None;
                                    dirty = true;
                                }
                                Err(TryRecvError::Empty) => (),
                            }
                        }
                        if menu
                            .closing_since
                            .is_some_and(|since| since.elapsed() >= Duration::from_secs(8))
                        {
                            menu.close_failed(
                                "Still running. Resume to check for an in-game quit prompt.",
                            );
                            dirty = true;
                        }
                        if now >= next_telemetry {
                            let data =
                                game_menu::Telemetry::read(pads.get(&JoystickId(menu.controller)));
                            dirty |= data != telemetry;
                            telemetry = data;
                            next_telemetry = now + Duration::from_secs(1);
                        }
                        if dirty {
                            ui.draw(
                                &mut canvas,
                                Frame {
                                    config: cfg,
                                    path,
                                    selected: nav.selected,
                                    focus: nav.focus,
                                    status: &bar,
                                    reveal: nav.reveal,
                                    pad: nav.with_pad,
                                    history: None,
                                    screen: Screen::GameMenu(menu, &telemetry),
                                },
                            )?;
                            dirty = false;
                        }
                        wait_ms = 12;
                        continue;
                    }
                    let under = layer.behind_game(&mut matched, game);
                    if parked != Some(under) || (under && dirty) {
                        layer.position(under);
                        if under {
                            ui.draw(
                                &mut canvas,
                                Frame {
                                    config: cfg,
                                    path,
                                    selected: nav.selected,
                                    focus: nav.focus,
                                    status: &bar,
                                    reveal: nav.reveal,
                                    pad: nav.with_pad,
                                    history: history.as_ref(),
                                    screen: Screen::Library,
                                },
                            )?;
                        } else {
                            ui::clear_overlay(&mut canvas)?;
                        }
                        dirty = false;
                        parked = Some(under);
                    }
                    wait_ms = 12;
                    continue;
                }
                Ok(Ok(())) => (),
                result => {
                    eprintln!("niriplay: game-window watcher ended unexpectedly: {result:?}");
                    niri::focused_output(&socket)?;
                }
            }
            running = None;
            menu = None;
            close_request = None;
            parked = None;
            matched = None;
            layer.resume_input();
            history_query = record.then(sessions::load_summary);
            nav.view = View::Library;
            dirty = true;
        }
        if dirty {
            let screen = match &nav.view {
                View::Library => Screen::Library,
                View::Queued => Screen::Splash {
                    seconds: 0.,
                    ready: false,
                },
                View::Waiting { started, .. } => Screen::Splash {
                    seconds: (now - *started).as_secs_f32(),
                    ready: false,
                },
                View::Fade { .. } | View::Playing => {
                    unreachable!("handoff has its own rendering path")
                }
                View::Failed(message) => Screen::Error(message),
            };
            ui.draw(
                &mut canvas,
                Frame {
                    config: cfg,
                    path,
                    selected: nav.selected,
                    focus: nav.focus,
                    status: &bar,
                    reveal: nav.reveal,
                    pad: nav.with_pad,
                    history: history.as_ref(),
                    screen,
                },
            )?;
            dirty = false;
        }
        if matches!(nav.view, View::Queued) {
            let started = Instant::now();
            let attempt = niri::launch(
                socket.clone(),
                cfg.games[nav.selected].clone(),
                Duration::from_secs(cfg.splash.timeout_secs),
                record,
            );
            nav.view = View::Waiting {
                started,
                attempt,
                ready: None,
            };
        }
        wait_ms = if moving || matches!(nav.view, View::Waiting { .. }) {
            16
        } else if ui.waiting_art() || history_query.is_some() || !pads.is_empty() {
            32
        } else {
            160
        };
    }
    drop(layer);
    if let Some(task) = focus_task {
        let _ = task.join();
    }
    Ok(())
}

fn demo_game(title: &str) -> Result<()> {
    // Stand-in for a slow game. Tests can run it through XWayland, too.
    std::thread::sleep(Duration::from_millis(1300));
    if env::var_os("SDL_VIDEO_DRIVER").is_none() {
        sdl3::hint::set("SDL_VIDEO_DRIVER", "wayland");
    }
    let sdl_ctx = sdl(sdl3::init())?;
    let video = sdl(sdl_ctx.video())?;
    let mut canvas = renderer(sdl(video.window(title, 960, 540).fullscreen().build())?)?;
    let mut events = sdl(sdl_ctx.event_pump())?;
    let pads = sdl_ctx.gamepad().ok().map(|g| {
        g.gamepads()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|id| g.open(id).ok())
            .collect::<Vec<_>>()
    });
    loop {
        let (w, h) = sdl(canvas.output_size())?;
        let zoom = w as f32 / 960.;
        sdl(canvas.set_scale(zoom, zoom))?;
        let y = (h as f32 / zoom) * 0.5;
        canvas.set_draw_color(Color::RGB(10, 26, 34));
        canvas.clear();
        canvas.set_draw_color(Color::RGB(35, 73, 79));
        for offset in 0..15 {
            sdl(canvas.draw_rect(FRect::new(
                36. + offset as f32 * 13.,
                y - 206. + offset as f32 * 4.,
                888. - offset as f32 * 26.,
                412. - offset as f32 * 8.,
            )))?;
        }
        canvas.set_draw_color(Color::RGB(10, 26, 34));
        sdl(canvas.fill_rect(FRect::new(222., y - 69., 516., 138.)))?;
        sdl(canvas.set_scale(zoom * 2., zoom * 2.))?;
        let y = y / 2.;
        canvas.set_draw_color(Color::RGB(101, 245, 203));
        sdl(canvas.draw_debug_text("NIRIPLAY / HANDOFF COMPLETE", FPoint::new(124., y - 20.)))?;
        canvas.set_draw_color(Color::RGB(238, 245, 252));
        sdl(canvas.draw_debug_text(title, FPoint::new(124., y + 4.)))?;
        canvas.set_draw_color(Color::RGB(150, 171, 188));
        sdl(canvas.draw_debug_text("Esc / B to quit this demo", FPoint::new(124., y + 22.)))?;
        canvas.present();
        if matches!(
            events.wait_event_timeout_ms(250),
            Some(
                Event::Quit { .. }
                    | Event::KeyDown {
                        keycode: Some(Keycode::Escape),
                        ..
                    }
                    | Event::ControllerButtonDown {
                        button: Button::East,
                        ..
                    }
                    | Event::Window {
                        win_event: WindowEvent::CloseRequested,
                        ..
                    }
            )
        ) {
            break;
        }
    }
    drop(pads);
    Ok(())
}
