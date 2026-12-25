#!/usr/bin/env bash
# Regression test for the Linux/X11 glass window and its window actions,
# run under its own Xvfb (1600x1200) with xfwm4 managing the windows
# (compositor off) and picom v10+ as the real compositor:
#
#  1. Real backdrop blur (scripts/lemrinux-picom.conf): over a sharp red/blue
#     checkerboard the glass window must show averaged, tinted colour inside
#     (not solid dark and not unblurred sharp tiles), with blur clipped to the
#     rounded corners. Maximised keeps blur with square corners; full screen
#     is solid with no blur; Liquid Glass off / 0% / 100% turn blur off
#     (solid or clear glass), matching the Windows DWM/Acrylic states.
#  2. After moving/resizing the frameless window, the buttons were dead and
#     hover no longer worked. On X11 the window manager takes the mouse
#     release after _NET_WM_MOVERESIZE (winit #2999), leaving Slint's mouse
#     grab stuck on the header/resize TouchArea. The fix drops that grab.
#
# Run: bash scripts/x11-wm-click-test.sh [target/debug/Lemrinux]
# Needs picom v10+ (LEMRINUX_PICOM=/path/to/picom overrides), libX11,
# libXcomposite and libXext headers.
# Screenshots and logs go to $SHOT_DIR (default: .smoke).
set -Eeuo pipefail

SELF_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
ROOT=$(cd "$SELF_DIR/.." && pwd)
cd "$ROOT"
SHOT_DIR="${SHOT_DIR:-$ROOT/.smoke}"
case "$SHOT_DIR" in
  /*) ;;
  *) SHOT_DIR="$ROOT/$SHOT_DIR" ;;
esac
mkdir -p "$SHOT_DIR"

# Always run on a private Xvfb screen: the test clicks and moves windows.
if [ "${LEMRINUX_WM_TEST_INNER:-0}" != 1 ]; then
  command -v xvfb-run >/dev/null || { echo "missing tool: xvfb-run" >&2; exit 1; }
  # Force 1x scaling on Xvfb so click coordinates match layout pixels.
  export SHOT_DIR LIBGL_ALWAYS_SOFTWARE=1 WINIT_X11_SCALE_FACTOR=1 LEMRINUX_WM_TEST_INNER=1
  exec xvfb-run -a -s "-screen 0 1600x1200x24 +extension GLX +extension Composite" \
    bash "$SELF_DIR/$(basename "${BASH_SOURCE[0]}")" "$@"
fi

APP_BIN="${1:-target/debug/Lemrinux}"
case "$APP_BIN" in
  /*) ;;
  *) APP_BIN="$ROOT/$APP_BIN" ;;
esac
[ -x "$APP_BIN" ] || { echo "missing app binary: $APP_BIN" >&2; exit 1; }

FIXTURE="$ROOT/apps/desktop/tests/fixtures/android/synthetic-h264-360x640.scrcpy"
[ -f "$FIXTURE" ] || { echo "missing fixture: $FIXTURE" >&2; exit 1; }

CC_BIN="${CC:-gcc}"
command -v "$CC_BIN" >/dev/null || { echo "missing tool: $CC_BIN (needed for the test backdrop)" >&2; exit 1; }
for tool in xfwm4 xdotool xwininfo xprop import convert awk; do
  command -v "$tool" >/dev/null || { echo "missing tool: $tool" >&2; exit 1; }
done

PICOM="${LEMRINUX_PICOM:-}"
if [ -z "$PICOM" ]; then
  if command -v picom >/dev/null 2>&1; then
    PICOM=$(command -v picom)
  elif [ -x "$HOME/.local/bin/picom" ]; then
    PICOM="$HOME/.local/bin/picom"
  else
    echo "missing tool: picom v10+ (sudo apt install picom, or set LEMRINUX_PICOM)" >&2
    exit 1
  fi
fi
[ -x "$PICOM" ] || { echo "picom is not executable: $PICOM" >&2; exit 1; }
# grep reads all of --help and discards it: grep -q plus pipefail can report
# picom's SIGPIPE on the closed pipe as an unsupported picom.
if ! "$PICOM" --help 2>&1 | grep -- '--blur-method' >/dev/null; then
  echo "picom at $PICOM is too old (need v10+ for dual_kawase --blur-method)" >&2
  exit 1
fi

RUN="$SHOT_DIR/wmrun"
rm -rf "$RUN"
mkdir -p "$RUN/data" "$RUN/config"
"${CC:-gcc}" -O2 -o "$RUN/overlay-grab" "$SELF_DIR/x11-overlay-grab.c" -lX11 -lXcomposite \
  || { echo "could not build overlay screenshot helper (need libX11 and libXcomposite headers)" >&2; exit 1; }
"${CC:-gcc}" -O2 -o "$RUN/shape-poke" "$SELF_DIR/x11-shape-poke.c" -lX11 -lXext \
  || { echo "could not build shape-poke helper (need libX11 and libXext headers)" >&2; exit 1; }
export XDG_DATA_HOME="$RUN/data"
export XDG_CONFIG_HOME="$RUN/config"
export LEMRINUX_PREFS="$RUN/prefs.json"
export LEMRINUX_ANDROID_FIXTURE="$FIXTURE"
export LEMRINUX_INPUT_LOG=1
printf '%s\n' '{"platform":"android","rememberPlatform":true,"lang":"en","theme":"dark"}' > "$LEMRINUX_PREFS"
LOG="$XDG_DATA_HOME/Lemrinux-Next/logs/lemrinux-next-v25.log"

SCREEN_W=1600
SCREEN_H=1200
APP_PID=""
WM_PID=""
BACK_PID=""
PICOM_PID=""
WID=""
WID_HEX=""
GX=""; GY=""; GW=""; GH=""
ROOT_HEX=$(xwininfo -root 2>/dev/null | sed -n 's/.*Window id: \(0x[0-9a-fA-F]*\).*/\1/p' | head -n 1 || true)

# Capture the composited screen (picom's overlay window), not the stale root
# window.  Raw captures stay in PPM; saved screenshots become PNG.
capture_raw() { "$RUN/overlay-grab" "$1" 2>/dev/null || true; }
# Under Xvfb/llvmpipe, picom v10's new backend keeps a snapshot of the window
# pixmap until the pixmap is rebound (shape/geometry change); damage alone
# does not re-upload it.  Poke the WM frame's shape so overlay captures show
# the current frame.  The assertions still test real compositor blur/tint.
capture_fresh_raw() {
  local frame=""
  if [ -n "${WID_HEX:-}" ] && xwininfo -id "$WID_HEX" >/dev/null 2>&1; then
    frame=$(xwininfo -id "$WID_HEX" -tree 2>/dev/null \
      | sed -n 's/.*Parent window id: \(0x[0-9a-fA-F]*\).*/\1/p' | head -n 1)
    if [ -z "$frame" ] || [ "$frame" = "$ROOT_HEX" ]; then frame="$WID_HEX"; fi
    "$RUN/shape-poke" "$frame" 60 >/dev/null 2>&1 || true
    sleep 0.5
  fi
  capture_raw "$1"
}
capture_png() {
  local out="$1" raw="$SHOT_DIR/.capture.$$.ppm"
  if [ -x "$RUN/overlay-grab" ]; then
    capture_fresh_raw "$raw"
  else
    import -window root "$raw" 2>/dev/null || return 1
  fi
  convert "$raw" "$out" 2>/dev/null || cp "$raw" "$out"
  rm -f "$raw"
}

cleanup() {
  local rc=$?
  set +e
  if [ -n "${APP_PID:-}" ] && kill -0 "$APP_PID" 2>/dev/null; then
    kill "$APP_PID" 2>/dev/null
    for _ in $(seq 1 20); do kill -0 "$APP_PID" 2>/dev/null || break; sleep 0.1; done
    kill -9 "$APP_PID" 2>/dev/null
  fi
  if [ -n "${PICOM_PID:-}" ] && kill -0 "$PICOM_PID" 2>/dev/null; then
    kill "$PICOM_PID" 2>/dev/null
    for _ in $(seq 1 20); do kill -0 "$PICOM_PID" 2>/dev/null || break; sleep 0.1; done
    kill -9 "$PICOM_PID" 2>/dev/null
  fi
  if [ -n "${BACK_PID:-}" ] && kill -0 "$BACK_PID" 2>/dev/null; then
    kill "$BACK_PID" 2>/dev/null
  fi
  if [ -n "${WM_PID:-}" ] && kill -0 "$WM_PID" 2>/dev/null; then
    kill "$WM_PID" 2>/dev/null
    for _ in $(seq 1 20); do kill -0 "$WM_PID" 2>/dev/null || break; sleep 0.1; done
    kill -9 "$WM_PID" 2>/dev/null
  fi
  if [ -n "${LOG:-}" ] && [ -f "$LOG" ]; then
    cp "$LOG" "$SHOT_DIR/wm-app.log" 2>/dev/null
  fi
  if [ "$rc" -ne 0 ]; then
    echo "--- window manager test failed (exit $rc) ---" >&2
    xwininfo -root -tree > "$SHOT_DIR/wm-tree.log" 2>&1 || true
    xprop -root _NET_ACTIVE_WINDOW _NET_WORKAREA _NET_SUPPORTING_WM_CHECK > "$SHOT_DIR/wm-root.log" 2>&1 || true
    if [ -n "${WID_HEX:-}" ]; then
      xwininfo -id "$WID_HEX" > "$SHOT_DIR/wm-window.log" 2>&1 || true
      xprop -id "$WID_HEX" _LEMRINUX_BLUR _KDE_NET_WM_BLUR_BEHIND_REGION > "$SHOT_DIR/wm-blur.log" 2>&1 || true
    fi
    if [ -n "${LOG:-}" ] && [ -f "$LOG" ]; then
      echo "--- input events and picture ---" >&2
      grep -E 'input:|video: first picture|crash:' "$LOG" 2>/dev/null | tail -n 80 >&2 || true
      echo "--- app log tail ---" >&2
      tail -n 60 "$LOG" >&2 || true
    fi
    echo "--- app stdout tail ---" >&2
    tail -n 30 "$SHOT_DIR/wm-stdout.log" 2>/dev/null >&2 || true
    echo "--- xfwm4 log tail ---" >&2
    tail -n 30 "$SHOT_DIR/wm-xfwm4.log" 2>/dev/null >&2 || true
    echo "--- picom log tail ---" >&2
    tail -n 30 "$SHOT_DIR/wm-picom.log" 2>/dev/null >&2 || true
  fi
}
trap cleanup EXIT

fail() { echo "FAIL: $*" >&2; exit 1; }

near() { # got want tolerance
  awk -v a="$1" -v b="$2" -v tol="$3" 'BEGIN { d = a - b; if (d < 0) d = -d; exit !(d <= tol) }'
}

geo_read() {
  local info
  info=$(xwininfo -id "$WID_HEX" 2>/dev/null) || fail "window $WID_HEX is gone"
  GX=$(printf '%s\n' "$info" | awk -F: '/Absolute upper-left X:/ {gsub(/[ \t]/, "", $2); print $2; exit}')
  GY=$(printf '%s\n' "$info" | awk -F: '/Absolute upper-left Y:/ {gsub(/[ \t]/, "", $2); print $2; exit}')
  GW=$(printf '%s\n' "$info" | awk -F: '/^[ \t]*Width:/ {gsub(/[ \t]/, "", $2); print $2; exit}')
  GH=$(printf '%s\n' "$info" | awk -F: '/^[ \t]*Height:/ {gsub(/[ \t]/, "", $2); print $2; exit}')
  [ -n "$GX" ] && [ -n "$GY" ] && [ -n "$GW" ] && [ -n "$GH" ] || fail "cannot parse xwininfo geometry"
}

settings_events() {
  if [ -f "$LOG" ]; then grep -c "input: settings-toggled" "$LOG" 2>/dev/null || true; else echo 0; fi
}

action_count() {
  if [ -f "$LOG" ]; then grep -c "input: window-action $1" "$LOG" 2>/dev/null || true; else echo 0; fi
}

wait_action_above() { # action previous_count timeout_tenths
  local name="$1" prev="$2" tries="${3:-100}" c
  for _ in $(seq 1 "$tries"); do
    c=$(action_count "$name"); c=${c:-0}
    [ "$c" -gt "$prev" ] && return 0
    sleep 0.1
  done
  return 1
}

find_window() {
  # Prefer the candidate whose _NET_WM_PID is the app's own pid (xfwm4's
  # frame window can carry the same title too).
  local cand hex pid
  for cand in $(xdotool search --onlyvisible --name '^Lemrinux$' 2>/dev/null || true); do
    hex=$(printf '0x%x' "$cand")
    pid=$(xprop -id "$hex" _NET_WM_PID 2>/dev/null | awk '{print $NF}' || true)
    if [ -z "$WID" ]; then WID="$cand"; WID_HEX="$hex"; fi
    if [ "${pid:-}" = "$APP_PID" ]; then WID="$cand"; WID_HEX="$hex"; return 0; fi
  done
  [ -n "$WID" ]
}

wait_settings() { # previous event count, expected open state ("true"/"false")
  local prev="$1" want="$2" c last
  for _ in $(seq 1 80); do
    c=$(settings_events)
    c=${c:-0}
    if [ "$c" -gt "$prev" ]; then
      last=$(grep "input: settings-toggled" "$LOG" | tail -n 1)
      case "$last" in
        *"input: settings-toggled $want"*) return 0 ;;
        *) echo "unexpected Settings event: $last" >&2; return 1 ;;
      esac
    fi
    sleep 0.1
  done
  return 1
}

toggle_settings() { # expected open state after the click
  local want="$1" prev attempt
  for attempt in 1 2; do
    geo_read
    prev=$(settings_events)
    prev=${prev:-0}
    echo "click Settings (want open=$want) on window ${GW}x${GH}+${GX}+${GY}"
    xdotool mousemove --sync "$((GX + GW - 122))" "$((GY + 31))"
    sleep 0.3
    xdotool click 1
    if wait_settings "$prev" "$want"; then
      sleep 1.5
      geo_read
      return 0
    fi
    if [ "$attempt" = 1 ]; then
      # A slow software-rendered frame or a WM pointer grab can swallow one
      # click; a dead button (the bug tested below) fails both attempts.
      echo "Settings click missed once; retrying"
      sleep 0.5
    fi
  done
  fail "Settings click did not toggle to open=$want (dead button or lost click)"
}

blur_prop() {
  xprop -id "$WID_HEX" _LEMRINUX_BLUR 2>/dev/null | sed -n 's/.*= *//p' | head -n 1 || true
}

wait_blur() { # expected _LEMRINUX_BLUR value
  local want="$1" v
  for _ in $(seq 1 60); do
    kill -0 "$PICOM_PID" 2>/dev/null || fail "picom exited during the test"
    v=$(blur_prop)
    [ "$v" = "$want" ] && return 0
    sleep 0.1
  done
  fail "_LEMRINUX_BLUR is '${v:-missing}', want $want"
}

pixel_rgb() { # image x y -> "r g b"
  convert "$1" -format "%[fx:int(255*p{$2,$3}.r)] %[fx:int(255*p{$2,$3}.g)] %[fx:int(255*p{$2,$3}.b)]" info:
}

assert_backdrop_pixel() { # label image x y: the sharp red/blue test backdrop
  local label="$1" img="$2" x="$3" y="$4" r g b
  read -r r g b <<<"$(pixel_rgb "$img" "$x" "$y")"
  awk -v r="$r" -v g="$g" -v b="$b" 'BEGIN {
    sharp = (g >= 44 && g <= 52) &&
      ((r >= 247 && b >= 40 && b <= 60) || (b >= 247 && r >= 24 && r <= 44));
    exit !sharp;
  }' || fail "$label pixel at ($x,$y) is rgb($r,$g,$b), not the sharp #ff3030/#2030ff backdrop"
}

region_stats() { # image x y w h -> "mean_r mean_g mean_b std_r std_b"
  local img="$1" x="$2" y="$3" w="$4" h="$5"
  convert "$img" -crop "${w}x${h}+${x}+${y}" +repage \
    -format '%[fx:mean.r*255] %[fx:mean.g*255] %[fx:mean.b*255] %[fx:standard_deviation.r*255] %[fx:standard_deviation.b*255]' info:
}

assert_sharp_backdrop() { # label image x y w h: raw checkerboard (not blurred)
  local label="$1" img="$2" x="$3" y="$4" w="$5" h="$6" mr mg mb sr sb
  read -r mr mg mb sr sb <<<"$(region_stats "$img" "$x" "$y" "$w" "$h")"
  echo "$label: mean rgb=($mr,$mg,$mb) std r=$sr b=$sb (sharp backdrop)"
  awk -v sr="$sr" -v sb="$sb" 'BEGIN { exit !(sr > 50 && sb > 45) }' \
    || fail "$label is not the sharp checkerboard (std r=$sr b=$sb)"
}

assert_glass_blur() { # label image x y w h: blurred checkerboard under dark glass
  local label="$1" img="$2" x="$3" y="$4" w="$5" h="$6" mr mg mb sr sb
  read -r mr mg mb sr sb <<<"$(region_stats "$img" "$x" "$y" "$w" "$h")"
  echo "$label: mean rgb=($mr,$mg,$mb) std r=$sr b=$sb (blurred glass)"
  awk -v mr="$mr" -v mg="$mg" -v mb="$mb" -v sr="$sr" -v sb="$sb" 'BEGIN {
    # ImageMagick reports standard deviation as nan for a flat crop.
    if (sr != sr) sr = 0;
    if (sb != sb) sb = 0;
    # Red and blue checkers average to purple through the dark tint; low
    # channel variance proves the 8px tiles were really blurred.
    ok = (mr > 45 && mg > 25 && mb > 45 && sr < 30 && sb < 30);
    exit !ok;
  }' || fail "$label is not real blurred glass (mean rgb=$mr,$mg,$mb std r=$sr b=$sb)"
}

assert_solid_dark() { # label image x y w h: opaque theme surface, no backdrop
  local label="$1" img="$2" x="$3" y="$4" w="$5" h="$6" mr mg mb sr sb
  read -r mr mg mb sr sb <<<"$(region_stats "$img" "$x" "$y" "$w" "$h")"
  echo "$label: mean rgb=($mr,$mg,$mb) std r=$sr b=$sb (solid dark)"
  awk -v mr="$mr" -v mg="$mg" -v mb="$mb" -v sr="$sr" -v sb="$sb" 'BEGIN {
    if (sr != sr) sr = 0;
    if (sb != sb) sb = 0;
    ok = (mr < 65 && mg < 38 && mb < 70 && sr < 25 && sb < 25);
    exit !ok;
  }' || fail "$label is not a solid dark surface (mean rgb=$mr,$mg,$mb std r=$sr b=$sb)"
}

assert_clear_glass() { # label image x y w h: 0% clear glass, sharp dimmed backdrop
  local label="$1" img="$2" x="$3" y="$4" w="$5" h="$6" mr mg mb sr sb
  read -r mr mg mb sr sb <<<"$(region_stats "$img" "$x" "$y" "$w" "$h")"
  echo "$label: mean rgb=($mr,$mg,$mb) std r=$sr b=$sb (clear glass, no blur)"
  awk -v sr="$sr" -v sb="$sb" 'BEGIN {
    if (sr != sr) sr = 0;
    if (sb != sb) sb = 0;
    exit !(sr > 40 && sb > 35);
  }' || fail "$label did not show the sharp background (std r=$sr b=$sb)"
}

# Slint's software renderer under Xvfb (llvmpipe) can take seconds per frame
# when the machine is busy. Poll screenshots until the expected visual state
# lands instead of sleeping a fixed time, then print the passing check.
wait_visual() { # timeout_seconds label image check [args...]
  local timeout="$1" label="$2" img="$3" check="$4"; shift 4
  local deadline=$((SECONDS + timeout)) tmp="$SHOT_DIR/.check.$$" ok=0
  local raw="$SHOT_DIR/.wm-screen.$$.ppm"
  while :; do
    capture_fresh_raw "$raw"
    # Subshell: a failed check calls fail(), which exits; without the
    # subshell that would exit the whole test before the retry/timeout.
    if ( "$check" "$label" "$raw" "$@" ) >"$tmp" 2>&1; then
      ok=1
      convert "$raw" "$img" 2>/dev/null || cp "$raw" "$img"
      break
    fi
    [ "$SECONDS" -ge "$deadline" ] && break
    sleep 0.25
  done
  cat "$tmp" 2>/dev/null || true
  rm -f "$tmp" "$raw"
  [ "$ok" = 1 ] || fail "timed out after ${timeout}s waiting for: $label"
}

assert_rounded_glass() { # label image gx gy gw gh
  local label="$1" img="$2" gx="$3" gy="$4" gw="$5" gh="$6"
  assert_backdrop_pixel "$label top-left corner" "$img" "$gx" "$gy"
  assert_backdrop_pixel "$label top-right corner" "$img" "$((gx + gw - 1))" "$gy"
  assert_backdrop_pixel "$label bottom-left corner" "$img" "$gx" "$((gy + gh - 1))"
  assert_backdrop_pixel "$label bottom-right corner" "$img" "$((gx + gw - 1))" "$((gy + gh - 1))"
  assert_glass_blur "$label glass" "$img" "$((gx + 30))" "$((gy + 300))" 120 80
}

assert_square_glass() { # label image gx gy gw gh: blurred to the square corner
  local label="$1" img="$2" gx="$3" gy="$4" gw="$5" gh="$6" r g b
  for corner in "$gx $gy" "$((gx + gw - 1)) $gy" "$gx $((gy + gh - 1))" "$((gx + gw - 1)) $((gy + gh - 1))"; do
    local x y
    read -r x y <<<"$corner"
    read -r r g b <<<"$(pixel_rgb "$img" "$x" "$y")"
    awk -v r="$r" -v g="$g" -v b="$b" 'BEGIN {
      sharp = (g >= 44 && g <= 52) &&
        ((r >= 247 && b >= 40 && b <= 60) || (b >= 247 && r >= 24 && r <= 44));
      blurred = (r > 45 && b > 45 && g > 25 && g < 90);
      exit !((!sharp) && blurred);
    }' || fail "$label square corner ($x,$y) is rgb($r,$g,$b), want blurred glass (not sharp backdrop)"
  done
  assert_glass_blur "$label glass" "$img" "$((gx + 30))" "$((gy + 300))" 120 80
}

assert_full_solid() { # label image gx gy gw gh: opaque full-screen theme, square corners
  local label="$1" img="$2" gx="$3" gy="$4" gw="$5" gh="$6"
  # Empty part of the stage between the picture/dock and the side panel.
  assert_solid_dark "$label background" "$img" "$((gx + gw - 568))" "$((gy + 400))" 120 80
  # Every screen corner is opaque theme colour, not the sharp backdrop.
  assert_solid_dark "$label top-left" "$img" "$gx" "$gy" 8 8
  assert_solid_dark "$label top-right" "$img" "$((gx + gw - 8))" "$gy" 8 8
  assert_solid_dark "$label bottom-left" "$img" "$gx" "$((gy + gh - 8))" 8 8
  assert_solid_dark "$label bottom-right" "$img" "$((gx + gw - 8))" "$((gy + gh - 8))" 8 8
}

# The test backdrop: a clear, sharp 8px red/blue checkerboard visible as the
# desktop behind the composited windows (and never painted on the root).
"$CC_BIN" -O2 -o "$RUN/pattern-backdrop" "$SELF_DIR/x11-pattern-backdrop.c" -lX11 \
  || fail "could not build the X11 pattern backdrop"
"$RUN/pattern-backdrop" > "$SHOT_DIR/wm-backdrop.log" 2>&1 &
BACK_PID=$!
sleep 0.5
kill -0 "$BACK_PID" 2>/dev/null || fail "pattern backdrop exited: $(cat "$SHOT_DIR/wm-backdrop.log" 2>/dev/null)"

xfwm4 --compositor=off --sm-client-disable > "$SHOT_DIR/wm-xfwm4.log" 2>&1 &
WM_PID=$!
echo "started xfwm4 (pid $WM_PID, compositor off)"

wm_ok=0
for _ in $(seq 1 60); do
  if ! kill -0 "$WM_PID" 2>/dev/null; then fail "xfwm4 exited during startup"; fi
  wm_id=$(xprop -root _NET_SUPPORTING_WM_CHECK 2>/dev/null | grep -o '0x[0-9a-fA-F]*' | head -n 1 || true)
  if [ -n "${wm_id:-}" ] && xprop -id "$wm_id" _NET_WM_NAME 2>/dev/null | grep -qi 'xfwm4'; then
    wm_ok=1
    break
  fi
  sleep 0.2
done
[ "$wm_ok" = 1 ] || fail "xfwm4 window manager did not start"
echo "xfwm4 is managing the display"

"$PICOM" --config "$ROOT/scripts/lemrinux-picom.conf" --log-level info \
  --log-file "$SHOT_DIR/wm-picom.log" > "$SHOT_DIR/wm-picom-stdout.log" 2>&1 &
PICOM_PID=$!
echo "started picom (pid $PICOM_PID): $PICOM"
picom_ok=0
for _ in $(seq 1 80); do
  if ! kill -0 "$PICOM_PID" 2>/dev/null; then
    cat "$SHOT_DIR/wm-picom-stdout.log" "$SHOT_DIR/wm-picom.log" 2>/dev/null >&2 || true
    fail "picom exited during startup"
  fi
  # picom 10 has no --replace; with xfwm4's compositor off it takes the
  # _NET_WM_CM_S0 selection and logs its GLX blur shader setup.
  if grep -q 'gl_create_kernel_blur_context' "$SHOT_DIR/wm-picom.log" 2>/dev/null; then
    picom_ok=1
    break
  fi
  sleep 0.2
done
[ "$picom_ok" = 1 ] || { cat "$SHOT_DIR/wm-picom.log" 2>/dev/null >&2 || true; fail "picom did not take over compositing"; }
sleep 0.8

"$APP_BIN" > "$SHOT_DIR/wm-stdout.log" 2>&1 &
APP_PID=$!
echo "started Lemrinux (pid $APP_PID)"

found=0
for _ in $(seq 1 140); do
  if grep -q "crash:" "$LOG" 2>/dev/null; then fail "app logged a crash during startup"; fi
  if ! kill -0 "$APP_PID" 2>/dev/null; then fail "app exited during startup"; fi
  if [ -z "$WID" ]; then
    find_window || true
  fi
  if [ -n "$WID" ] && grep -q "video: first picture" "$LOG" 2>/dev/null; then
    found=1
    break
  fi
  sleep 0.5
done
[ "$found" = 1 ] || fail "timed out waiting for the Lemrinux window and first picture"
grep -q "video: first picture 360x640" "$LOG" || fail "expected the 360x640 fixture picture"
echo "Lemrinux window $WID_HEX is up with the fixture picture"

# Let startup centring (3 s) finish and the window settle.
sleep 3.6
xdotool windowactivate "$WID" 2>/dev/null || true
sleep 0.2
xdotool windowfocus "$WID" 2>/dev/null || true
xdotool windowraise "$WID" 2>/dev/null || true
sleep 0.5

geo_read
echo "initial geometry: ${GW}x${GH}+${GX}+${GY}"
W0=$GW; H0=$GH
# Both the device menu (216 px) and Settings (368 px) start open: chrome
# 16+216+368 = 600, picture 348 wide (60% of the screen minus chrome), window
# 960x755 on a 1600x1200 screen.
near "$GW" 960 18 || fail "unexpected initial width $GW on a ${SCREEN_W}x${SCREEN_H} screen (want about 960)"
near "$GH" 755 18 || fail "unexpected initial height $GH on a ${SCREEN_W}x${SCREEN_H} screen (want about 755)"

# Real backdrop blur: picom must blur the checkerboard behind the glass,
# clipped to the rounded corners (value 1), while the corners show the sharp
# backdrop. This replaces the old see-through/no-blur failure mode.
xwininfo -id "$WID_HEX" | grep -q 'Depth: 32' || fail "window is not an ARGB (depth 32) window"
wait_blur 1
sleep 0.5
wait_visual 20 "initial" "$SHOT_DIR/wm-01-start.png" assert_rounded_glass "$GX" "$GY" "$GW" "$GH"
echo "initial _LEMRINUX_BLUR=$(blur_prop), window depth 32"
assert_sharp_backdrop "desktop outside window" "$SHOT_DIR/wm-01-start.png" 20 20 80 80

# Liquid Glass toggle off: solid opaque window, blur off (value 0).
toggle_x=$((GX + GW - 52))
toggle_y=$((GY + 218))
echo "click Liquid Glass off at ($toggle_x,$toggle_y)"
xdotool mousemove "$toggle_x" "$toggle_y"; sleep 0.25; xdotool click 1
wait_blur 0
wait_visual 15 "Liquid Glass off" "$SHOT_DIR/wm-01a-glass-off.png" assert_solid_dark "$((GX + 30))" "$((GY + 300))" 120 80
echo "Liquid Glass off: _LEMRINUX_BLUR=$(blur_prop) (solid dark)"

echo "click Liquid Glass on at ($toggle_x,$toggle_y)"
xdotool mousemove "$toggle_x" "$toggle_y"; sleep 0.25; xdotool click 1
wait_blur 1
wait_visual 15 "Liquid Glass back on" "$SHOT_DIR/wm-01b-glass-on.png" assert_rounded_glass "$GX" "$GY" "$GW" "$GH"

# Thickness slider: 0% is clear glass without blur (sharp dimmed backdrop),
# 100% is solid without glass, 75% returns the default blurred glass.
slider_y=$((GY + 278))
slider_left=$((GX + GW - 334))
slider_right=$((GX + GW - 42))
slider_75=$((GX + GW - 110))
echo "click glass thickness 0% at ($slider_left,$slider_y)"
xdotool mousemove "$slider_left" "$slider_y"; sleep 0.25; xdotool click 1
wait_blur 0
wait_visual 15 "glass 0%" "$SHOT_DIR/wm-01c-glass-clear.png" assert_clear_glass "$((GX + 30))" "$((GY + 300))" 120 80
echo "click glass thickness 100% at ($slider_right,$slider_y)"
xdotool mousemove "$slider_right" "$slider_y"; sleep 0.25; xdotool click 1
wait_blur 0
wait_visual 15 "glass 100%" "$SHOT_DIR/wm-01d-glass-solid.png" assert_solid_dark "$((GX + 30))" "$((GY + 300))" 120 80
echo "click glass thickness 75% at ($slider_75,$slider_y)"
xdotool mousemove "$slider_75" "$slider_y"; sleep 0.25; xdotool click 1
wait_blur 1
wait_visual 15 "glass 75%" "$SHOT_DIR/wm-01e-glass-75.png" assert_rounded_glass "$GX" "$GY" "$GW" "$GH"

# Settings button: centre (window width - 122, 31); it always sits 34 px
# left of the separator + 1/2 px separator + 6 px gaps + 64 px window dots.
toggle_settings false
near "$GW" "$((W0 - 368))" 12 || fail "closing Settings changed width by $((W0 - GW)) px, want 368 (width $GW)"
W1=$GW

toggle_settings true
near "$GW" "$W0" 12 || fail "reopening Settings returned width $GW, want $W0"

# Bug 2, part A: a single click on empty header space starts a window move.
# The WM swallows the release; the following Settings click must still work.
# Hold the button like a slow real click so the WM has the pointer grab
# before the release (under llvmpipe/xfwm4 60 ms was sometimes too short).
geo_read
drag_before=$(action_count drag); drag_before=${drag_before:-0}
echo "single-click empty header (window move) on ${GW}x${GH}+${GX}+${GY}"
xdotool mousemove --sync "$((GX + GW / 2))" "$((GY + 11))"
sleep 0.3
xdotool mousedown 1
sleep 0.2
xdotool mouseup 1
wait_action_above drag "$drag_before" 100 || fail "header click did not trigger window-action drag"
sleep 0.6
geo_read
drag_after=$(action_count drag); drag_after=${drag_after:-0}
[ "$drag_after" -gt "$drag_before" ] || fail "header click did not trigger window-action drag"

toggle_settings false
near "$GW" "$W1" 14 || fail "after a header click, closing Settings gave width $GW, want ~$W1 (button click lost)"
W3=$GW

# Double-click the header: maximise; the green window button restores it.
geo_read
drag_before=$(action_count drag); drag_before=${drag_before:-0}
echo "double-click empty header to maximize"
max_ok=0
for attempt in 1 2 3; do
  xdotool mousemove --sync "$((GX + GW / 2))" "$((GY + 11))"
  sleep 0.3
  # Send both clicks in one xdotool call. The UI thread can be busy with a
  # software-rendered frame for over 400 ms here, so shell-side sleeps
  # between clicks would let the callbacks straddle the double-click window.
  xdotool mousedown 1 mouseup 1 sleep 0.08 mousedown 1 mouseup 1
  for _ in $(seq 1 15); do
    geo_read || fail "window gone while maximizing"
    if near "$GW" "$SCREEN_W" 8 && near "$GH" "$SCREEN_H" 8 && near "$GX" 0 8 && near "$GY" 0 8; then
      max_ok=1
      break
    fi
    sleep 0.2
  done
  [ "$max_ok" = 1 ] && break
  # xfwm4's move mode from the first click can still own the pointer grab
  # for a moment and swallow the second press under slow software rendering;
  # a fresh double-click is safe because the window is still unmaximised.
  echo "double-click attempt $attempt missed while xfwm4 was still in move mode; retrying"
  sleep 0.5
done
[ "$max_ok" = 1 ] || fail "double-click did not maximize (geometry ${GW}x${GH}+${GX}+${GY})"
echo "maximized geometry: ${GW}x${GH}+${GX}+${GY}"
drag_after=$(action_count drag); drag_after=${drag_after:-0}
[ "$drag_after" -gt "$drag_before" ] || fail "double-click did not reach the header ($drag_before -> $drag_after drag actions)"
wait_blur 2
wait_visual 15 "maximized" "$SHOT_DIR/wm-02-maximized.png" assert_square_glass "$GX" "$GY" "$GW" "$GH"
echo "maximized _LEMRINUX_BLUR=$(blur_prop) (blur on, square corners)"

max_before=$(action_count max); max_before=${max_before:-0}
echo "click the green window button to restore"
xdotool mousemove --sync "$((GX + GW - 52))" "$((GY + 31))"
sleep 0.3
xdotool click 1
res_ok=0
for _ in $(seq 1 60); do
  geo_read || fail "window gone while restoring"
  if near "$GW" "$W3" 12 && near "$GH" "$H0" 12; then res_ok=1; break; fi
  sleep 0.2
done
[ "$res_ok" = 1 ] || fail "restore returned ${GW}x${GH}+${GX}+${GY}, want ~${W3}x${H0}"
echo "restored geometry: ${GW}x${GH}+${GX}+${GY}"
max_after=$(action_count max); max_after=${max_after:-0}
[ "$max_after" -gt "$max_before" ] || fail "green window button did not trigger window-action max"
wait_blur 1
wait_visual 15 "restored" "$SHOT_DIR/wm-03-restored.png" assert_rounded_glass "$GX" "$GY" "$GW" "$GH"
echo "restored _LEMRINUX_BLUR=$(blur_prop) (blur on, rounded corners)"

# On the restored window, Settings must work again (the user's bug).
toggle_settings true
near "$GW" "$W0" 14 || fail "after restore, opening Settings gave width $GW, want ~$W0"

# Bug 2, part B: drag the restored window by its header, then use Settings.
geo_read
drag_before=$(action_count drag); drag_before=${drag_before:-0}
from_x=$GX; from_y=$GY
echo "drag the restored window header by 40,30"
xdotool mousemove --sync "$((GX + GW / 2))" "$((GY + 11))"
sleep 0.3
xdotool mousedown 1
# Wait for Slint to process the press while the button is still held, so the
# test is reliable even when a software-rendered frame takes over a second.
wait_action_above drag "$drag_before" 120 || fail "header drag did not trigger window-action drag"
sleep 0.2
for _ in 1 2 3 4; do
  xdotool mousemove_relative --sync 10 8
  sleep 0.08
done
sleep 0.2
xdotool mouseup 1
sleep 0.8
geo_read
echo "window after header drag: ${GW}x${GH}+${GX}+${GY} (was ${from_x},${from_y})"
drag_after=$(action_count drag); drag_after=${drag_after:-0}
[ "$drag_after" -gt "$drag_before" ] || fail "header drag did not trigger window-action drag"

toggle_settings false
near "$GW" "$W1" 14 || fail "after dragging the window, closing Settings gave width $GW, want ~$W1 (button click lost)"
W7=$GW

# Bug 2, part C: drag the right edge to resize, then use Settings.
geo_read
resize_before=$(action_count resize-e); resize_before=${resize_before:-0}
before_resize_w=$GW
echo "drag the right edge 40 px on ${GW}x${GH}+${GX}+${GY}"
xdotool mousemove --sync "$((GX + GW - 2))" "$((GY + GH / 2))"
sleep 0.3
xdotool mousedown 1
wait_action_above resize-e "$resize_before" 120 || fail "right-edge drag did not trigger window-action resize-e"
sleep 0.2
for _ in 1 2 3 4; do
  xdotool mousemove_relative --sync 10 0
  sleep 0.08
done
sleep 0.2
xdotool mouseup 1
sleep 0.8
geo_read
echo "window after edge resize: ${GW}x${GH}+${GX}+${GY} (width was $before_resize_w)"
resize_after=$(action_count resize-e); resize_after=${resize_after:-0}
[ "$resize_after" -gt "$resize_before" ] || fail "right-edge drag did not trigger window-action resize-e"
[ "$GW" -gt $((before_resize_w + 10)) ] || fail "right-edge drag did not widen the window ($before_resize_w -> $GW)"
W8=$GW

toggle_settings true
near "$GW" "$((W8 + 368))" 16 || fail "after edge resize, opening Settings changed width $((W8)) -> $GW, want +368"

capture_png "$SHOT_DIR/wm-03-final.png" || true

# Full screen (F11): a solid theme background with no blur and square
# corners, as on Windows; Esc returns to the rounded blurred window.
echo "press F11 for full screen"
xdotool windowactivate "$WID" 2>/dev/null || true
sleep 0.2
xdotool key --clearmodifiers F11
fs_ok=0
for _ in $(seq 1 80); do
  geo_read || fail "window gone entering full screen"
  if [ "$GW" -ge $((SCREEN_W - 8)) ] && [ "$GH" -ge $((SCREEN_H - 8)) ] && [ "$(blur_prop)" = 0 ]; then
    fs_ok=1
    break
  fi
  sleep 0.15
done
[ "$fs_ok" = 1 ] || fail "F11 did not enter full screen with blur off (geometry ${GW}x${GH}+${GX}+${GY}, _LEMRINUX_BLUR=$(blur_prop))"
echo "full screen: ${GW}x${GH}+${GX}+${GY}, _LEMRINUX_BLUR=$(blur_prop)"
wait_visual 15 "full screen" "$SHOT_DIR/wm-04-fullscreen.png" assert_full_solid "$GX" "$GY" "$GW" "$GH"

echo "press Escape to leave full screen"
xdotool key --clearmodifiers Escape
fs_ok=0
for _ in $(seq 1 80); do
  geo_read || fail "window gone leaving full screen"
  if [ "$GW" -lt $((SCREEN_W - 8)) ] && [ "$(blur_prop)" = 1 ]; then
    fs_ok=1
    break
  fi
  sleep 0.15
done
[ "$fs_ok" = 1 ] || fail "Escape did not restore the window and blur (geometry ${GW}x${GH}+${GX}+${GY}, _LEMRINUX_BLUR=$(blur_prop))"
wait_visual 15 "after full screen" "$SHOT_DIR/wm-05-after-fullscreen.png" assert_rounded_glass "$GX" "$GY" "$GW" "$GH"
echo "after full screen: ${GW}x${GH}+${GX}+${GY}, _LEMRINUX_BLUR=$(blur_prop)"

if grep -q "crash:" "$LOG"; then fail "app logged a crash during the test"; fi

echo
echo "PASS: real compositor blur (rounded, square maximised, solid full screen,"
echo "clear/solid Liquid Glass states), Settings buttons, double-click"
echo "maximize/restore, header drag and edge resize all work under xfwm4+picom."
echo "Screenshots and logs: $SHOT_DIR/wm-*"
