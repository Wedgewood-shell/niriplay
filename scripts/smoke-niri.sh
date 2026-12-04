#!/usr/bin/env bash
# Run the real launcher in an isolated, nested niri session. No live config edits.
set -euo pipefail
cd -- "$(dirname -- "$0")/.."

for cmd in niri Xvfb xdotool jq grim; do
    command -v "$cmd" >/dev/null || { echo "Missing test tool: $cmd" >&2; exit 1; }
done
bin=$(realpath "${1:-target/release/niriplay}")
[[ -x "$bin" ]] || { echo 'Run cargo build --release --locked first.' >&2; exit 1; }

work=$(mktemp -d /tmp/niriplay-smoke.XXXXXX)
echo "Logs and screenshots: $work"
cleanup() {
    local pid
    for pid in ${app:-} ${distraction:-} ${compositor:-} ${xvfb:-}; do kill "$pid" 2>/dev/null || true; done
    wait || true
}
trap cleanup EXIT

export XDG_RUNTIME_DIR="$work" XDG_STATE_HOME="$work/state"
unset WAYLAND_DISPLAY WAYLAND_SOCKET NIRI_SOCKET
Xvfb -displayfd 3 -screen 0 1600x1000x24 -nolisten tcp 3>"$work/display" >"$work/xvfb.log" 2>&1 &
xvfb=$!
for _ in {1..100}; do [[ -s "$work/display" ]] && break; sleep .05; done
export DISPLAY=:$(<"$work/display")
printf 'hotkey-overlay {\n    skip-at-startup\n}\noutput "winit" {\n    scale 1.25\n}\nlayout {\n    background-color "#ff00ff"\n}\nwindow-rule {\n    match title="^X11-smoke$"\n    open-fullscreen true\n}\n' >"$work/niri.kdl"
niri -c "$work/niri.kdl" >"$work/niri.log" 2>&1 &
compositor=$!
for _ in {1..100}; do
    sockets=("$work"/niri.*.sock)
    [[ -S "${sockets[0]}" ]] && break
    sleep .05
done
export NIRI_SOCKET=${sockets[0]}
export WAYLAND_DISPLAY
WAYLAND_DISPLAY=$(find "$work" -maxdepth 1 -type s -name 'wayland-*' -printf '%f\n' -quit)
window=$(xdotool search --onlyvisible --name 'niri' | head -1)
xdotool windowfocus "$window"

wait_layer() {
    local state=$1
    for _ in {1..50}; do
        if niri msg -j layers | jq -e --arg state "$state" \
            'any(.[]; .namespace == "niriplay" and .keyboard_interactivity == $state)' >/dev/null; then
            return 0
        fi
        sleep .05
    done
    echo "Niriplay layer did not enter state: $state" >&2
    return 1
}

wait_app() {
    for _ in {1..100}; do
        if ! kill -0 "$app" 2>/dev/null; then
            wait "$app"
            unset app
            return
        fi
        sleep .05
    done
    echo 'Niriplay did not exit' >&2
    return 1
}

wait_game() {
    local title=$1
    for _ in {1..100}; do
        if niri msg -j layers | jq -e 'any(.[]; .namespace == "niriplay" and .layer == "Top" and .keyboard_interactivity == "None")' >/dev/null &&
            niri msg -j focused-window | jq -e --arg title "$title" '.title == $title and .is_focused' >/dev/null; then
            kill -0 "$app" # The library is already drawn behind the fullscreen window.
            return 0
        fi
        sleep .05
    done
    echo "Niriplay did not hand off to $title" >&2
    niri msg -j windows >&2
    niri msg -j layers >&2
    return 1
}

"$bin" --demo >"$work/demo.log" 2>&1 & app=$!
wait_layer Exclusive
sleep .5
grim "$work/library.png"
xdotool key Right
sleep .22
xdotool key Return
sleep .25
niri msg -j windows | jq -e 'length == 0' >/dev/null
wait_layer Exclusive
grim "$work/splash.png"
wait_game 'Night Circuit'
grim "$work/game.png"
if command -v ffmpeg >/dev/null && command -v python3 >/dev/null; then
    # Sample a corner of the nested output across the close at 120 Hz. It
    # must change from game to library without exposing the magenta desktop.
    ffmpeg -v error -f x11grab -framerate 120 -draw_mouse 0 -video_size 8x8 -i "$DISPLAY+12,12" \
        -t 1 -pix_fmt rgb24 -c:v rawvideo -threads 1 -f rawvideo "$work/return.rgb" &
    capture=$!
    sleep .4
    xdotool key Escape
    wait "$capture"
    python3 - "$work/return.rgb" <<'PY'
import sys
from pathlib import Path

data = Path(sys.argv[1]).read_bytes()
frames = [tuple(data[i:i + 3]) for i in range(0, len(data), 8 * 8 * 3)]
assert len(frames) >= 60, len(frames)
assert (10, 26, 34) in frames and (9, 14, 22) in frames, set(frames)
assert not any(r > 180 and g < 70 and b > 180 for r, g, b in frames), 'Desktop flashed during return'
PY
    echo 'Passed: no desktop frame sampled between the fullscreen game and library.'
else
    xdotool key Escape
fi
wait_layer Exclusive
# Press Play again without navigating: the same entry should still be selected.
sleep .55
xdotool key Return
wait_game 'Night Circuit'
xdotool key Escape
wait_layer Exclusive
sleep .55
xdotool key Escape
wait_app
"$bin" --sessions | jq -e 'length == 0' >/dev/null # Demo playtime never pollutes history.

"$bin" --demo-game Focus-smoke >"$work/distraction.log" 2>&1 & distraction=$!
focus_window_id=''
for _ in {1..80}; do
    focus_window_id=$(niri msg -j windows | jq -r '.[] | select(.title == "Focus-smoke") | .id')
    [[ -n "$focus_window_id" ]] && break
    sleep .05
done
[[ -n "$focus_window_id" ]]

# The correct app ID and title must match even when the spawned PID does not.
export NIRIPLAY_SMOKE_BINARY="$bin"
printf '%s\n' '[library]' 'discover = false' '[splash]' 'fade_ms = 1400' 'timeout_secs = 4' '[[games]]' \
    'id = "explicit-smoke"' 'title = "Explicit matcher"' \
    'command = ["sh", "-c", "\"$NIRIPLAY_SMOKE_BINARY\" --demo-game Explicit-smoke >/dev/null 2>&1 &"]' \
    '[games.window]' 'app_id = "niriplay"' 'title_contains = "explicit-smoke"' >"$work/explicit.toml"
"$bin" --config "$work/explicit.toml" >"$work/explicit.log" 2>&1 & app=$!
wait_layer Exclusive
sleep .55
xdotool key Return
wait_layer None
sleep .65
grim "$work/fade.png"
wait_game 'Explicit-smoke'
game_id=$(niri msg -j focused-window | jq -er 'select(.title == "Explicit-smoke" and .is_focused) | .id')
niri msg action focus-window --id "$focus_window_id"
niri msg -j focused-window | jq -e '.title == "Focus-smoke"' >/dev/null
sleep .6
niri msg action focus-window --id "$game_id"
sleep .35
xdotool key Escape

for _ in {1..50}; do
    "$bin" --sessions >"$work/history.json"
    if jq -e 'length == 1' "$work/history.json" >/dev/null; then break; fi
    sleep .05
done
jq -e 'length == 1 and (.[0] | .game_id == "explicit-smoke" and .focused_ms >= 250 and (.open_ms - .focused_ms) >= 450 and (.interrupted | not))' "$work/history.json" >/dev/null
wait_layer Exclusive
sleep .55
grim "$work/playtime.png"
xdotool key Escape
wait_app
niri msg action focus-window --id "$focus_window_id"
xdotool key Escape

printf '%s\n' '[library]' 'discover = false' '[splash]' 'timeout_secs = 1' '[[games]]' 'title = "No window"' 'command = ["true"]' >"$work/timeout.toml"
"$bin" --config "$work/timeout.toml" >"$work/timeout.log" 2>&1 & app=$!
wait_layer Exclusive
sleep .55
xdotool key Return
sleep 1.5
wait_layer Exclusive
grim "$work/timeout.png"
xdotool key Escape
sleep .08
kill -0 "$app" # First Esc closes the error, not the library.
xdotool key Escape
wait_app

"$bin" --sessions | jq -e 'length == 1' >/dev/null # Timed-out launches aren't sessions.
if command -v xwayland-satellite >/dev/null; then
    x11_display=''
    for _ in {1..80}; do
        x11_display=$(grep -oE 'listening on X11 socket: :[0-9]+' "$work/niri.log" | awk 'NR == 1 {print $NF}' || true)
        [[ -n "$x11_display" ]] && break
        sleep .05
    done
    [[ -n "$x11_display" ]] || { echo 'Nested niri did not start XWayland' >&2; exit 1; }
    printf '%s\n' '[library]' 'discover = false' '[splash]' 'timeout_secs = 4' '[[games]]' \
        'title = "Fullscreen X11 smoke"' \
        'command = ["sh", "-c", "SDL_VIDEO_DRIVER=x11 \"$NIRIPLAY_SMOKE_BINARY\" --demo-game X11-smoke &"]' \
        >"$work/x11.toml"
    DISPLAY="$x11_display" "$bin" --config "$work/x11.toml" >"$work/x11.log" 2>&1 & app=$!
    wait_layer Exclusive
    sleep .55
    xdotool key Return
    wait_game 'X11-smoke'
    bridge_pid=$(niri msg -j focused-window | jq -er 'select(.title == "X11-smoke" and .is_focused) | .pid')
    [[ $(readlink "/proc/$bridge_pid/exe") == */xwayland-satellite ]]
    # Stock niri does not expose this fork's exclusive window state.
    niri msg -j focused-window | jq -e '(has("is_exclusive") | not) or .is_exclusive' >/dev/null
    niri msg action close-window
    for _ in {1..50}; do
        "$bin" --sessions >"$work/x11-history.json"
        if jq -e 'any(.[]; .game_id == "Fullscreen X11 smoke" and (.interrupted | not))' "$work/x11-history.json" >/dev/null; then break; fi
        sleep .05
    done
    jq -e 'any(.[]; .game_id == "Fullscreen X11 smoke" and (.interrupted | not))' "$work/x11-history.json" >/dev/null
    wait_layer Exclusive
    sleep .55
    xdotool key Escape
    wait_app
    echo 'Passed: fullscreen XWayland handoff, playtime, and return to library.'
else
    echo 'Skipped XWayland regression: xwayland-satellite not installed.'
fi

if command -v cc >/dev/null && command -v pkg-config >/dev/null && pkg-config --exists sdl3; then
    cc -Wall -Wextra -shared -fPIC $(pkg-config --cflags sdl3) scripts/smoke-pad.c -ldl -o "$work/pad.so"
    mkfifo "$work/pad"
    exec 8<>"$work/pad"
    printf '%s\n' '[library]' 'discover = false' '[[games]]' \
        'title = "Menu smoke"' \
        'command = ["sh", "-c", "exec env -u NIRIPLAY_SMOKE_PAD -u LD_PRELOAD \"$NIRIPLAY_SMOKE_BINARY\" --demo-game Menu-smoke"]' \
        >"$work/menu.toml"
    NIRIPLAY_SMOKE_PAD="$work/pad" LD_PRELOAD="$work/pad.so" "$bin" --config "$work/menu.toml" >"$work/menu.log" 2>&1 & app=$!
    wait_layer Exclusive
    sleep .55
    xdotool key Return
    wait_game 'Menu-smoke'
    printf g >&8
    wait_layer Exclusive
    grim "$work/menu.png"
    printf g >&8
    wait_game 'Menu-smoke'
    printf gra >&8 # Open, choose Exit, then show confirmation.
    wait_layer Exclusive
    sleep .3
    niri msg -j windows | jq -e 'any(.[]; .title == "Menu-smoke")' >/dev/null
    grim "$work/menu-confirm.png"
    printf ra >&8 # Explicit confirmation, not the initial default of Cancel.
    for _ in {1..70}; do
        if niri msg -j windows | jq -e 'all(.[]; .title != "Menu-smoke")' >/dev/null; then break; fi
        sleep .05
    done
    niri msg -j windows | jq -e 'all(.[]; .title != "Menu-smoke")' >/dev/null
    wait_layer Exclusive
    sleep .35
    "$bin" --sessions | jq -e 'any(.[]; .game_id == "Menu smoke" and (.interrupted | not))' >/dev/null
    xdotool key Escape
    wait_app
    exec 8>&-
    echo 'Passed: SDL Guide menu, resume, confirmed exit, and return to library.'
fi

echo 'Passed: launch, fade, timeout recovery, playtime, and returning with selection preserved.'
