use crate::{
    art::{self, Art, ArtJob, Kind},
    config::{Config, Rgb},
    game_menu::{Menu, Page, Telemetry},
    meta::{self, Meta},
    sessions::{self, Summary},
    shape::{self, Image},
};
use anyhow::{Context, Result, anyhow};
use fontdue::{Font, FontSettings};
use sdl3::{
    pixels::{Color, PixelFormat},
    render::{BlendMode, FPoint, FRect, Texture, TextureCreator, WindowCanvas},
    video::WindowContext,
};
use std::{
    collections::{HashMap, HashSet},
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    sync::mpsc::{Receiver, Sender},
};

const WHITE: Color = Color::RGB(239, 245, 252);
const MUTED: Color = Color::RGB(156, 171, 187);
const DIM: Color = Color::RGB(110, 128, 147);
const LINE: Color = Color::RGB(44, 60, 74);
const INK: Color = Color::RGB(8, 18, 23);
const PANEL: Color = Color::RGB(15, 24, 35);
const GLASS: Color = Color::RGBA(8, 12, 26, 182);
const GLASS_EDGE: Color = Color::RGBA(190, 210, 255, 40);

const PAD: f32 = 53.;
const TOP: f32 = 128.;
const BIG: f32 = 260.;
const SMALL: f32 = 148.;
const GAP: f32 = 16.;
const RADIUS: f32 = 16.;
const BAND: f32 = 34.;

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
    /// Fractional library position; whole numbers rest on a game.
    pub focus: f32,
    pub reveal: f32,
    pub pad: bool,
    pub status: &'a Telemetry,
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
    heroes: HashMap<usize, Texture<'a>>,
    logos: HashMap<usize, Texture<'a>>,
    /// Colours taken from real covers, for games without an explicit accent.
    accents: HashMap<usize, Rgb>,
    pending: HashSet<(Kind, usize)>,
    /// Hero and logo files that failed to load; not retried.
    failed: HashSet<(Kind, usize)>,
    jobs: Sender<ArtJob>,
    images: Receiver<Art>,
    gradient: Texture<'a>,
    backdrop: Option<Texture<'a>>,
    meta_jobs: Sender<meta::Request>,
    meta_results: Receiver<(usize, Option<Meta>)>,
    meta: HashMap<usize, Meta>,
    meta_pending: HashSet<usize>,
    user: String,
    hits: Vec<(FRect, Hit)>,
    w: f32,
    h: f32,
    pixel_ratio: f32,
}

impl<'a> Ui<'a> {
    pub fn new(
        creator: &'a TextureCreator<WindowContext>,
        font: Option<&Path>,
        wallpaper: Option<&Path>,
        blur: f32,
    ) -> Result<Self> {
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
        let (meta_jobs, meta_results) = meta::worker();
        let backdrop = wallpaper.and_then(|path| {
            let loaded = art::backdrop(path, blur)
                .and_then(|img| texture(creator, img.width(), img.height(), img.as_raw()));
            match loaded {
                Ok(tex) => Some(tex),
                Err(e) => {
                    eprintln!("niriplay: wallpaper {}: {e:#}", path.display());
                    None
                }
            }
        });
        let user = env::var("USER")
            .ok()
            .filter(|u| !u.is_empty())
            .unwrap_or_else(|| "player".into());
        Ok(Self {
            creator,
            fonts,
            captions: HashMap::new(),
            gallery: HashMap::new(),
            heroes: HashMap::new(),
            logos: HashMap::new(),
            accents: HashMap::new(),
            pending: HashSet::new(),
            failed: HashSet::new(),
            jobs,
            images,
            gradient,
            backdrop,
            meta_jobs,
            meta_results,
            meta: HashMap::new(),
            meta_pending: HashSet::new(),
            user,
            hits: Vec::new(),
            w: 1280.,
            h: 800.,
            pixel_ratio: 1.,
        })
    }

    pub fn supply(&mut self, cfg: &Config, selected: usize, focus: f32) -> Result<bool> {
        const SPAN: usize = 14;
        let left = (focus.floor() as usize).saturating_sub(2);
        let vicinity = |i: usize| i == selected || (left..left.saturating_add(SPAN)).contains(&i);
        let mut changed = false;
        while let Ok(art) = self.images.try_recv() {
            self.pending.remove(&(art.kind, art.index));
            let Some(image) = art.image else {
                self.failed.insert((art.kind, art.index));
                continue;
            };
            let index = art.index;
            let tex = |creator| texture(creator, image.width(), image.height(), image.as_raw());
            match art.kind {
                Kind::Cover if vicinity(index) => {
                    self.gallery.insert(index, tex(self.creator)?);
                    if let Some(accent) = art.accent {
                        self.accents.insert(index, accent);
                    }
                    changed = true;
                }
                Kind::Hero if index == selected => {
                    self.heroes.insert(index, tex(self.creator)?);
                    changed = true;
                }
                Kind::Logo if index == selected => {
                    self.logos.insert(index, tex(self.creator)?);
                    changed = true;
                }
                _ => (),
            }
        }
        self.gallery.retain(|i, _| vicinity(*i));
        self.heroes.retain(|i, _| *i == selected);
        self.logos.retain(|i, _| *i == selected);
        while let Ok((index, found)) = self.meta_results.try_recv() {
            self.meta_pending.remove(&index);
            changed |= found.is_some();
            if let Some(found) = found {
                self.meta.insert(index, found);
            }
        }
        if cfg.games.is_empty() {
            return Ok(changed);
        }
        let mut wanted: Vec<usize> = (left..(left + SPAN).min(cfg.games.len())).collect();
        wanted.sort_by(|a, b| {
            let d = |i: &usize| (*i as f32 - focus).abs();
            d(a).total_cmp(&d(b))
        });
        let chosen = &cfg.games[selected];
        for (kind, path, loaded) in [
            (
                Kind::Hero,
                &chosen.assets.hero,
                self.heroes.contains_key(&selected),
            ),
            (
                Kind::Logo,
                &chosen.assets.logo,
                self.logos.contains_key(&selected),
            ),
        ] {
            if let Some(path) = path
                && !loaded
                && !self.failed.contains(&(kind, selected))
                && self.pending.insert((kind, selected))
            {
                let _ = self.jobs.send(ArtJob {
                    kind,
                    index: selected,
                    accent: cfg.theme.accent,
                    path: Some(path.clone()),
                });
            }
        }
        for index in std::iter::once(selected).chain(wanted) {
            if self.pending.len() >= 8 {
                break;
            }
            if !self.gallery.contains_key(&index) && self.pending.insert((Kind::Cover, index)) {
                let g = &cfg.games[index];
                let _ = self.jobs.send(ArtJob {
                    kind: Kind::Cover,
                    index,
                    accent: g.accent.unwrap_or(cfg.theme.accent),
                    path: g.assets.cover.clone(),
                });
            }
        }
        if !self.meta.contains_key(&selected)
            && !self.meta_pending.contains(&selected)
            && let Some(dir) = cfg.games[selected].cwd.clone().filter(|dir| scannable(dir))
        {
            self.meta_pending.insert(selected);
            let _ = self.meta_jobs.send(meta::Request {
                index: selected,
                dir,
            });
        }
        Ok(changed)
    }

    /// A game's accent: its configured colour, else one taken from its cover.
    fn accent_of(&self, cfg: &Config, index: usize) -> Color {
        let theme = cfg.theme.accent;
        color(
            cfg.games[index]
                .accent
                .or_else(|| self.accents.get(&index).copied())
                .unwrap_or(theme),
        )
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
        let accent = self.accent_of(f.config, f.selected);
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

    fn backdrop(&mut self, c: &mut WindowCanvas) {
        if let Some(tex) = &self.backdrop {
            let q = tex.query();
            let (vw, vh) = (q.width as f32, q.height as f32);
            let ratio = self.w / self.h;
            let crop = if ratio > vw / vh {
                let h = vw / ratio;
                FRect::new(0., (vh - h) / 2., vw, h)
            } else {
                let w = vh * ratio;
                FRect::new((vw - w) / 2., 0., w, vh)
            };
            let _ = c.copy(tex, crop, FRect::new(0., 0., self.w, self.h));
        }
        rect(c, 0., 0., self.w, self.h, Color::RGBA(3, 6, 14, 92));
    }

    fn top_bar(&mut self, c: &mut WindowCanvas, accent: Color, status: &Telemetry) {
        let x = PAD;
        for i in 0..3 {
            let n = i as f32;
            line(c, x + 6. * n, 38., x + 10. + 6. * n, 20., accent);
            line(c, x + 1. + 6. * n, 38., x + 11. + 6. * n, 20., accent);
        }
        self.text(c, "NIRIPLAY", Face::Bold, 18., WHITE, x + 34., 18.);

        let right = self.w - PAD;
        let (cx, cy, r) = (right - 17., 29., 17.);
        shape::fill(
            c,
            FRect::new(cx - r, cy - r, 2. * r, 2. * r),
            shape::all(r),
            accent,
            None,
        );
        let initial = self
            .user
            .chars()
            .next()
            .unwrap_or('P')
            .to_uppercase()
            .to_string();
        let iw = self.width(&initial, Face::Bold, 18.);
        self.text(c, &initial, Face::Bold, 18., INK, cx - iw / 2., cy - 12.);
        let user = self.fit(&self.user.clone(), Face::Regular, 17., 200.);
        let mut at = right - 2. * r - 14. - self.width(&user, Face::Regular, 17.);
        self.text(c, &user, Face::Regular, 17., WHITE, at, cy - 11.);
        at -= 26.;
        let clock = self.width(&status.clock, Face::Bold, 20.);
        at -= clock;
        self.text(c, &status.clock, Face::Bold, 20., WHITE, at, cy - 13.);
        if let Some(battery) = &status.system {
            let w = self.width(battery, Face::Mono, 13.);
            self.text(c, battery, Face::Mono, 13., MUTED, at - 20. - w, cy - 8.);
        }
    }

    fn pill(&mut self, c: &mut WindowCanvas, label: &str, x: f32, y: f32) -> f32 {
        let w = self.width(label, Face::Mono, 11.) + 18.;
        let r = FRect::new(x, y, w, 22.);
        shape::fill(c, r, shape::all(11.), Color::RGBA(255, 255, 255, 26), None);
        shape::stroke(c, r, shape::all(11.), Color::RGBA(255, 255, 255, 70), 1.);
        self.text(c, label, Face::Mono, 11., WHITE, x + 9., y + 4.);
        w
    }

    fn title_row(&mut self, c: &mut WindowCanvas, count: usize, pad: bool) {
        let (prev, next) = if pad { ("LB", "RB") } else { ("PgUp", "PgDn") };
        let y = 66.;
        let mut x = PAD;
        x += self.pill(c, prev, x, y + 17.) + 14.;
        self.text(c, "Games", Face::Bold, 38., WHITE, x, y);
        x += self.width("Games", Face::Bold, 38.) + 14.;
        let n = count.to_string();
        self.text(c, &n, Face::Regular, 18., MUTED, x, y + 15.);
        x += self.width(&n, Face::Regular, 18.) + 16.;
        self.pill(c, next, x, y + 17.);
    }

    fn library(&mut self, c: &mut WindowCanvas, f: &Frame<'_>) {
        let theme = &f.config.theme;
        let global = color(theme.accent);
        self.backdrop(c);
        if f.config.games.get(f.selected).is_none() {
            self.empty_library(c, f);
            return;
        }
        let accent = self.accent_of(f.config, f.selected);
        self.top_bar(c, global, f.status);
        self.title_row(c, f.config.games.len(), f.pad);
        self.carousel(c, f);
        self.selection(c, f, accent);
        self.details(c, f, accent);
        self.footer(
            c,
            if f.pad {
                &[
                    ("D-Pad", "Browse"),
                    ("LB / RB", "Jump"),
                    ("A", "Play"),
                    ("B", "Exit"),
                ]
            } else {
                &[
                    ("Left / Right", "Browse"),
                    ("PgUp / PgDn", "Jump"),
                    ("Enter", "Play"),
                    ("Esc", "Exit"),
                ]
            },
        );
    }

    fn carousel(&mut self, c: &mut WindowCanvas, f: &Frame<'_>) {
        let games = &f.config.games;
        let focus = f.focus.clamp(0., (games.len() - 1) as f32);
        let size = |i: usize| {
            let t = (1. - (i as f32 - focus).abs()).clamp(0., 1.);
            (SMALL + (BIG - SMALL) * t, t)
        };
        let mut lefts = Vec::with_capacity(games.len());
        let mut run = 0.;
        for i in 0..games.len() {
            lefts.push(run);
            run += size(i).0 + GAP;
        }
        let base = focus.floor() as usize;
        let origin = lefts[base] + (focus - base as f32) * (size(base).0 + GAP);
        let first = anchor(focus);
        let mut tiles = Vec::new();
        for (i, left) in lefts.iter().enumerate() {
            let (s, t) = size(i);
            let x = first + left - origin;
            if x + s > -40. && x < self.w + 40. {
                tiles.push((i, FRect::new(x, TOP, s, s), t));
            }
        }
        for &(_, r, t) in &tiles {
            shape::shadow(c, r, RADIUS, 10. + 14. * t, (40. + 60. * t) as u8);
        }
        for (i, r, t) in tiles {
            let game = &games[i];
            let tile_accent = self.accent_of(f.config, i);
            let dim = 0.55 + 0.45 * t;
            if !self.art_round(c, i, r, shape::all(RADIUS), dim) {
                shape::fill(c, r, shape::all(RADIUS), Color::RGBA(18, 26, 40, 230), None);
            }
            let band = (1. - t) * BAND;
            if band > 1. {
                let strip = FRect::new(r.x, r.y + r.h - band, r.w, band);
                shape::fill(c, strip, shape::bottom(RADIUS), tile_accent, None);
                let alpha = ((1. - t * 1.6).clamp(0., 1.) * 255.) as u8;
                if alpha > 8 {
                    let label = self.fit(&game.title, Face::Bold, 15., r.w - 22.);
                    let ink = Color::RGBA(INK.r, INK.g, INK.b, alpha);
                    self.text(c, &label, Face::Bold, 15., ink, r.x + 12., strip.y + 8.);
                }
            }
            if t > 0.04 {
                let a = (t * 235.) as u8;
                shape::stroke(c, r, shape::all(RADIUS), Color::RGBA(255, 255, 255, a), 2.5);
            }
            let l = r.x.max(0.);
            let right = (r.x + r.w).min(self.w);
            if right > l {
                self.hits
                    .push((FRect::new(l, r.y, right - l, r.h), Hit::Card(i)));
            }
        }
    }

    fn selection(&mut self, c: &mut WindowCanvas, f: &Frame<'_>, accent: Color) {
        let g = &f.config.games[f.selected];
        let x = anchor(f.focus) + BIG + GAP + 4. + (1. - f.reveal) * 14.;
        let alpha = (f.reveal * 255.) as u8;
        let fade = |col: Color| Color::RGBA(col.r, col.g, col.b, alpha);
        let title = self.fit(&g.title, Face::Bold, 36., self.w - x - PAD);
        self.text(
            c,
            &title,
            Face::Bold,
            36.,
            fade(WHITE),
            x - 2.,
            TOP + SMALL + 4.,
        );
        let category = g
            .category
            .as_deref()
            .unwrap_or("CUSTOM COMMAND")
            .to_uppercase();
        let category = self.fit(&category, Face::Mono, 13., self.w - x - PAD);
        self.text(
            c,
            &category,
            Face::Mono,
            13.,
            fade(accent),
            x,
            TOP + SMALL + 50.,
        );

        let (chip, chip_w) = if f.pad {
            ("A", 22.)
        } else {
            ("Enter", self.width("Enter", Face::Mono, 11.) + 16.)
        };
        let label_w = self.width("Start", Face::Bold, 16.);
        let button = FRect::new(x, TOP + BIG - 36., 16. + chip_w + 10. + label_w + 22., 36.);
        shape::fill(c, button, shape::all(18.), fade(accent), None);
        let badge = FRect::new(button.x + 9., button.y + 7., chip_w, 22.);
        shape::fill(
            c,
            badge,
            shape::all(11.),
            Color::RGBA(INK.r, INK.g, INK.b, alpha / 5),
            None,
        );
        let chip_label = self.width(chip, Face::Mono, 11.);
        self.text(
            c,
            chip,
            Face::Mono,
            11.,
            fade(INK),
            badge.x + (chip_w - chip_label) / 2.,
            badge.y + 5.,
        );
        self.text(
            c,
            "Start",
            Face::Bold,
            16.,
            fade(INK),
            badge.x + chip_w + 10.,
            button.y + 8.,
        );
        self.hits.push((button, Hit::Play));
    }

    fn details(&mut self, c: &mut WindowCanvas, f: &Frame<'_>, accent: Color) {
        let g = &f.config.games[f.selected];
        let top = TOP + BIG + 30.;
        let height = self.h - 72. - top;
        if height < 180. {
            return;
        }
        let panel = FRect::new(PAD, top, self.w - 2. * PAD, height);
        shape::fill(c, panel, shape::all(22.), GLASS, None);
        shape::stroke(c, panel, shape::all(22.), GLASS_EDGE, 1.);

        let inner_x = PAD + 34.;
        let inner_w = panel.w - 68.;
        let gap = 40.;
        let w1 = inner_w * 0.27;
        let w3 = inner_w * 0.31;
        let w2 = inner_w - w1 - w3 - 2. * gap;
        let (x1, x2, x3) = (inner_x, inner_x + w1 + gap, inner_x + w1 + w2 + 2. * gap);
        let y = top + 22.;
        let now = sessions::now_ms();

        // Playtime
        let totals = f.history.and_then(|h| h.get(g.session_key()));
        self.text(c, "Playtime", Face::Bold, 22., WHITE, x1, y);
        match totals {
            Some(t) => {
                let big = playtime(t.focused_ms);
                self.text(c, &big, Face::Bold, 52., WHITE, x1 - 2., y + 32.);
                let sub = format!(
                    "{} {}  ·  {} open",
                    t.count,
                    if t.count == 1 { "session" } else { "sessions" },
                    sessions::duration(t.open_ms)
                );
                let sub = self.fit(&sub, Face::Regular, 15., w1);
                self.text(c, &sub, Face::Regular, 15., MUTED, x1, y + 98.);
                self.text(c, "Last Played", Face::Bold, 16., MUTED, x1, y + 134.);
                let when = sessions::ago(t.last_ended_unix_ms, now);
                self.text(c, &when, Face::Bold, 28., WHITE, x1, y + 156.);
            }
            None => {
                self.text(c, "New", Face::Bold, 52., WHITE, x1 - 2., y + 32.);
                let sub = if f.history.is_some() {
                    "You haven't played this yet."
                } else {
                    "Loading history…"
                };
                self.text(c, sub, Face::Regular, 15., MUTED, x1, y + 98.);
            }
        }

        // About
        self.text(c, "About", Face::Bold, 22., WHITE, x2, y);
        let lines = (((height - 150.) / 23.).floor() as usize).clamp(2, 6);
        match &g.description {
            Some(desc) => {
                for (i, ln) in self
                    .wrap(desc, Face::Regular, 17., w2, lines)
                    .iter()
                    .enumerate()
                {
                    self.text(
                        c,
                        ln,
                        Face::Regular,
                        17.,
                        WHITE,
                        x2,
                        y + 40. + i as f32 * 24.,
                    );
                }
            }
            None => {
                let msg = "No description yet. Add `description` to this game's config entry.";
                for (i, ln) in self.wrap(msg, Face::Regular, 16., w2, 3).iter().enumerate() {
                    self.text(c, ln, Face::Regular, 16., DIM, x2, y + 40. + i as f32 * 23.);
                }
            }
        }
        let mut chip_x = x2;
        let tags = g.category.as_deref().unwrap_or("");
        for tag in tags
            .split('/')
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .take(4)
        {
            let label = self.fit(&tag.to_uppercase(), Face::Mono, 12., w2 - 24.);
            let cw = self.width(&label, Face::Mono, 12.) + 24.;
            if chip_x + cw > x2 + w2 {
                break;
            }
            let chip = FRect::new(chip_x, top + height - 52., cw, 28.);
            shape::fill(c, chip, shape::all(14.), color_a(accent, 36), None);
            shape::stroke(c, chip, shape::all(14.), color_a(accent, 150), 1.);
            self.text(
                c,
                &label,
                Face::Mono,
                12.,
                accent,
                chip_x + 12.,
                chip.y + 7.,
            );
            chip_x += cw + 10.;
        }

        // Details
        self.text(c, "Details", Face::Bold, 22., WHITE, x3, y);
        let size = match (
            self.meta.get(&f.selected),
            self.meta_pending.contains(&f.selected),
        ) {
            (Some(m), _) => {
                format!(
                    "{}{}",
                    if m.complete { "" } else { "> " },
                    meta::size(m.bytes)
                )
            }
            (None, true) => "Calculating…".to_owned(),
            (None, false) => "—".to_owned(),
        };
        let modified = self
            .meta
            .get(&f.selected)
            .and_then(|m| m.modified)
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or_else(
                || "—".to_owned(),
                |d| sessions::ago(d.as_millis() as u64, now),
            );
        let location = g.cwd.as_ref().map_or_else(
            || "—".to_owned(),
            |p| match (env::var_os("HOME"), p.to_str()) {
                (Some(home), Some(s)) => match s.strip_prefix(home.to_string_lossy().as_ref()) {
                    Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("~{rest}"),
                    _ => s.to_owned(),
                },
                _ => p.to_string_lossy().into_owned(),
            },
        );
        let program = g.command.first().map_or_else(String::new, |c| {
            let name = Path::new(c)
                .file_name()
                .map_or_else(|| c.to_string_lossy(), |n| n.to_string_lossy());
            match g.command.len() - 1 {
                0 => name.into_owned(),
                1 => format!("{name} +1 arg"),
                n => format!("{name} +{n} args"),
            }
        });
        let handoff = match (&g.window.app_id, &g.window.title_contains) {
            (Some(id), _) => format!("app_id {id}"),
            (None, Some(t)) => format!("title ~ {t}"),
            _ => "Automatic".to_owned(),
        };
        let position = format!("{:02} of {:02}", f.selected + 1, f.config.games.len());
        let rows = [
            ("SIZE", size),
            ("MODIFIED", modified),
            ("LOCATION", location),
            ("COMMAND", program),
            ("HANDOFF", handoff),
            ("LIBRARY", position),
        ];
        let room = (((height - 70.) / 28.).floor() as usize).min(rows.len());
        for (i, (label, value)) in rows.iter().take(room).enumerate() {
            let ry = y + 40. + i as f32 * 28.;
            self.text(c, label, Face::Mono, 11., DIM, x3, ry + 4.);
            let value = self.fit(value, Face::Regular, 15., w3 - 92.);
            self.text(c, &value, Face::Regular, 15., WHITE, x3 + 92., ry);
        }
    }

    fn empty_library(&mut self, c: &mut WindowCanvas, f: &Frame<'_>) {
        let global = color(f.config.theme.accent);
        self.header(c, global, "NIRI / GAME LIBRARY");
        let x = PAD;
        let w = self.w - 2. * x;
        let hy = 88.;
        let panel = FRect::new(x, hy, w, self.h - 341. + 176.);
        shape::fill(c, panel, shape::all(22.), GLASS, None);
        shape::stroke(c, panel, shape::all(22.), GLASS_EDGE, 1.);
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
    }

    fn splash(&mut self, c: &mut WindowCanvas, f: &Frame<'_>, seconds: f32, ready: bool) {
        let g = &f.config.games[f.selected];
        let accent = self.accent_of(f.config, f.selected);
        let bg = color(f.config.theme.background);
        if let Some(hero) = self.heroes.get_mut(&f.selected) {
            let crop = center_crop(hero, self.w / self.h);
            hero.set_alpha_mod(230);
            let _ = c.copy(hero, crop, FRect::new(0., 0., self.w, self.h));
            self.shade(c, FRect::new(0., 0., self.w * 0.62, self.h), bg);
        } else {
            self.art(
                c,
                f.selected,
                FRect::new(self.w * 0.25, 0., self.w * 0.75, self.h),
                0.85,
                bg,
            );
            self.shade(c, FRect::new(self.w * 0.25, 0., self.w * 0.50, self.h), bg);
        }
        self.header(c, accent, "NIRI / GAME HANDOFF");
        let x = 82.;
        let y = self.h * 0.37;
        let tag = if ready {
            "WINDOW DETECTED"
        } else {
            "NOW LAUNCHING"
        };
        self.text(c, tag, Face::Mono, 14., accent, x, y);
        if let Some(logo) = self.logos.get(&f.selected) {
            let q = logo.query();
            let scale = (self.w * 0.45 / q.width as f32).min(120. / q.height as f32);
            let r = FRect::new(
                x - 4.,
                y + 18.,
                q.width as f32 * scale,
                q.height as f32 * scale,
            );
            let _ = c.copy(logo, None, r);
        } else {
            let title = self.fit(&g.title, Face::Bold, 72., self.w * 0.7);
            self.text(c, &title, Face::Bold, 72., WHITE, x - 4., y + 22.);
        }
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
            let crop = center_crop(tex, r.w / r.h);
            tex.set_alpha_mod((alpha * 255.) as u8);
            let _ = c.copy(tex, crop, r);
        } else {
            fill(c, r, bg);
        }
    }

    fn art_round(
        &mut self,
        c: &mut WindowCanvas,
        index: usize,
        r: FRect,
        radii: shape::Radii,
        dim: f32,
    ) -> bool {
        let Some(tex) = self.gallery.get_mut(&index) else {
            return false;
        };
        let crop = center_crop(tex, r.w / r.h);
        tex.set_alpha_mod(255);
        let v = (dim.clamp(0., 1.) * 255.) as u8;
        shape::fill(
            c,
            r,
            radii,
            Color::RGB(v, v, v),
            Some(Image { texture: tex, crop }),
        );
        true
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
        tex.texture.set_alpha_mod(col.a);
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

/// Left edge of the selected tile; the first game sits flush with the margin
/// and later ones leave room to peek at the previous tile.
fn anchor(focus: f32) -> f32 {
    PAD + focus.clamp(0., 1.) * (SMALL + GAP)
}

/// The largest centered part of `tex` with the given aspect ratio, in texels.
fn center_crop(tex: &Texture<'_>, ratio: f32) -> FRect {
    let q = tex.query();
    let (tw, th) = (q.width as f32, q.height as f32);
    let (w, h) = if tw / th > ratio {
        (th * ratio, th)
    } else {
        (tw, tw / ratio)
    };
    FRect::new((tw - w) / 2., (th - h) / 2., w, h)
}

fn color_a(c: Color, a: u8) -> Color {
    Color::RGBA(c.r, c.g, c.b, a)
}

/// Folders worth measuring: never a whole home directory or the root.
fn scannable(dir: &Path) -> bool {
    let home = env::var_os("HOME").map(PathBuf::from);
    dir.components().count() > 2 && home.as_deref() != Some(dir)
}

fn playtime(ms: u64) -> String {
    let minutes = ms / 60_000;
    match minutes {
        0 if ms == 0 => "0 min".to_owned(),
        0 => "<1 min".to_owned(),
        1..=59 => format!("{minutes} min"),
        _ if minutes >= 6000 => format!("{:.0} hrs", minutes as f64 / 60.),
        _ => format!("{:.1} hrs", minutes as f64 / 60.),
    }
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
