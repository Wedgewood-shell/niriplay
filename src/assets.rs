//! Per-game metadata and artwork that live beside the game, not in the config.
//!
//! A game folder may hold a `niriplay.toml` sidecar and image files named by
//! convention (`cover`, `hero`, `logo`). Anything set in the main config wins.

use crate::config::{Game, Rgb, WindowMatch};
use serde::Deserialize;
use std::{
    env, fs, io,
    path::{Path, PathBuf},
};

pub const SIDECAR: &str = "niriplay.toml";
const EXTENSIONS: [&str; 4] = ["png", "jpg", "jpeg", "webp"];

/// Image paths for one game. All are optional; missing ones fall back to
/// convention-named files and then to generated art.
#[derive(Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Assets {
    /// Tile art, shown as a centered square crop.
    pub cover: Option<PathBuf>,
    /// Wide background for the launch splash.
    pub hero: Option<PathBuf>,
    /// Transparent title image for the launch splash.
    pub logo: Option<PathBuf>,
}

impl Assets {
    fn slots(&mut self) -> [(&mut Option<PathBuf>, &'static str); 3] {
        [
            (&mut self.cover, "cover"),
            (&mut self.hero, "hero"),
            (&mut self.logo, "logo"),
        ]
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Sidecar {
    title: Option<String>,
    category: Option<String>,
    description: Option<String>,
    accent: Option<Rgb>,
    assets: Assets,
    window: WindowMatch,
}

fn fill<T>(slot: &mut Option<T>, value: Option<T>) {
    if slot.is_none() {
        *slot = value;
    }
}

/// Reads `<cwd>/niriplay.toml`, filling only what the game has not set.
/// With `take_title` (discovered games) the sidecar may also rename the game.
/// A broken sidecar is reported and skipped so one bad file can't stop startup.
pub fn apply_sidecar(game: &mut Game, take_title: bool) {
    let Some(dir) = game.cwd.clone() else {
        return;
    };
    let path = dir.join(SIDECAR);
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return,
        Err(e) => {
            eprintln!("niriplay: skipping {}: {e}", path.display());
            return;
        }
    };
    let sidecar: Sidecar = match toml::from_str(&text) {
        Ok(sidecar) => sidecar,
        Err(e) => {
            eprintln!("niriplay: skipping {}: {e}", path.display());
            return;
        }
    };
    if take_title
        && let Some(title) = sidecar
            .title
            .filter(|t| !t.trim().is_empty() && !t.contains('\0'))
    {
        game.title = title;
    }
    fill(&mut game.category, sidecar.category);
    fill(&mut game.description, sidecar.description);
    fill(&mut game.accent, sidecar.accent);
    fill(&mut game.window.app_id, sidecar.window.app_id);
    fill(
        &mut game.window.title_contains,
        sidecar.window.title_contains,
    );
    let relative = |p: Option<PathBuf>| p.map(|p| dir.join(p));
    fill(&mut game.assets.cover, relative(sidecar.assets.cover));
    fill(&mut game.assets.hero, relative(sidecar.assets.hero));
    fill(&mut game.assets.logo, relative(sidecar.assets.logo));
}

/// Fills unset assets from `cover.*`, `hero.*` and `logo.*` in the game
/// folder, its `art/` subfolder, then `$XDG_DATA_HOME/niriplay/art/<id>/`.
pub fn discover_assets(game: &mut Game) {
    let mut dirs = Vec::new();
    if let Some(cwd) = &game.cwd {
        dirs.push(cwd.clone());
        dirs.push(cwd.join("art"));
    }
    dirs.extend(data_dir(game.session_key()));
    for (slot, name) in game.assets.slots() {
        if slot.is_none() {
            *slot = find(&dirs, name);
        }
    }
}

fn find(dirs: &[PathBuf], name: &str) -> Option<PathBuf> {
    dirs.iter()
        .flat_map(|dir| {
            EXTENSIONS
                .iter()
                .map(move |ext| dir.join(format!("{name}.{ext}")))
        })
        .find(|path| path.is_file())
}

fn data_dir(key: &str) -> Option<PathBuf> {
    if matches!(key, "" | "." | "..") {
        return None;
    }
    let base = env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| env::var_os("HOME").map(|h| Path::new(&h).join(".local/share")))?;
    Some(
        base.join("niriplay/art")
            .join(key.replace(['/', '\0'], "_")),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Game;

    fn game(cwd: &Path) -> Game {
        Game {
            id: Some("g".into()),
            title: "Folder".into(),
            command: vec!["true".into()],
            category: None,
            description: None,
            artwork: None,
            accent: None,
            cwd: Some(cwd.to_owned()),
            window: WindowMatch::default(),
            assets: Assets::default(),
        }
    }

    #[test]
    fn sidecar_fills_gaps_and_config_wins() {
        let dir = env::temp_dir().join(format!("niriplay-sidecar-{}", std::process::id()));
        fs::create_dir_all(dir.join("art")).unwrap();
        fs::write(
            dir.join(SIDECAR),
            "title='Pretty'\ncategory='RPG'\ndescription='From sidecar'\n\
             [assets]\nhero='shots/h.png'\n",
        )
        .unwrap();
        fs::write(dir.join("cover.webp"), b"x").unwrap();
        fs::write(dir.join("art/logo.png"), b"x").unwrap();

        let mut found = game(&dir);
        found.description = Some("From config".into());
        apply_sidecar(&mut found, true);
        discover_assets(&mut found);
        assert_eq!(found.title, "Pretty");
        assert_eq!(found.category.as_deref(), Some("RPG"));
        assert_eq!(found.description.as_deref(), Some("From config"));
        assert_eq!(found.assets.hero, Some(dir.join("shots/h.png")));
        assert_eq!(found.assets.cover, Some(dir.join("cover.webp")));
        assert_eq!(found.assets.logo, Some(dir.join("art/logo.png")));

        let mut manual = game(&dir);
        apply_sidecar(&mut manual, false);
        assert_eq!(manual.title, "Folder");

        fs::write(dir.join(SIDECAR), "title = [").unwrap();
        let mut broken = game(&dir);
        apply_sidecar(&mut broken, true);
        assert_eq!(broken.title, "Folder");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn data_dir_rejects_traversal() {
        assert!(data_dir("..").is_none());
        let p = data_dir("a/b").unwrap();
        assert!(p.ends_with("niriplay/art/a_b"));
    }
}
