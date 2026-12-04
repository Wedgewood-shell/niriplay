use crate::assets::{self, Assets};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Deserializer};
use std::{
    collections::HashSet,
    env,
    ffi::OsString,
    fs, io,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(try_from = "String")]
pub struct Rgb(pub u8, pub u8, pub u8);

impl TryFrom<String> for Rgb {
    type Error = &'static str;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        if s.len() != 7 || !s.starts_with('#') || !s[1..].bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("expected a color like #65f5cb");
        }
        let n = u32::from_str_radix(&s[1..], 16).map_err(|_| "invalid hex color")?;
        Ok(Self((n >> 16) as u8, (n >> 8) as u8, n as u8))
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub theme: Theme,
    pub splash: Splash,
    pub library: Library,
    pub games: Vec<Game>,
}

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Library {
    discover: bool,
    games_dir: Option<PathBuf>,
}

impl Default for Library {
    fn default() -> Self {
        Self {
            discover: true,
            games_dir: None,
        }
    }
}

impl Config {
    pub fn add_discovered_games(&mut self) -> Result<()> {
        if !self.library.discover {
            return Ok(());
        }
        let default_dir = env::var_os("HOME")
            .filter(|home| !home.is_empty())
            .map(|home| PathBuf::from(home).join("Games"));
        let Some(root) = self.library.games_dir.as_ref().or(default_dir.as_ref()) else {
            return Ok(());
        };
        let root = std::path::absolute(root)?;
        let mut discovered = match scan_games(&root) {
            Ok(games) => games,
            Err(e) if e.kind() == io::ErrorKind::NotFound && self.library.games_dir.is_none() => {
                return Ok(());
            }
            Err(e) => return Err(e).with_context(|| format!("scanning {}", root.display())),
        };
        // Manual entries keep their configured order and can override a discovered title.
        let manual = self
            .games
            .iter()
            .flat_map(|game| [game.title.as_str(), game.session_key()])
            .collect::<HashSet<_>>();
        discovered.retain(|game| !manual.contains(game.session_key()));
        self.games.extend(discovered);
        Ok(())
    }
}

fn scan_games(root: &Path) -> io::Result<Vec<Game>> {
    let mut games = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let cwd = entry.path();
        let script = cwd.join("launch.sh");
        let meta = match fs::symlink_metadata(&script) {
            Ok(meta) if meta.is_file() => meta,
            Ok(_) => continue,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => {
                eprintln!("niriplay: skipping {}: {error}", script.display());
                continue;
            }
        };
        let name = entry.file_name();
        let title = name
            .to_str()
            .map_or_else(|| format!("{name:?}"), str::to_owned);
        let command = if meta.permissions().mode() & 0o111 != 0 {
            vec![script.into_os_string()]
        } else {
            vec!["bash".into(), script.into_os_string()]
        };
        // The folder name is the stable key, so a sidecar can retitle the
        // game without orphaning its playtime history.
        let mut game = Game {
            id: Some(title.clone()),
            title,
            command,
            cwd: Some(cwd),
            category: None,
            description: None,
            artwork: None,
            accent: None,
            window: WindowMatch::default(),
            assets: Assets::default(),
        };
        assets::apply_sidecar(&mut game, true);
        assets::discover_assets(&mut game);
        game.category.get_or_insert_with(|| "Local game".into());
        games.push(game);
    }
    games.sort_by_cached_key(|game| (game.title.to_lowercase(), game.title.clone()));
    Ok(games)
}

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Theme {
    pub background: Rgb,
    pub accent: Rgb,
    pub font: Option<PathBuf>,
    /// Image (PNG, JPEG or WebP) drawn behind the library.
    pub wallpaper: Option<PathBuf>,
    /// Gaussian blur for the wallpaper, in pixels of a 1080p-high screen.
    pub wallpaper_blur: f32,
}
impl Default for Theme {
    fn default() -> Self {
        Self {
            background: Rgb(9, 14, 22),
            accent: Rgb(101, 245, 203),
            font: None,
            wallpaper: None,
            wallpaper_blur: 0.,
        }
    }
}

#[derive(Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Splash {
    pub min_ms: u64,
    pub fade_ms: u64,
    pub timeout_secs: u64,
}
impl Default for Splash {
    fn default() -> Self {
        Self {
            min_ms: 240,
            fade_ms: 220,
            timeout_secs: 45,
        }
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Game {
    pub id: Option<String>,
    pub title: String,
    #[serde(deserialize_with = "command_args")]
    pub command: Vec<OsString>,
    pub category: Option<String>,
    pub description: Option<String>,
    pub accent: Option<Rgb>,
    pub cwd: Option<PathBuf>,
    #[serde(default)]
    pub window: WindowMatch,
    /// Legacy spelling of `assets.cover`.
    pub artwork: Option<PathBuf>,
    #[serde(default)]
    pub assets: Assets,
}

fn command_args<'de, D: Deserializer<'de>>(de: D) -> std::result::Result<Vec<OsString>, D::Error> {
    Vec::<String>::deserialize(de).map(|args| args.into_iter().map(OsString::from).collect())
}

impl Game {
    pub fn session_key(&self) -> &str {
        self.id.as_deref().unwrap_or(&self.title)
    }
}

#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowMatch {
    pub app_id: Option<String>,
    pub title_contains: Option<String>,
}

pub fn default_path() -> PathBuf {
    env::var_os("XDG_CONFIG_HOME")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|p| PathBuf::from(p).join(".config")))
        .unwrap_or_else(|| PathBuf::from(".config"))
        .join("niriplay/config.toml")
}

pub fn load(path: &Path, allow_missing: bool) -> Result<Config> {
    let data = match fs::read_to_string(path) {
        Ok(data) => data,
        Err(e) if allow_missing && e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Config::default());
        }
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    parse(&data, path).with_context(|| format!("invalid config: {}", path.display()))
}

fn parse(data: &str, path: &Path) -> Result<Config> {
    let mut cfg: Config = toml::from_str(data)?;
    let splash = &cfg.splash;
    ensure!(
        (1..=600).contains(&splash.timeout_secs),
        "timeout_secs must be 1–600"
    );
    ensure!(
        splash.min_ms <= 5000 && splash.fade_ms <= 2000,
        "min_ms must be 0–5000 and fade_ms 0–2000"
    );
    let base = env::current_dir()?.join(path.parent().unwrap_or(Path::new("")));
    let resolve = |p: &mut Option<PathBuf>| {
        if let Some(p) = p {
            *p = base.join(&*p);
        }
    };
    resolve(&mut cfg.theme.font);
    resolve(&mut cfg.theme.wallpaper);
    ensure!(
        (0. ..=100.).contains(&cfg.theme.wallpaper_blur),
        "wallpaper_blur must be 0–100"
    );
    ensure!(
        cfg.library
            .games_dir
            .as_ref()
            .is_none_or(|path| !path.as_os_str().is_empty()),
        "games_dir cannot be empty"
    );
    resolve(&mut cfg.library.games_dir);
    let mut keys = HashSet::new();
    for (i, g) in cfg.games.iter_mut().enumerate() {
        let n = i + 1;
        ensure!(
            !g.title.trim().is_empty() && !g.title.contains('\0'),
            "game #{n}: title cannot be blank or contain NUL bytes"
        );
        ensure!(
            !g.session_key().trim().is_empty() && !g.session_key().contains('\0'),
            "game #{n}: id cannot be blank or contain NUL bytes"
        );
        ensure!(
            keys.insert(g.session_key().to_owned()),
            "game #{n}: duplicate session id {:?}; set a unique id for this entry",
            g.session_key()
        );
        ensure!(
            g.command
                .first()
                .and_then(|s| s.to_str())
                .is_some_and(|s| !s.trim().is_empty()),
            "game #{n}: command must contain an executable"
        );
        ensure!(
            g.command.iter().all(|s| !s.as_encoded_bytes().contains(&0)),
            "game #{n}: command cannot contain NUL bytes"
        );
        ensure!(
            [&g.window.app_id, &g.window.title_contains]
                .into_iter()
                .flatten()
                .all(|s| !s.trim().is_empty()),
            "game #{n}: window match fields cannot be blank"
        );
        resolve(&mut g.artwork);
        resolve(&mut g.assets.cover);
        resolve(&mut g.assets.hero);
        resolve(&mut g.assets.logo);
        if g.assets.cover.is_none() {
            g.assets.cover = g.artwork.take();
        }
        resolve(&mut g.cwd);
        if Path::new(&g.command[0]).is_relative() && g.command[0].as_encoded_bytes().contains(&b'/')
        {
            let root = g.cwd.as_ref().unwrap_or(&base);
            g.command[0] = root.join(&g.command[0]).into_os_string();
        }
        assets::apply_sidecar(g, false);
        assets::discover_assets(g);
    }
    Ok(cfg)
}

pub fn demo() -> Result<Config> {
    let exe = env::current_exe()?.into_os_string();
    let entries = [
        (
            "Orbital Drift",
            "ARCADE  /  SPACE",
            "Skim the edge of a dying star in this Niriplay demo.",
            Rgb(101, 245, 203),
        ),
        (
            "Night Circuit",
            "RACING  /  ARCADE",
            "One last run under the floodlights.",
            Rgb(166, 120, 255),
        ),
        (
            "Emberline",
            "ACTION  /  ADVENTURE",
            "Follow a trail of sparks into the unknown.",
            Rgb(255, 139, 91),
        ),
        (
            "Blue Depths",
            "EXPLORATION",
            "Dive below the surface and see what lies beneath.",
            Rgb(87, 163, 255),
        ),
        (
            "Sunfall",
            "STRATEGY",
            "Outlast the final light.",
            Rgb(246, 210, 101),
        ),
    ];
    let games = entries
        .into_iter()
        .map(|(title, category, description, accent)| Game {
            id: None,
            title: title.into(),
            command: vec![exe.clone(), "--demo-game".into(), title.into()],
            category: Some(category.into()),
            description: Some(description.into()),
            artwork: None,
            accent: Some(accent),
            cwd: None,
            window: WindowMatch::default(),
            assets: Assets::default(),
        })
        .collect();
    Ok(Config {
        games,
        ..Config::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_paths_without_shell_expansion() {
        let cfg = parse(
            r#"
            [[games]]
            title = "Game"
            command = ["./start", "a b", "$(pwd)"]
            cwd = "games/foo"
            artwork = "images/foo.webp"
        "#,
            Path::new("/tmp/library/config.toml"),
        )
        .unwrap();
        let g = &cfg.games[0];
        assert_eq!(
            g.command,
            ["/tmp/library/games/foo/./start", "a b", "$(pwd)"]
        );
        assert_eq!(
            g.assets.cover.as_deref(),
            Some(Path::new("/tmp/library/images/foo.webp"))
        );
    }

    #[test]
    fn scans_only_direct_launch_files_and_keeps_manual_games() -> Result<()> {
        use std::os::unix::fs::symlink;
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        let temp =
            env::temp_dir().join(format!("niriplay-discovery-{}-{stamp}", std::process::id()));
        let root = temp.join("mounted-games");
        let shortcut = temp.join("Games");
        for folder in [
            "alpha & beta",
            "Duplicate",
            "Zulu",
            "nested/game",
            "not a script/launch.sh",
            "linked script",
        ] {
            fs::create_dir_all(root.join(folder))?;
        }
        for folder in ["alpha & beta", "Duplicate", "Zulu", "nested/game"] {
            fs::write(
                root.join(folder).join("launch.sh"),
                "#!/bin/sh\nprintf '%s\\n' \"$PWD\"\n",
            )?;
        }
        fs::set_permissions(
            root.join("Zulu/launch.sh"),
            fs::Permissions::from_mode(0o700),
        )?;
        fs::set_permissions(
            root.join("alpha & beta/launch.sh"),
            fs::Permissions::from_mode(0o600),
        )?;
        symlink(
            root.join("nested/game/launch.sh"),
            root.join("linked script/launch.sh"),
        )?;
        symlink(root.join("Zulu"), root.join("linked folder"))?;
        symlink(&root, &shortcut)?;
        fs::write(root.join("launch.sh"), "exit 99")?;
        let path = temp.join("config.toml");
        let mut cfg = parse(
            r#"
            [library]
            games_dir = "Games"
            [[games]]
            title = "Manual"
            command = ["true"]
            [[games]]
            title = "Duplicate"
            command = ["false"]
        "#,
            &path,
        )?;
        cfg.add_discovered_games()?;
        let titles: Vec<_> = cfg.games.iter().map(|game| game.title.as_str()).collect();
        assert_eq!(titles, ["Manual", "Duplicate", "alpha & beta", "Zulu"]);
        assert_eq!(cfg.games[1].command, ["false"]);
        for game in &cfg.games[2..] {
            let folder = shortcut.join(&game.title);
            assert_eq!(game.cwd.as_deref(), Some(folder.as_path()));
            assert_eq!(
                game.command.last().unwrap(),
                &folder.join("launch.sh").into_os_string()
            );
            let output = std::process::Command::new(&game.command[0])
                .args(&game.command[1..])
                .current_dir(game.cwd.as_ref().unwrap())
                .output()?;
            assert!(output.status.success());
            assert_eq!(
                String::from_utf8(output.stdout)?.trim_end(),
                root.join(&game.title).to_str().unwrap()
            );
        }
        fs::remove_dir_all(temp)?;
        Ok(())
    }

    #[test]
    fn invalid_entries_are_rejected() {
        for s in [
            "[theme]\naccent = '#ああ'",
            "[splash]\ntimeout_secs = 0",
            "[[games]]\ntitle='a'\ncommand=[]",
            "[splash]\nfad_ms=0",
        ] {
            assert!(parse(s, Path::new("config.toml")).is_err(), "accepted {s}");
        }
    }
}
