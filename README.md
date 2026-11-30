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

## Your game library

Run `./target/release/niriplay` to scan `~/Games` on startup, no config required. An immediate subfolder appears as a game only if it has a regular file named `launch.sh` directly inside it. For example, `~/Games/My Game/launch.sh` counts; `~/Games/My Game/bin/launch.sh` does not. Niriplay uses the folder name as the title and runs the script with the game folder as its working directory. Executable scripts use their shebang; non-executable scripts run with Bash.

To scan another directory, set `games_dir` under `[library]` (relative paths are interpreted relative to the config). Set `discover = false` there for a manual-only library.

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
