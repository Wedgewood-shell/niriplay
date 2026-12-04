# Niriplay

Niriplay is a controller-first, full-screen game launcher for [niri](https://github.com/niri-wm/niri). It discovers local games in `~/Games` and also runs commands you add in TOML. Niriplay shows the selected game's splash while it starts, then fades over the actual game window as niri hands it focus.

![The Niriplay big-screen game library](docs/library.webp)

## Try it

Build on Linux with Rust 1.88+, `pkg-config`, SDL **3.4+** (with Wayland and OpenGL or OpenGL ES support), and the Wayland client development library. For the default fonts, install fontconfig and a sans/monospace font. On Arch, the relevant packages are `sdl3 wayland pkgconf fontconfig ttf-dejavu`.

From inside your niri session:

```sh
cargo build --release --locked
./target/release/niriplay --demo
```

Select a demo tile and press **Enter**. The demo waits briefly, opens a real fullscreen window, and lets you try the handoff without installing a game. **Esc** closes the demo window and returns to the library.

### Arch Linux package

On Arch, `scripts/package-arch.sh` builds a pacman package from the working tree (uncommitted changes included, ignored files like `target/` excluded). It needs `makepkg`, `pacman`, and a rustup or pacman Rust toolchain on `PATH`. It installs the binary to `/usr/bin/niriplay`, a desktop entry to `/usr/share/applications/niriplay.desktop` so app launchers list it, and the README, example config, and screenshots to `/usr/share/doc/niriplay/`.

```sh
scripts/package-arch.sh            # writes dist/niriplay-<ver>-<rel>-x86_64.pkg.tar.zst
scripts/package-arch.sh --install  # builds, then runs sudo pacman -U
scripts/package-arch.sh --clean    # removes build/ and dist/
```

To remove it later, run `sudo pacman -R niriplay`. The package depends on `sdl3`, `wayland`, `fontconfig`, and `ttf-dejavu`. The PKGBUILD lives in `packaging/arch/PKGBUILD`; the script fills in `pkgver` from `Cargo.toml`.

## Your game library

Run `./target/release/niriplay` to scan `~/Games` on startup, no config required. An immediate subfolder appears as a game only if it has a regular file named `launch.sh` directly inside it. For example, `~/Games/My Game/launch.sh` counts; `~/Games/My Game/bin/launch.sh` does not. Niriplay uses the folder name as the title and runs the script with the game folder as its working directory. Executable scripts use their shebang; non-executable scripts run with Bash.

To scan another directory, set `games_dir` under `[library]` (relative paths are interpreted relative to the config). Set `discover = false` there for a manual-only library.

### Artwork and per-game metadata

A game folder can describe itself. Put image files named by convention next to `launch.sh`, and optionally a `niriplay.toml` sidecar:

```text
~/Games/My Game/
├── launch.sh
├── niriplay.toml     # optional metadata
├── cover.png         # carousel tile (centered square crop; PNG/JPEG/WebP)
├── hero.jpg          # wide background for the launch splash
└── logo.png          # transparent title image for the launch splash
```

```toml
# ~/Games/My Game/niriplay.toml — every field is optional
title = "My Game: Director's Cut"   # discovered games only; playtime stays under the folder name
category = "Action / Adventure"
description = "Explore at your own pace."
accent = "#ffbe76"                  # default: the dominant colour of cover.*

[assets]                            # only to override the file names above
hero = "shots/title.png"

[window]                            # same as [games.window]
app_id = "com.example.MyGame"
```

Assets are looked for in the game folder, then its `art/` subfolder, then `$XDG_DATA_HOME/niriplay/art/<id>/` (handy for manual entries that have no folder of their own). The vocabulary matches SteamGridDB, so a downloaded grid, hero, or logo can be renamed and dropped in. Values in the main config always win over the sidecar, and the sidecar wins over discovery. Relative paths in a sidecar start at the game folder. A malformed sidecar is reported and ignored.

Resized thumbnails are cached in `$XDG_CACHE_HOME/niriplay/thumbs/` (keyed by path, size, and modification time) and pruned after 60 days unused, so the cache is always safe to delete. Niriplay never writes into game folders. The `artwork` key on `[[games]]` still works and means `assets.cover`.

### Manual entries

Copy [`niriplay.example.toml`](niriplay.example.toml) to `${XDG_CONFIG_HOME:-$HOME/.config}/niriplay/config.toml`, or keep your config anywhere and pass `--config /path/to/library.toml`. Manual entries display first, followed by discovered games in alphabetical order. A manual entry with the same title or session key as a discovered game replaces that tile—use this to set artwork or a window matcher:

```toml
[[games]]
id = "my-game" # Optional stable key for session history
title = "My Game"
command = ["/opt/my-game/start", "--fullscreen"]
category = "Adventure"
description = "Explore at your own pace."
artwork = "art/my-game.webp"
accent = "#ffbe76"

# Optional: use selectors for wrappers that hand launch off to another process.
# [games.window]
# app_id = "com.example.MyGame"
# title_contains = "My Game"
```

`title` and `command` are required. `command` is an argument array, not a shell string: arguments are passed verbatim. Use `['sh', '-c', '…']` only if you want shell behavior. Optional `cwd`, `artwork` (PNG/JPEG/WebP), and `theme.font` paths are relative to the config file. An executable path containing `/` is relative to `cwd` if set, otherwise to the config file. Bare executable names are looked up on `PATH`.

Set `theme.wallpaper` to a PNG, JPEG, or WebP image to draw it, slightly dimmed, behind the library, and `theme.wallpaper_blur` (0–100, default 0) to blur it, which also helps the panel text stand out. The image is cropped to fill the screen and processed once at startup, so it costs nothing while the launcher is idle. If it can't be read, Niriplay logs a warning and uses the plain background.

The library's lower panel shows the selected game's playtime and last-played time (from local session history), its description and category tags, and details such as folder size, last modified time, location, command, and window match. Folder size is measured in the background for the game's `cwd` and is skipped for your home directory.

Customize the global background, accent, font, and splash minimum time, fade time, or timeout in the config. Missing artwork falls back to built-in illustrations. Set `fade_ms = 0` to disable the handoff animation. Use `niriplay --check --config /path/to/library.toml` to validate the file and count library entries without opening the launcher.

To bind Niriplay in niri, install with `cargo install --path . --locked` and add a binding to your existing `binds` block, using the absolute installed path if needed:

```kdl
Mod+G { spawn "niriplay"; }
```

## Controls

| Action | Keyboard | Controller |
|---|---|---|
| Browse | Arrow keys | D-pad or left stick |
| Jump five entries | Page Up / Page Down | LB / RB |
| Play | Enter / Space | A / Start |
| Back / exit | Esc | B |

Mouse wheel browses; click a tile to select it, and click it again or press **Play Now** to launch. Back during a launch dismisses the splash; it does **not** kill the command. Niriplay returns to the same tile when the game window closes. Press Back in the library to quit Niriplay.

## In-game overlay

Press the controller's **Home / Guide** button while an Niriplay-launched game is focused. The overlay shows the local time and the system and controller battery levels when available. Use the D-pad or left stick to choose an action, **A** to select, and **B** or **Home** to go back. The overlay does not pause the game.

**Exit game** asks for confirmation, then requests a normal close of the game window through niri and returns to the library when it closes. If a game opens its own quit prompt, hide the overlay to answer it. Niriplay does not force-kill the game or its launcher. The Home button must be available to SDL; system bindings or another controller tool may intercept it.

## Session tracking

For games started through Niriplay, a lightweight background tracker keeps listening to niri while the launcher is hidden. It measures **open time** from the matched game window appearing until it closes, and **focused time** only while niri reports that window focused. Switching to another window pauses the focused timer, not the open timer.

The library shows the selected game's session count, lifetime totals, and last recorded session. Records are written when the window closes, before the library reopens. If niri disconnects, the record is saved with `interrupted: true`; killing the tracker itself can lose the unfinished session. Demo launches, games started outside Niriplay, and commands that never match a window aren't recorded.

History stays local in `${XDG_STATE_HOME:-$HOME/.local/state}/niriplay/sessions/`. Run `niriplay --sessions` to print it as JSON, newest first, or remove individual records to delete them. Set an optional unique `id` on each game to keep its history attached across title changes. If omitted, the title is the key; to rename a game and retain history recorded without an `id`, set `id` to its former title.

## How handoff works

![The splash remains visible while a game starts](docs/splash.webp)

- Niriplay draws a Wayland layer-shell overlay on niri's active output. Its native SDL renderer caches text and nearby artwork, prepares artwork off the UI thread, and skips rendering when the library is idle.
- Game commands receive `NIRI_EXCLUSIVE=1`. On niri builds that advertise `is_exclusive`, Niriplay also requests fullscreen and exclusive input for the matched window over IPC so XWayland games get the same launch behavior. A compatible shell can use that state to disable fullscreen edge reveal.
- Niriplay subscribes directly to `$NIRI_SOCKET` before starting the command. It ignores existing window IDs and looks for a new window owned by the launched process, one of its descendants, or its process group. For XWayland games, it checks the real X11 window owner on `$DISPLAY` rather than treating `xwayland-satellite` as the game. It does not assume that any new fullscreen window belongs to the launch.
- If a wrapper delegates to a separate service (such as an already-running Steam client), or the X11 window cannot be identified unambiguously, set `[games.window]` to the game's exact app ID, a title substring, or both. Inspect the actual values with `niri msg windows`.
- On match, Niriplay releases input, asks niri to focus the window, and fades its splash over it. The library stays rendered behind a focused fullscreen game on the same output, so it can appear without a desktop flash. With a windowed game, the launcher remains transparent and does not take input until the game closes. A window being mapped doesn’t necessarily mean the game is finished loading internally. Existing windows are ignored, and a window opened on another output will not have the splash above it. A timeout or command failure leaves the library available.

## Verification

```sh
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
scripts/smoke-niri.sh
```

The smoke test needs `niri`, `Xvfb`, `xdotool`, `jq`, and `grim`. It exercises the real launcher and IPC in a temporary nested niri session, without changing your desktop config. It checks keyboard navigation, PID and detached-command matching, the handoff, timeout recovery, and open versus focused duration after switching windows. It also checks that quitting returns to the same selected tile. With `ffmpeg` and Python installed, it samples the nested display at 120 Hz to check for exposed desktop frames during the fullscreen return. If `xwayland-satellite` is installed, it verifies handoff, playtime, and return for a fullscreen X11 game without a manual matcher. With `cc` and the SDL development headers, it also injects SDL controller events to check opening and hiding the in-game overlay, confirming exit, and returning to the library. It saves screenshots of the library, splash, fade, playtime panel, and overlay.
