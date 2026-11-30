use crate::{
    art::{self, ArtJob},
    config::{Config, Rgb},
    game_menu::{Menu, Page, Telemetry},
    sessions::{self, Summary, Totals},
};
use anyhow::{Context, Result, anyhow};
use fontdue::{Font, FontSettings};
use image::RgbaImage;
use sdl3::{
    pixels::{Color, PixelFormat},
    render::{BlendMode, FPoint, FRect, Texture, TextureCreator, WindowCanvas},
    video::WindowContext,
};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::Path,
    process::Command,
    sync::mpsc::{Receiver, Sender},
};

const WHITE: Color = Color::RGB(239, 245, 252);
const MUTED: Color = Color::RGB(156, 171, 187);
const DIM: Color = Color::RGB(110, 128, 147);
const LINE: Color = Color::RGB(44, 60, 74);
const INK: Color = Color::RGB(8, 18, 23);
const PANEL: Color = Color::RGB(15, 24, 35);

#[derive(Clone, Copy, Hash, Eq, PartialEq)]
enum Face {
    Regular,
    Bold,
    Mono,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    Card(usize),
    Play,
    Back,
    MenuButton(bool),
}

pub enum Screen<'a> {
    Library,
    Splash { seconds: f32, ready: bool },
    Error(&'a str),
    GameMenu(&'a Menu, &'a Telemetry),
}

pub struct Frame<'a> {
    pub config: &'a Config,
    pub path: &'a Path,
    pub selected: usize,
    pub scroll: f32,
    pub reveal: f32,
    pub pad: bool,
    pub history: Option<&'a Summary>,
    pub screen: Screen<'a>,
}

struct CachedText<'a> {
    texture: Texture<'a>,
    width: u32,
    height: u32,
    above: f32,
}

pub struct Ui<'a> {
    creator: &'a TextureCreator<WindowContext>,
    fonts: [Font; 3],
    captions: HashMap<(String, Face, u16), CachedText<'a>>,
    gallery: HashMap<usize, Texture<'a>>,
    pending: HashSet<usize>,
    jobs: Sender<ArtJob>,
    images: Receiver<(usize, RgbaImage)>,
    gradient: Texture<'a>,
    hits: Vec<(FRect, Hit)>,
    w: f32,
    h: f32,
    pixel_ratio: f32,
}

impl<'a> Ui<'a> {
    pub fn new(creator: &'a TextureCreator<WindowContext>, font: Option<&Path>) -> Result<Self> {
        let load = |family, custom: Option<&Path>| -> Result<Font> {
            let path = match custom {
                Some(path) => {
                    fs::read(path).with_context(|| format!("reading font {}", path.display()))?
                }
                None => {
                    let matched = Command::new("fc-match")
                        .args(["-f", "%{file}", family])
                        .output()
                        .context("need fontconfig (fc-match), or set theme.font")?;
                    let path = String::from_utf8(matched.stdout)?;
                    fs::read(&path)
                        .with_context(|| format!("reading fontconfig match for {family}: {path}"))?
                }
            };
            Font::from_bytes(path, FontSettings::default())
                .map_err(|e| anyhow!("could not read {family} font: {e}"))
        };
        let fonts = [
            load("sans-serif", font)?,
            load("sans-serif:style=Bold", font)?,
            load("monospace", font)?,
        ];
        let gradient = texture(creator, 256, 1, &art::fade_pixels())?;
        let (jobs, images) = art::worker();
        Ok(Self {
            creator,
            fonts,
            captions: HashMap::new(),
            gallery: HashMap::new(),
            pending: HashSet::new(),
            jobs,
            images,
            gradient,
            hits: Vec::new(),
            w: 1280.,
            h: 800.,
            pixel_ratio: 1.,
        })
    }

    pub fn supply(&mut self, cfg: &Config, selected: usize, scroll: f32) -> Result<bool> {
        let left = (scroll.floor() as usize).saturating_sub(1);
        let vicinity = |i: usize| i == selected || (left..left.saturating_add(8)).contains(&i);
        let mut changed = false;
        while let Ok((index, image)) = self.images.try_recv() {
            self.pending.remove(&index);
            if vicinity(index) {
                self.gallery.insert(
                    index,
                    texture(self.creator, art::W, art::H, image.as_raw())?,
                );
                changed = true;
            }
        }
        self.gallery.retain(|i, _| vicinity(*i));
        if cfg.games.is_empty() {
            return Ok(changed);
        }
        for index in std::iter::once(selected).chain(left..(left + 8).min(cfg.games.len())) {
            if self.pending.len() >= 8 {
                break;
            }
            if !self.gallery.contains_key(&index) && self.pending.insert(index) {
                let g = &cfg.games[index];
                let _ = self.jobs.send(ArtJob {
                    index,
                    accent: g.accent.unwrap_or(cfg.theme.accent),
                    path: g.artwork.clone(),
                });
            }
        }
        Ok(changed)
    }

    pub fn waiting_art(&self) -> bool {
        !self.pending.is_empty()
    }

    pub fn hit(&self, c: &WindowCanvas, x: f32, y: f32) -> Option<Hit> {
        let (w, h) = c.window().size();
        let p = FPoint::new(x * self.w / w.max(1) as f32, y * self.h / h.max(1) as f32);
        self.hits
            .iter()
            .rev()
            .find(|(r, _)| p.x >= r.x && p.x < r.x + r.w && p.y >= r.y && p.y < r.y + r.h)
            .map(|(_, hit)| *hit)
    }

    pub fn draw(&mut self, c: &mut WindowCanvas, f: Frame<'_>) -> Result<()> {
        self.paint(c, f)?;
        present(c)
    }

    pub fn snapshot(&mut self, c: &mut WindowCanvas, f: Frame<'_>) -> Result<Texture<'a>> {
        let (w, h) = c.output_size()?;
        let mut target = self
            .creator
            .create_texture_target(PixelFormat::RGBA32, w, h)?;
        let mut result = Ok(());
        c.with_texture_canvas(&mut target, |c| result = self.paint(c, f))?;
        result?;
        target.set_blend_mode(BlendMode::Blend);
        Ok(target)
    }

    fn paint(&mut self, c: &mut WindowCanvas, f: Frame<'_>) -> Result<()> {
        let (px, py) = c
            .output_size()
            .map_err(|e| anyhow!("renderer output: {e}"))?;
        let scale = (px as f32 / 1280.).min(py as f32 / 750.).max(0.01);
        let ratio = (scale * 4.).round().clamp(2., 16.) / 4.;
        if ratio != self.pixel_ratio || self.captions.len() > 360 {
            self.pixel_ratio = ratio;
            self.captions.clear();
        }
        self.w = px as f32 / scale;
        self.h = py as f32 / scale;
        c.set_scale(scale, scale)
            .map_err(|e| anyhow!("renderer scale: {e}"))?;
        c.set_blend_mode(BlendMode::Blend);
        c.set_draw_color(if matches!(f.screen, Screen::GameMenu(..)) {
            Color::RGBA(0, 0, 0, 0)
        } else {
            color(f.config.theme.background)
        });
        c.clear();
        self.hits.clear();
        match f.screen {
            Screen::Library => self.library(c, &f),
            Screen::Splash { seconds, ready } => self.splash(c, &f, seconds, ready),
            Screen::Error(message) => self.error(c, &f, message),
            Screen::GameMenu(menu, data) => self.game_menu(c, &f, menu, data),
        }
        Ok(())
    }

    fn game_menu(&mut self, c: &mut WindowCanvas, f: &Frame<'_>, menu: &Menu, data: &Telemetry) {
        let g = &f.config.games[f.selected];
        let accent = color(g.accent.unwrap_or(f.config.theme.accent));
        rect(c, 0., 0., self.w, self.h, Color::RGBA(0, 0, 0, 143));
        let w = 660.;
        let (x, y) = ((self.w - w) / 2., (self.h - 348.) / 2.);
        let panel = FRect::new(x, y, w, 348.);
        fill(c, panel, PANEL);
        outline(c, panel, LINE);
        rect(c, x, y, 82., 2., accent);
        self.text(
            c,
            "NIRIPLAY  /  IN GAME",
            Face::Mono,
            13.,
            accent,
            x + 25.,
            y + 22.,
        );
        let label = self.fit(&g.title, Face::Bold, 32., w - 200.);
        self.text(c, &label, Face::Bold, 32., WHITE, x + 23., y + 47.);
        self.text(
            c,
            &data.clock,
            Face::Mono,
            31.,
            WHITE,
            x + w - 25. - self.width(&data.clock, Face::Mono, 31.),
            y + 24.,
        );

        let system = data
            .system
            .as_deref()
            .map(|value| format!("SYSTEM  {value}"));
        let controller = data
            .controller
            .as_deref()
            .map(|value| format!("CONTROLLER  {value}"));
        let mut next = x + 25.;
        for label in [system, controller].into_iter().flatten() {
            let width = self.width(&label, Face::Mono, 13.) + 25.;
            let badge = FRect::new(next, y + 106., width, 29.);
            fill(c, badge, Color::RGB(22, 36, 49));
            outline(c, badge, LINE);
            self.text(c, &label, Face::Mono, 13., MUTED, next + 12., y + 112.);
            next += width + 10.;
        }
        rect(c, x + 25., y + 155., w - 50., 1., LINE);
        let (body, left, right) = match menu.page {
            Page::Menu => (
                menu.status
                    .unwrap_or("Resume playing or exit to the library."),
                "Resume game",
                "Exit game",
            ),
            Page::Confirm => (
                "Exit this game? Unsaved progress may be lost.",
                "Cancel",
                "Exit to library",
            ),
            Page::Closing => ("Waiting for the game to close…", "", ""),
        };
        self.text(c, body, Face::Regular, 18., WHITE, x + 25., y + 173.);
        for (secondary, label) in [(false, left), (true, right)] {
            if label.is_empty() {
                continue;
            }
            let button = FRect::new(
                x + 25. + if secondary { 314. } else { 0. },
                y + 218.,
                296.,
                54.,
            );
            let focused = menu.secondary == secondary;
            fill(
                c,
                button,
                if focused {
                    accent
                } else {
                    Color::RGB(22, 36, 49)
                },
            );
            outline(c, button, if focused { accent } else { LINE });
            self.text(
                c,
                label,
                Face::Bold,
                18.,
                if focused { INK } else { WHITE },
                button.x + 16.,
                button.y + 15.,
            );
            self.hits.push((button, Hit::MenuButton(secondary)));
        }
        self.text(
            c,
            "HOME  Hide     /     A  Select     /     B  Back",
            Face::Mono,
            13.,
            MUTED,
            x + 25.,
            y + 310.,
        );
    }

    fn header(&mut self, c: &mut WindowCanvas, accent: Color, section: &str) {
        let x = 53.;
        for i in 0..3 {
            let n = i as f32;
            line(c, x + 6. * n, 49., x + 10. + 6. * n, 31., accent);
            line(c, x + 1. + 6. * n, 49., x + 11. + 6. * n, 31., accent);
        }
        self.text(c, "NIRIPLAY", Face::Bold, 18., WHITE, x + 34., 29.);
        let sw = self.width(section, Face::Mono, 12.);
        rect(c, self.w - 66. - sw, 37., 5., 5., accent);
        self.text(c, section, Face::Mono, 12., MUTED, self.w - 53. - sw, 30.);
        rect(c, x, 66., self.w - 2. * x, 1., LINE);
    }

    fn library(&mut self, c: &mut WindowCanvas, f: &Frame<'_>) {
        let theme = &f.config.theme;
        let global = color(theme.accent);
        self.header(c, global, "NIRI / GAME LIBRARY");
        let x = 53.;
        let w = self.w - 2. * x;
        let hy = 88.;
        let hh = self.h - 341.;
        let Some(g) = f.config.games.get(f.selected) else {
            let panel = FRect::new(x, hy, w, hh + 176.);
            fill(c, panel, PANEL);
            outline(c, panel, LINE);
            self.text(
                c,
                "YOUR LIBRARY",
                Face::Mono,
                14.,
                global,
                x + 40.,
                hy + 45.,
            );
            self.text(
                c,
                "Ready when you are.",
                Face::Bold,
                53.,
                WHITE,
                x + 38.,
                hy + 85.,
            );
            self.text(
                c,
                "Add a game folder with a launch.sh, or add a [[games]] entry below.",
                Face::Regular,
                21.,
                MUTED,
                x + 41.,
                hy + 167.,
            );
            for (row, part) in self
                .wrap(&f.path.to_string_lossy(), Face::Mono, 15., w - 82., 2)
                .iter()
                .enumerate()
            {
                self.text(
                    c,
                    part,
                    Face::Mono,
                    15.,
                    global,
                    x + 41.,
                    hy + 209. + row as f32 * 22.,
                );
            }
            self.footer(
                c,
                if f.pad {
                    &[("B", "Exit")]
                } else {
                    &[("Esc", "Exit")]
                },
            );
            return;
        };
        let accent = color(g.accent.unwrap_or(theme.accent));
        let hero = FRect::new(x, hy, w, hh);
        fill(c, hero, PANEL);
        self.art(
            c,
            f.selected,
            FRect::new(x + w * 0.27, hy, w * 0.73, hh),
            f.reveal,
            PANEL,
        );
        self.shade(c, FRect::new(x + w * 0.27, hy, w * 0.49, hh), PANEL);
        outline(c, hero, LINE);
        rect(c, x, hy, 58., 2., accent);
        let content = x + 39.;
        let top = hy + (hh * 0.17).min(78.);
        self.text(
            c,
            &format!("SELECTED  /  {:02}", f.selected + 1),
            Face::Mono,
            13.,
            accent,
            content,
            top,
        );
        let title = self.fit(&g.title, Face::Bold, 65., w * 0.6);
        self.text(c, &title, Face::Bold, 65., WHITE, content - 3., top + 27.);
        let category = g
            .category
            .as_deref()
            .unwrap_or("CUSTOM COMMAND")
            .to_uppercase();
        let category = self.fit(&category, Face::Mono, 13., w * 0.52);
        self.text(c, &category, Face::Mono, 13., accent, content, top + 114.);
        if let Some(desc) = &g.description {
            for (i, ln) in self
                .wrap(desc, Face::Regular, 19., w * 0.43, 2)
                .iter()
                .enumerate()
            {
                self.text(
                    c,
                    ln,
                    Face::Regular,
                    19.,
                    MUTED,
                    content,
                    top + 145. + i as f32 * 26.,
                );
            }
        }
        let button = FRect::new(content, top + 217., 179., 51.);
        self.play_button(c, button, "PLAY NOW", accent);
        self.hits.push((button, Hit::Play));
        self.target(c, x + w - 42., hy + 32., accent);
        if let Some(history) = f.history {
            self.playtime(
                c,
                history.get(g.session_key()),
                accent,
                x + w - 18.,
                hy + hh - 18.,
            );
        }

        let row = hy + hh + 33.;
        self.text(c, "LIBRARY", Face::Bold, 22., WHITE, x, row - 3.);
        let count = format!("{:02} / {:02}", f.selected + 1, f.config.games.len());
        self.text(
            c,
            &count,
            Face::Mono,
            13.,
            MUTED,
            x + w - self.width(&count, Face::Mono, 13.),
            row + 3.,
        );
        let ty = row + 34.;
        let gap = 13.;
        let tw = (w - gap * 4.) / 5.;
        let th = 125.;
        let clip = sdl3::rect::Rect::new(
            x as i32,
            (ty - 2.) as i32,
            w.ceil() as u32,
            (th + 4.) as u32,
        );
        c.set_clip_rect(clip);
        for i in (f.scroll as usize)..((f.scroll.ceil() as usize + 5).min(f.config.games.len())) {
            let game = &f.config.games[i];
            let at = x + (i as f32 - f.scroll) * (tw + gap);
            let active = i == f.selected;
            let tile = FRect::new(at, ty, tw, th);
            let edge = if active { accent } else { LINE };
            fill(c, tile, PANEL);
            self.art(
                c,
                i,
                FRect::new(at, ty, tw, th - 29.),
                if active { 1. } else { 0.67 },
                PANEL,
            );
            rect(
                c,
                at,
                ty + th - 31.,
                tw,
                31.,
                if active {
                    Color::RGB(27, 49, 55)
                } else {
                    PANEL
                },
            );
            outline(c, tile, edge);
            if active {
                rect(c, at, ty, tw, 2., accent);
            }
            let label = self.fit(&game.title, Face::Bold, 14., tw - 25.);
            self.text(
                c,
                &label,
                Face::Bold,
                14.,
                if active { WHITE } else { MUTED },
                at + 11.,
                ty + th - 25.,
            );
            self.text(
                c,
                &format!("{:02}", i + 1),
                Face::Mono,
                10.,
                if active { accent } else { MUTED },
                at + 9.,
                ty + 8.,
            );
            let l = at.max(x);
            let r = (at + tw).min(x + w);
            if r > l {
                self.hits.push((FRect::new(l, ty, r - l, th), Hit::Card(i)));
            }
        }
        c.set_clip_rect(None);
        self.footer(
            c,
            if f.pad {
                &[("D-Pad", "Browse"), ("A", "Play"), ("B", "Exit")]
            } else {
                &[
                    ("Left / Right", "Browse"),
                    ("Enter", "Play"),
                    ("Esc", "Exit"),
                ]
            },
        );
    }

    fn playtime(
        &mut self,
        c: &mut WindowCanvas,
        totals: Option<&Totals>,
        accent: Color,
        right: f32,
        bottom: f32,
    ) {
        let Some(t) = totals else {
            let name = "NO SESSIONS YET";
            self.text(
                c,
                name,
                Face::Mono,
                11.,
                MUTED,
                right - self.width(name, Face::Mono, 11.),
                bottom - 15.,
            );
            return;
        };
        let header = format!(
            "PLAYTIME  /  {} {}",
            t.count,
            if t.count == 1 { "SESSION" } else { "SESSIONS" }
        );
        let total = format!(
            "Total   {} open  ·  {} focused",
            sessions::duration(t.open_ms),
            sessions::duration(t.focused_ms)
        );
        let last = format!(
            "Last    {} open  ·  {} focused",
            sessions::duration(t.last_open_ms),
            sessions::duration(t.last_focused_ms)
        );
        let width = self
            .width(&total, Face::Mono, 13.)
            .max(self.width(&last, Face::Mono, 13.))
            .max(300.);
        let x = right - width - 24.;
        let y = bottom - 93.;
        let box_ = FRect::new(x, y, width + 24., 93.);
        fill(c, box_, Color::RGBA(9, 14, 22, 226));
        outline(c, box_, LINE);
        self.text(c, &header, Face::Mono, 12., accent, x + 12., y + 11.);
        self.text(c, &total, Face::Mono, 13., WHITE, x + 12., y + 36.);
        self.text(c, &last, Face::Mono, 13., MUTED, x + 12., y + 60.);
    }

    fn splash(&mut self, c: &mut WindowCanvas, f: &Frame<'_>, seconds: f32, ready: bool) {
        let g = &f.config.games[f.selected];
        let accent = color(g.accent.unwrap_or(f.config.theme.accent));
        let bg = color(f.config.theme.background);
        self.art(
            c,
            f.selected,
            FRect::new(self.w * 0.25, 0., self.w * 0.75, self.h),
            0.85,
            bg,
        );
        self.shade(c, FRect::new(self.w * 0.25, 0., self.w * 0.50, self.h), bg);
        self.header(c, accent, "NIRI / GAME HANDOFF");
        let x = 82.;
        let y = self.h * 0.37;
        let tag = if ready {
            "WINDOW DETECTED"
        } else {
            "NOW LAUNCHING"
        };
        self.text(c, tag, Face::Mono, 14., accent, x, y);
        let title = self.fit(&g.title, Face::Bold, 72., self.w * 0.7);
        self.text(c, &title, Face::Bold, 72., WHITE, x - 4., y + 22.);
        let msg = if ready {
            "Switching to game"
        } else {
            "Waiting for the game window"
        };
        self.text(c, msg, Face::Regular, 20., MUTED, x, y + 125.);
        rect(c, x, y + 171., 257., 3., LINE);
        if ready {
            rect(c, x, y + 171., 257., 3., accent);
        } else {
            rect(
                c,
                x + art::activity_phase(seconds) * 187.,
                y + 171.,
                70.,
                3.,
                accent,
            );
        }
        if !ready {
            let back = if f.pad { "B" } else { "Esc" };
            self.footer(c, &[(back, "Back to library")]);
            self.hits
                .push((FRect::new(43., self.h - 60., 193., 50.), Hit::Back));
        }
    }

    fn error(&mut self, c: &mut WindowCanvas, f: &Frame<'_>, message: &str) {
        let accent = color(f.config.theme.accent);
        self.header(c, accent, "NIRI / GAME HANDOFF");
        let y = self.h * 0.32;
        let x = 78.;
        self.text(
            c,
            "HANDOFF INTERRUPTED",
            Face::Mono,
            14.,
            Color::RGB(255, 173, 135),
            x,
            y,
        );
        self.text(
            c,
            "Couldn't complete launch.",
            Face::Bold,
            53.,
            WHITE,
            x - 2.,
            y + 27.,
        );
        for (i, ln) in self
            .wrap(message, Face::Regular, 19., self.w - 2. * x, 4)
            .iter()
            .enumerate()
        {
            self.text(
                c,
                ln,
                Face::Regular,
                19.,
                MUTED,
                x,
                y + 112. + 27. * i as f32,
            );
        }
        let button = FRect::new(x, y + 239., 177., 49.);
        self.play_button(c, button, "LIBRARY", accent);
        self.hits.push((button, Hit::Back));
        self.footer(
            c,
            if f.pad {
                &[("A / B", "Back")]
            } else {
                &[("Enter / Esc", "Back")]
            },
        );
    }

    fn play_button(&mut self, c: &mut WindowCanvas, button: FRect, label: &str, accent: Color) {
        fill(c, button, accent);
        let x = button.x;
        let y = button.y;
        for i in 0..8 {
            rect(
                c,
                x + 16. + i as f32,
                y + 18. + i as f32,
                1.,
                (15 - i * 2) as f32,
                INK,
            );
        }
        self.text(c, label, Face::Bold, 14., INK, x + 38., y + 16.);
    }

    fn target(&self, c: &mut WindowCanvas, x: f32, y: f32, accent: Color) {
        for (dx, dy) in [(-1., -1.), (-1., 1.), (1., -1.), (1., 1.)] {
            let (ox, oy) = (x + dx * 12., y + dy * 12.);
            line(c, ox, oy, ox - dx * 5., oy, accent);
            line(c, ox, oy, ox, oy - dy * 5., accent);
        }
        rect(c, x - 1., y - 1., 2., 2., accent);
    }

    fn footer(&mut self, c: &mut WindowCanvas, hints: &[(&str, &str)]) {
        rect(c, 53., self.h - 57., self.w - 106., 1., LINE);
        let y = self.h - 42.;
        let mut x = 53.;
        for &(key, label) in hints {
            let width = self.width(key, Face::Mono, 11.) + 15.;
            let b = FRect::new(x, y, width, 22.);
            fill(c, b, PANEL);
            outline(c, b, LINE);
            self.text(c, key, Face::Mono, 11., WHITE, x + 7., y + 4.);
            self.text(c, label, Face::Regular, 13., MUTED, x + width + 8., y + 3.);
            x += width + self.width(label, Face::Regular, 13.) + 27.;
        }
        let status = "NIRIPLAY  /  v0.1";
        self.text(
            c,
            status,
            Face::Mono,
            11.,
            DIM,
            self.w - 53. - self.width(status, Face::Mono, 11.),
            y + 5.,
        );
    }

    fn art(&mut self, c: &mut WindowCanvas, index: usize, r: FRect, alpha: f32, bg: Color) {
        if let Some(tex) = self.gallery.get_mut(&index) {
            let ratio = r.w / r.h;
            let w = (art::H as f32 * ratio).min(art::W as f32).max(1.);
            let h = (art::W as f32 / ratio).min(art::H as f32).max(1.);
            let crop = FRect::new((art::W as f32 - w) / 2., (art::H as f32 - h) / 2., w, h);
            tex.set_alpha_mod((alpha * 255.) as u8);
            let _ = c.copy(tex, crop, r);
        } else {
            fill(c, r, bg);
        }
    }

    fn shade(&mut self, c: &mut WindowCanvas, r: FRect, bg: Color) {
        self.gradient.set_color_mod(bg.r, bg.g, bg.b);
        let _ = c.copy(&self.gradient, None, r);
    }

    fn width(&self, text: &str, face: Face, size: f32) -> f32 {
        let font = &self.fonts[face as usize];
        let mut cursor = 0.;
        let mut prev = None;
        for ch in text.chars() {
            if let Some(a) = prev {
                cursor += font.horizontal_kern(a, ch, size).unwrap_or(0.);
            }
            cursor += font.metrics(ch, size).advance_width;
            prev = Some(ch);
        }
        cursor
    }

    #[allow(clippy::too_many_arguments)] // Separate coordinates keep call sites readable.
    fn text(
        &mut self,
        c: &mut WindowCanvas,
        text: &str,
        face: Face,
        size: f32,
        col: Color,
        x: f32,
        y: f32,
    ) {
        if text.is_empty() {
            return;
        }
        let px = (size * self.pixel_ratio).round() as u16;
        let key = (text.to_owned(), face, px);
        use std::collections::hash_map::Entry::{Occupied, Vacant};
        let tex = match self.captions.entry(key) {
            Occupied(slot) => slot.into_mut(),
            Vacant(slot) => {
                let Ok(value) = raster(
                    self.creator,
                    &self.fonts[face as usize],
                    text,
                    f32::from(px),
                ) else {
                    return;
                };
                slot.insert(value)
            }
        };
        tex.texture.set_color_mod(col.r, col.g, col.b);
        let _ = c.copy(
            &tex.texture,
            None,
            FRect::new(
                x - 2. / self.pixel_ratio,
                y + tex.above / self.pixel_ratio,
                tex.width as f32 / self.pixel_ratio,
                tex.height as f32 / self.pixel_ratio,
            ),
        );
    }

    fn fit(&self, text: &str, face: Face, size: f32, width: f32) -> String {
        let mut s: String = text
            .chars()
            .take(240)
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        if self.width(&s, face, size) <= width {
            return s;
        }
        while !s.is_empty() {
            s.pop();
            if self.width(&s, face, size) + self.width("…", face, size) < width {
                return format!("{}…", s.trim_end());
            }
        }
        "…".to_owned()
    }

    fn wrap(&self, text: &str, face: Face, size: f32, width: f32, lines: usize) -> Vec<String> {
        let mut row = String::new();
        let mut result = Vec::new();
        let short: String = text.chars().take(600).collect();
        for word in short.split_whitespace() {
            let candidate = if row.is_empty() {
                word.to_owned()
            } else {
                format!("{row} {word}")
            };
            if self.width(&candidate, face, size) <= width || row.is_empty() {
                row = candidate;
            } else {
                if result.len() + 1 == lines {
                    row = candidate;
                    break;
                }
                result.push(self.fit(&row, face, size, width));
                row = word.to_owned();
            }
        }
        if !row.is_empty() {
            result.push(self.fit(&row, face, size, width));
        }
        result
    }
}

pub fn draw_fade(c: &mut WindowCanvas, target: &mut Texture<'_>, t: f32) -> Result<()> {
    c.set_scale(1., 1.)?;
    c.set_draw_color(Color::RGBA(0, 0, 0, 0));
    c.clear();
    target.set_alpha_mod(((1. - t * t * (3. - 2. * t)) * 255.).round() as u8);
    // Blending onto transparent black yields the premultiplied pixels Wayland expects.
    c.copy(target, None, None)?;
    present(c)
}

pub fn clear_overlay(c: &mut WindowCanvas) -> Result<()> {
    c.set_draw_color(Color::RGBA(0, 0, 0, 0));
    c.clear();
    present(c)
}

fn present(c: &mut WindowCanvas) -> Result<()> {
    anyhow::ensure!(c.present(), "presenting launcher: {}", sdl3::get_error());
    Ok(())
}

fn color(Rgb(r, g, b): Rgb) -> Color {
    Color::RGB(r, g, b)
}

fn texture<'a>(
    creator: &'a TextureCreator<WindowContext>,
    w: u32,
    h: u32,
    data: &[u8],
) -> Result<Texture<'a>> {
    let mut t = creator.create_texture_static(PixelFormat::RGBA32, w, h)?;
    t.update(None, data, w as usize * 4)?;
    t.set_blend_mode(BlendMode::Blend);
    Ok(t)
}

fn raster<'a>(
    creator: &'a TextureCreator<WindowContext>,
    font: &Font,
    label: &str,
    px: f32,
) -> Result<CachedText<'a>> {
    let mut glyphs = Vec::new();
    let mut prev = None;
    let mut x = 2.;
    let mut ymin = 0;
    let mut ymax = 0;
    for ch in label.chars() {
        if let Some(a) = prev {
            x += font.horizontal_kern(a, ch, px).unwrap_or(0.);
        }
        let (m, bitmap) = font.rasterize(ch, px);
        ymin = ymin.min(m.ymin);
        ymax = ymax.max(m.ymin + m.height as i32);
        glyphs.push((x.round() as i32 + m.xmin, m, bitmap));
        x += m.advance_width;
        prev = Some(ch);
    }
    let w = (x.ceil() as usize + 4).max(1);
    let h = ((ymax - ymin) as usize + 2).max(1);
    let mut rgba = vec![255; w * h * 4];
    for alpha in rgba.iter_mut().skip(3).step_by(4) {
        *alpha = 0;
    }
    for (gx, m, bmp) in glyphs {
        let gy = (ymax - m.ymin - m.height as i32) as usize;
        for y in 0..m.height {
            for dx in 0..m.width {
                let xx = gx + dx as i32;
                if (0..w as i32).contains(&xx) {
                    let a = ((gy + y) * w + xx as usize) * 4 + 3;
                    rgba[a] = rgba[a].max(bmp[y * m.width + dx]);
                }
            }
        }
    }
    let t = texture(creator, w as u32, h as u32, &rgba)?;
    let ascent = font.horizontal_line_metrics(px).map_or(px, |m| m.ascent);
    Ok(CachedText {
        texture: t,
        width: w as u32,
        height: h as u32,
        above: ascent - ymax as f32,
    })
}

fn rect(c: &mut WindowCanvas, x: f32, y: f32, w: f32, h: f32, col: Color) {
    fill(c, FRect::new(x, y, w, h), col);
}
fn fill(c: &mut WindowCanvas, r: FRect, col: Color) {
    c.set_draw_color(col);
    let _ = c.fill_rect(r);
}
fn outline(c: &mut WindowCanvas, r: FRect, col: Color) {
    c.set_draw_color(col);
    let _ = c.draw_rect(r);
}
fn line(c: &mut WindowCanvas, x: f32, y: f32, xx: f32, yy: f32, col: Color) {
    c.set_draw_color(col);
    let _ = c.draw_line((x, y), (xx, yy));
}
