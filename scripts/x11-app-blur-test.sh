#!/usr/bin/env bash
# Regression test for real compositor blur in one Android app window
# (`Lemrinux --android-app`), matching the main window's Liquid Glass states:
# rounded blur, maximized square blur, solid full screen, clear glass and
# Liquid Glass off. Also checks the picture is redrawn at its place after the
# window is resized/moved.
# Runs under private Xvfb + xfwm4 (compositor off) + picom v10 with the
# pattern backdrop and the scrcpy fixture.
#
# Run: bash scripts/x11-app-blur-test.sh [target/debug/Lemrinux]
# Needs picom v10+ (LEMRINUX_PICOM=/path/to/picom overrides), libX11,
# libXcomposite and libXext headers, and ImageMagick. Screenshots and logs go to
# $SHOT_DIR (default: .smoke/app-blur).
set -Eeuo pipefail

SELF_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
ROOT=$(cd "$SELF_DIR/.." && pwd)
cd "$ROOT"
SHOT_DIR="${SHOT_DIR:-$ROOT/.smoke/app-blur}"
case "$SHOT_DIR" in
  /*) ;;
  *) SHOT_DIR="$ROOT/$SHOT_DIR" ;;
esac
export SHOT_DIR
if [ "${APPWIN_INNER:-0}" != 1 ]; then
  command -v xvfb-run >/dev/null || { echo "missing tool: xvfb-run" >&2; exit 1; }
  # Force 1x scaling on Xvfb so the layout/geometry arithmetic below is exact
  # (winit otherwise derives a scale factor from the Xvfb screen's mm size).
  export APPWIN_INNER=1 LIBGL_ALWAYS_SOFTWARE=1 WINIT_X11_SCALE_FACTOR=1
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

for tool in xfwm4 xdotool xwininfo xprop import convert awk gcc; do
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
if ! "$PICOM" --help 2>&1 | grep -- '--blur-method' >/dev/null; then
  echo "picom at $PICOM is too old (need v10+ for dual_kawase --blur-method)" >&2
  exit 1
fi

rm -rf "$SHOT_DIR"; mkdir -p "$SHOT_DIR"
RUN="$SHOT_DIR/run"; mkdir -p "$RUN"
"${CC:-gcc}" -O2 -o "$RUN/overlay-grab" "$SELF_DIR/x11-overlay-grab.c" -lX11 -lXcomposite \
  || { echo "could not build overlay screenshot helper (need libX11 and libXcomposite headers)" >&2; exit 1; }
"${CC:-gcc}" -O2 -o "$RUN/shape-poke" "$SELF_DIR/x11-shape-poke.c" -lX11 -lXext \
  || { echo "could not build shape-poke helper (need libX11 and libXext headers)" >&2; exit 1; }
export XDG_CONFIG_HOME="$RUN/config"
export LEMRINUX_PREFS="$RUN/prefs.json"
export LEMRINUX_ANDROID_FIXTURE="$FIXTURE"
export LEMRINUX_INPUT_LOG=1
printf '%s\n' '{"version":3,"platform":"android","rememberPlatform":true,"lang":"en","theme":"dark"}' > "$LEMRINUX_PREFS"

SCREEN_W=1600; SCREEN_H=1200
APP_PID=""; WM_PID=""; BACK_PID=""; PICOM_PID=""; WID=""; WID_HEX=""
GX=""; GY=""; GW=""; GH=""; LOG=""
ROOT_HEX=$(xwininfo -root 2>/dev/null | sed -n 's/.*Window id: \(0x[0-9a-fA-F]*\).*/\1/p' | head -n 1 || true)

# Capture the composited screen (picom's overlay window), not the stale root
# window.  Raw captures stay in PPM; saved screenshots become PNG.
capture_raw() { "$RUN/overlay-grab" "$1" 2>/dev/null || true; }
# Under Xvfb/llvmpipe, picom v10's new backend keeps a snapshot of the window
# pixmap until the pixmap is rebound (shape/geometry change); damage alone
# does not re-upload it.  Poke the WM frame's shape so the overlay capture
# reflects the current frame.  The assertions still check real compositor
# blur/tint/geometry, not a painted imitation.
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
  if [ "$rc" -ne 0 ]; then
    echo "--- app-window test failed (exit $rc), screenshot: $SHOT_DIR/fail.png ---" >&2
    capture_png "$SHOT_DIR/fail.png" || true
    xwininfo -root -tree > "$SHOT_DIR/tree.log" 2>&1 || true
    sleep 0.2
    tail -n 60 "$LOG" 2>/dev/null >&2 || true
    tail -n 30 "$SHOT_DIR/picom.log" 2>/dev/null >&2 || true
  fi
  for p in "$APP_PID" "$PICOM_PID" "$BACK_PID" "$WM_PID"; do
    if [ -n "${p:-}" ] && kill -0 "$p" 2>/dev/null; then kill "$p" 2>/dev/null; fi
  done
  sleep 0.2
  for p in "$APP_PID" "$PICOM_PID" "$BACK_PID" "$WM_PID"; do
    if [ -n "${p:-}" ] && kill -0 "$p" 2>/dev/null; then kill -9 "$p" 2>/dev/null; fi
  done
  if [ -n "${LOG:-}" ] && [ -f "$LOG" ]; then cp "$LOG" "$SHOT_DIR/appwin-app.log" 2>/dev/null; fi
}
trap cleanup EXIT

fail() { echo "FAIL: $*" >&2; exit 1; }
near() { awk -v a="$1" -v b="$2" -v tol="$3" 'BEGIN { d = a - b; if (d < 0) d = -d; exit !(d <= tol) }'; }

geo_read() {
  local info
  info=$(xwininfo -id "$WID_HEX" 2>/dev/null) || fail "window $WID_HEX is gone"
  GX=$(printf '%s\n' "$info" | awk -F: '/Absolute upper-left X:/ {gsub(/[ \t]/, "", $2); print $2; exit}')
  GY=$(printf '%s\n' "$info" | awk -F: '/Absolute upper-left Y:/ {gsub(/[ \t]/, "", $2); print $2; exit}')
  GW=$(printf '%s\n' "$info" | awk -F: '/^[ \t]*Width:/ {gsub(/[ \t]/, "", $2); print $2; exit}')
  GH=$(printf '%s\n' "$info" | awk -F: '/^[ \t]*Height:/ {gsub(/[ \t]/, "", $2); print $2; exit}')
  [ -n "$GX" ] && [ -n "$GY" ] && [ -n "$GW" ] && [ -n "$GH" ] || fail "cannot parse xwininfo geometry"
}
blur_prop() { xprop -id "$WID_HEX" _LEMRINUX_BLUR 2>/dev/null | sed -n 's/.*= *//p' | head -n 1 || true; }
kde_prop() { xprop -id "$WID_HEX" _KDE_NET_WM_BLUR_BEHIND_REGION 2>/dev/null || true; }
wait_blur() {
  local want="$1" v
  for _ in $(seq 1 80); do
    kill -0 "$PICOM_PID" 2>/dev/null || fail "picom exited during the test"
    v=$(blur_prop)
    [ "$v" = "$want" ] && return 0
    sleep 0.1
  done
  fail "_LEMRINUX_BLUR is '${v:-missing}', want $want"
}
pixel_rgb() { convert "$1" -format "%[fx:int(255*p{$2,$3}.r)] %[fx:int(255*p{$2,$3}.g)] %[fx:int(255*p{$2,$3}.b)]" info:; }
region_stats() { # image x y w h
  convert "$1" -crop "${4}x${5}+${2}+${3}" +repage \
    -format '%[fx:mean.r*255] %[fx:mean.g*255] %[fx:mean.b*255] %[fx:standard_deviation.r*255] %[fx:standard_deviation.b*255]' info:
}
assert_backdrop_pixel() {
  local label="$1" img="$2" x="$3" y="$4" r g b
  read -r r g b <<<"$(pixel_rgb "$img" "$x" "$y")"
  awk -v r="$r" -v g="$g" -v b="$b" 'BEGIN {
    sharp = (g >= 44 && g <= 52) &&
      ((r >= 247 && b >= 40 && b <= 60) || (b >= 247 && r >= 24 && r <= 44));
    exit !sharp;
  }' || fail "$label pixel at ($x,$y) is rgb($r,$g,$b), not the sharp #ff3030/#2030ff backdrop"
}
assert_sharp_backdrop() {
  local label="$1" img="$2" x="$3" y="$4" w="$5" h="$6" mr mg mb sr sb
  read -r mr mg mb sr sb <<<"$(region_stats "$img" "$x" "$y" "$w" "$h")"
  echo "$label: mean rgb=($mr,$mg,$mb) std r=$sr b=$sb (sharp backdrop)"
  awk -v sr="$sr" -v sb="$sb" 'BEGIN { exit !(sr > 50 && sb > 45) }' || fail "$label is not sharp (std r=$sr b=$sb)"
}
assert_glass_blur() {
  local label="$1" img="$2" x="$3" y="$4" w="$5" h="$6" mr mg mb sr sb
  read -r mr mg mb sr sb <<<"$(region_stats "$img" "$x" "$y" "$w" "$h")"
  echo "$label: mean rgb=($mr,$mg,$mb) std r=$sr b=$sb (blurred glass)"
  awk -v mr="$mr" -v mg="$mg" -v mb="$mb" -v sr="$sr" -v sb="$sb" 'BEGIN {
    if (sr != sr) sr = 0; if (sb != sb) sb = 0;
    exit !(mr > 45 && mg > 25 && mb > 45 && sr < 30 && sb < 30);
  }' || fail "$label is not real blurred glass (mean rgb=$mr,$mg,$mb std r=$sr b=$sb)"
}
assert_solid_dark() {
  local label="$1" img="$2" x="$3" y="$4" w="$5" h="$6" mr mg mb sr sb
  read -r mr mg mb sr sb <<<"$(region_stats "$img" "$x" "$y" "$w" "$h")"
  echo "$label: mean rgb=($mr,$mg,$mb) std r=$sr b=$sb (solid dark)"
  awk -v mr="$mr" -v mg="$mg" -v mb="$mb" -v sr="$sr" -v sb="$sb" 'BEGIN {
    if (sr != sr) sr = 0; if (sb != sb) sb = 0;
    exit !(mr < 65 && mg < 38 && mb < 70 && sr < 25 && sb < 25);
  }' || fail "$label is not solid dark (mean rgb=$mr,$mg,$mb std r=$sr b=$sb)"
}
assert_full_solid() { # label img gx gy gw gh: opaque full-screen theme, square corners
  local label="$1" img="$2" gx="$3" gy="$4" gw="$5" gh="$6"
  # Empty part of the stage to the left of the centred picture.
  assert_solid_dark "$label background" "$img" "$((gx + 100))" "$((gy + 400))" 80 80
  assert_solid_dark "$label top-left" "$img" "$gx" "$gy" 8 8
  assert_solid_dark "$label top-right" "$img" "$((gx + gw - 8))" "$gy" 8 8
  assert_solid_dark "$label bottom-left" "$img" "$gx" "$((gy + gh - 8))" 8 8
  assert_solid_dark "$label bottom-right" "$img" "$((gx + gw - 8))" "$((gy + gh - 8))" 8 8
}
assert_clear_glass() {
  local label="$1" img="$2" x="$3" y="$4" w="$5" h="$6" mr mg mb sr sb
  read -r mr mg mb sr sb <<<"$(region_stats "$img" "$x" "$y" "$w" "$h")"
  echo "$label: mean rgb=($mr,$mg,$mb) std r=$sr b=$sb (clear glass)"
  awk -v sr="$sr" -v sb="$sb" 'BEGIN {
    if (sr != sr) sr = 0; if (sb != sb) sb = 0;
    exit !(sr > 40 && sb > 35);
  }' || fail "$label did not show the sharp background (std r=$sr b=$sb)"
}
assert_rounded_glass() { # label img gx gy gw gh: sample left glass margin at x+50 y+300
  local label="$1" img="$2" gx="$3" gy="$4" gw="$5" gh="$6"
  assert_backdrop_pixel "$label top-left corner" "$img" "$gx" "$gy"
  assert_backdrop_pixel "$label top-right corner" "$img" "$((gx + gw - 1))" "$gy"
  assert_backdrop_pixel "$label bottom-left corner" "$img" "$gx" "$((gy + gh - 1))"
  assert_backdrop_pixel "$label bottom-right corner" "$img" "$((gx + gw - 1))" "$((gy + gh - 1))"
  assert_glass_blur "$label glass" "$img" "$((gx + 50))" "$((gy + 300))" 80 80
}
assert_square_glass() {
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
    }' || fail "$label square corner ($x,$y) is rgb($r,$g,$b), want blurred glass"
  done
  assert_glass_blur "$label glass" "$img" "$((gx + 50))" "$((gy + 300))" 80 80
}
video_rect_check() { # label img gx gy gw gh: picture stays in the stage rect
  local label="$1" img="$2" gx="$3" gy="$4" gw="$5" gh="$6"
  local ex ey ew eh sx sy sw sh bbox bw bh ox oy vx vy
  # Same layout as appwin.rs picture_rect()/fit_rect(): pad 8 + inset 10,
  # header 40 + gap 8, dock 42 + gap 8 + inset 10 + pad 8, contain 360x640.
  read -r ex ey ew eh <<<"$(awk -v w="$gw" -v h="$gh" 'BEGIN {
    side = 18; top = 66; bottom = 68;
    rw = w - 2 * side; if (rw < 1) rw = 1;
    rh = h - top - bottom; if (rh < 1) rh = 1;
    aspect = 360.0 / 640.0;
    if (rw / rh > aspect) { ph = rh; pw = rh * aspect; }
    else { pw = rw; ph = rw / aspect; }
    px = side + (rw - pw) / 2; py = top + (rh - ph) / 2;
    printf "%d %d %d %d\n", int(px + 0.5), int(py + 0.5), int(pw + 0.5), int(ph + 0.5);
  }')"
  # The video surface has a pure black background; the glass stage around it
  # is never that dark (even solid/clear/full-screen theme states). Crop just
  # the stage interior (inside the card border and between header and dock),
  # then find the dark rectangle's bounding box.
  sx=$((gx + 18)); sy=$((gy + 66)); sw=$((gw - 36)); sh=$((gh - 134))
  bbox=$(convert "$img" -crop "${sw}x${sh}+${sx}+${sy}" +repage \
    -colorspace gray -threshold 3% -negate -trim -format '%wx%h%O' info: 2>/dev/null || true)
  if [[ ! "$bbox" =~ ^([0-9]+)x([0-9]+)\+([0-9]+)\+([0-9]+)$ ]]; then
    echo "$label: no dark video rectangle found in the glass stage (got '${bbox:-none}')"
    return 1
  fi
  bw=${BASH_REMATCH[1]}; bh=${BASH_REMATCH[2]}; ox=${BASH_REMATCH[3]}; oy=${BASH_REMATCH[4]}
  vx=$((18 + ox)); vy=$((66 + oy))
  echo "$label video rect local ${bw}x${bh}+${vx}+${vy} (want ${ew}x${eh}+${ex}+${ey})"
  near "$vx" "$ex" 4 || { echo "$label: video x=$vx, want $ex"; return 1; }
  near "$vy" "$ey" 4 || { echo "$label: video y=$vy, want $ey"; return 1; }
  near "$bw" "$ew" 4 || { echo "$label: video width=$bw, want $ew"; return 1; }
  near "$bh" "$eh" 4 || { echo "$label: video height=$bh, want $eh"; return 1; }
  local mr mg mb sr sb
  read -r mr mg mb sr sb <<<"$(region_stats "$img" "$((gx + ex))" "$((gy + ey))" "$ew" "$eh")"
  echo "$label video content mean rgb=($mr,$mg,$mb) std r=$sr b=$sb"
  awk -v mr="$mr" -v mg="$mg" -v mb="$mb" 'BEGIN {
    # The colour-bar fixture fills the stage rect with bright moving bars.
    exit !(mr + mg + mb > 60);
  }' || { echo "$label: video rectangle is blank/black (mean rgb=$mr,$mg,$mb)"; return 1; }
  return 0
}

assert_video_rect() { # label img gx gy gw gh: poll until the composited picture settles
  local label="$1" img="$2" gx="$3" gy="$4" gw="$5" gh="$6"
  local deadline=$((SECONDS + 20)) tmp="$SHOT_DIR/.video.$$" raw="$SHOT_DIR/.video-raw.$$.ppm" ok=0
  while :; do
    if video_rect_check "$label" "$img" "$gx" "$gy" "$gw" "$gh" >"$tmp" 2>&1; then
      ok=1
      break
    fi
    [ "$SECONDS" -ge "$deadline" ] && break
    # The app may still be painting the new layout right after a resize; grab
    # another fresh composited frame and re-check before giving up.
    capture_fresh_raw "$raw"
    if [ -s "$raw" ]; then
      convert "$raw" "$img" 2>/dev/null || cp "$raw" "$img"
    fi
    sleep 0.25
  done
  cat "$tmp" 2>/dev/null || true
  rm -f "$tmp" "$raw"
  [ "$ok" = 1 ] || fail "$label: video rectangle did not settle (last check above)"
}
wait_visual() {
  local timeout="$1" label="$2" img="$3" check="$4"; shift 4
  local deadline=$((SECONDS + timeout)) tmp="$SHOT_DIR/.check.$$" ok=0
  local raw="$SHOT_DIR/.screen.$$.ppm"
  while :; do
    capture_fresh_raw "$raw"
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

# Backdrop, WM, compositor.
gcc -O2 -o "$RUN/pattern-backdrop" "$ROOT/scripts/x11-pattern-backdrop.c" -lX11 || fail "compile backdrop"
"$RUN/pattern-backdrop" > "$SHOT_DIR/backdrop.log" 2>&1 & BACK_PID=$!
sleep 0.4
xfwm4 --compositor=off --sm-client-disable > "$SHOT_DIR/xfwm4.log" 2>&1 & WM_PID=$!
for _ in $(seq 1 60); do
  wm_id=$(xprop -root _NET_SUPPORTING_WM_CHECK 2>/dev/null | grep -o '0x[0-9a-fA-F]*' | head -n 1 || true)
  if [ -n "${wm_id:-}" ] && xprop -id "$wm_id" _NET_WM_NAME 2>/dev/null | grep -qi xfwm4; then break; fi
  sleep 0.2
done
"$PICOM" --config "$ROOT/scripts/lemrinux-picom.conf" --log-level info \
  --log-file "$SHOT_DIR/picom.log" > "$SHOT_DIR/picom.out" 2>&1 & PICOM_PID=$!
for _ in $(seq 1 80); do
  kill -0 "$PICOM_PID" 2>/dev/null || fail "picom exited during startup"
  grep -q gl_create_kernel_blur_context "$SHOT_DIR/picom.log" 2>/dev/null && break
  sleep 0.2
done
sleep 0.6

find_window() {
  local cand hex pid
  WID=""; WID_HEX=""
  for cand in $(xdotool search --onlyvisible --pid "$APP_PID" 2>/dev/null || true) \
              $(xdotool search --onlyvisible --name 'Fixture' 2>/dev/null || true); do
    hex=$(printf '0x%x' "$cand")
    pid=$(xprop -id "$hex" _NET_WM_PID 2>/dev/null | awk '{print $NF}' || true)
    if [ "$pid" = "$APP_PID" ] && xwininfo -id "$hex" >/dev/null 2>&1; then
      WID="$cand"; WID_HEX="$hex"; return 0
    fi
  done
  return 1
}

start_app() { # phase tag, prefs json
  local phase="$1" prefs="$2"
  local data="$RUN/data-$phase"
  mkdir -p "$data"
  printf '%s\n' "$prefs" > "$LEMRINUX_PREFS"
  LOG="$data/Lemrinux-Next/logs/lemrinux-next-v25-apps.log"
  XDG_DATA_HOME="$data" "$APP_BIN" --android-app serial=fixture package=com.example.fixture \
    name=Fixture device=Pixel > "$SHOT_DIR/stdout-$phase.log" 2>&1 &
  APP_PID=$!
  local ok=0
  for _ in $(seq 1 160); do
    if grep -q "crash:" "$LOG" 2>/dev/null; then fail "app window crashed in $phase"; fi
    kill -0 "$APP_PID" 2>/dev/null || fail "app window exited in $phase"
    if grep -q "app window: fixture" "$LOG" 2>/dev/null \
       && grep -q "video: first picture 360x640" "$LOG" 2>/dev/null \
       && find_window; then
      ok=1; break
    fi
    sleep 0.25
  done
  [ "$ok" = 1 ] || { tail -n 40 "$LOG" 2>/dev/null >&2 || true; fail "timed out waiting for app window ($phase)"; }
  echo "$phase: window $WID_HEX pid $APP_PID log $LOG"
  sleep 1.5
  xdotool windowactivate "$WID" 2>/dev/null || true
  xdotool windowraise "$WID" 2>/dev/null || true
  sleep 0.3
  # Wider than the 360x640 fixture so the glass stage shows on both sides.
  xdotool windowsize --sync "$WID" 1000 820 || fail "resize failed ($phase)"
  xdotool windowmove --sync "$WID" 300 170 || fail "move failed ($phase)"
  sleep 1.2
  geo_read
  echo "$phase geometry: ${GW}x${GH}+${GX}+${GY}"
  near "$GW" 1000 24 || fail "$phase width is $GW, want ~1000"
  near "$GH" 820 24 || fail "$phase height is $GH, want ~820"
}
stop_app() {
  if [ -n "${APP_PID:-}" ] && kill -0 "$APP_PID" 2>/dev/null; then
    kill "$APP_PID" 2>/dev/null || true
    for _ in $(seq 1 30); do kill -0 "$APP_PID" 2>/dev/null || break; sleep 0.1; done
    kill -9 "$APP_PID" 2>/dev/null || true
  fi
  APP_PID=""
}

# Phase 1: default Liquid Glass on (75%): rounded real blur, round/square/max,
# full screen solid, restore rounded.
start_app glass '{"version":3,"platform":"android","rememberPlatform":true,"lang":"en","theme":"dark"}'
xwininfo -id "$WID_HEX" | grep -q 'Depth: 32' || fail "app window is not ARGB depth 32"
wait_blur 1
kde_prop | grep -q '_KDE_NET_WM_BLUR_BEHIND_REGION(CARDINAL) = 1' || fail "KDE blur property missing: $(kde_prop)"
echo "glass: _LEMRINUX_BLUR=$(blur_prop), $(kde_prop | tr '\n' ' ')"
wait_visual 20 "app window initial rounded" "$SHOT_DIR/aw-01-rounded.png" \
  assert_rounded_glass "$GX" "$GY" "$GW" "$GH"
assert_video_rect "initial rounded" "$SHOT_DIR/aw-01-rounded.png" "$GX" "$GY" "$GW" "$GH"
assert_sharp_backdrop "desktop outside app window" "$SHOT_DIR/aw-01-rounded.png" 20 20 80 80
grep -q "backdrop: app window blur on round=true" "$LOG" || fail "missing app-window blur log"

# Green traffic light -> maximize: square blur (value 2).  (The main-window
# test covers double-clicking the header; use the button here so the test
# does not race xfwm4's move grab under software rendering.)
echo "click green button to maximize app window"
max_ok=0
for attempt in 1 2 3; do
  xdotool mousemove --sync "$((GX + GW - 44))" "$((GY + 28))"
  sleep 0.25
  xdotool click 1
  for _ in $(seq 1 15); do
    geo_read || fail "app window gone while maximizing"
    if near "$GW" "$SCREEN_W" 8 && near "$GH" "$SCREEN_H" 8; then max_ok=1; break; fi
    sleep 0.2
  done
  [ "$max_ok" = 1 ] && break
  echo "maximize click attempt $attempt missed; retrying"
  sleep 0.5
done
[ "$max_ok" = 1 ] || fail "app window did not maximize (geo ${GW}x${GH}+${GX}+${GY})"
wait_blur 2
echo "maximized: ${GW}x${GH}+${GX}+${GY}, _LEMRINUX_BLUR=$(blur_prop)"
wait_visual 20 "app window maximized square" "$SHOT_DIR/aw-02-max.png" \
  assert_square_glass "$GX" "$GY" "$GW" "$GH"
assert_video_rect "maximized square" "$SHOT_DIR/aw-02-max.png" "$GX" "$GY" "$GW" "$GH"
grep -q "backdrop: app window blur on round=false" "$LOG" || fail "missing maximized square blur log"

# Green traffic light restores (green dot is 44 px from the right, centre y 28).
echo "click green button to restore app window"
xdotool mousemove --sync "$((GX + GW - 44))" "$((GY + 28))"
sleep 0.25
xdotool click 1
res_ok=0
for _ in $(seq 1 60); do
  geo_read || fail "app window gone while restoring"
  if near "$GW" 1000 24 && near "$GH" 820 24 && [ "$(blur_prop)" = 1 ]; then res_ok=1; break; fi
  sleep 0.2
done
[ "$res_ok" = 1 ] || fail "app window did not restore (geo ${GW}x${GH}+${GX}+${GY}, blur=$(blur_prop))"
echo "restored: ${GW}x${GH}+${GX}+${GY}, _LEMRINUX_BLUR=$(blur_prop)"
wait_visual 20 "app window restored rounded" "$SHOT_DIR/aw-03-restored.png" \
  assert_rounded_glass "$GX" "$GY" "$GW" "$GH"
assert_video_rect "restored rounded" "$SHOT_DIR/aw-03-restored.png" "$GX" "$GY" "$GW" "$GH"

# Full screen button (before the traffic lights: centre 99 px from right, y 28).
echo "click full-screen button on app window"
xdotool mousemove --sync "$((GX + GW - 99))" "$((GY + 28))"
sleep 0.25
xdotool click 1
fs_ok=0
for _ in $(seq 1 60); do
  geo_read || fail "app window gone entering full screen"
  if near "$GW" "$SCREEN_W" 8 && near "$GH" "$SCREEN_H" 10 && [ "$(blur_prop)" = 0 ]; then fs_ok=1; break; fi
  sleep 0.2
done
[ "$fs_ok" = 1 ] || fail "app window did not enter full screen solid (geo ${GW}x${GH}+${GX}+${GY}, blur=$(blur_prop))"
echo "full screen: ${GW}x${GH}+${GX}+${GY}, _LEMRINUX_BLUR=$(blur_prop)"
wait_visual 15 "app window full screen solid" "$SHOT_DIR/aw-04-full.png" \
  assert_full_solid "$GX" "$GY" "$GW" "$GH"
assert_video_rect "full screen" "$SHOT_DIR/aw-04-full.png" "$GX" "$GY" "$GW" "$GH"
grep -q "backdrop: app window blur off round=false" "$LOG" || fail "missing full-screen blur off log"

echo "click full-screen button again to leave full screen"
xdotool mousemove --sync "$((GX + GW - 99))" "$((GY + 28))"
sleep 0.25
xdotool click 1
res_ok=0
for _ in $(seq 1 60); do
  geo_read || fail "app window gone leaving full screen"
  if near "$GW" 1000 24 && near "$GH" 820 24 && [ "$(blur_prop)" = 1 ]; then res_ok=1; break; fi
  sleep 0.2
done
[ "$res_ok" = 1 ] || fail "app window did not leave full screen (geo ${GW}x${GH}+${GX}+${GY}, blur=$(blur_prop))"
echo "left full screen: ${GW}x${GH}+${GX}+${GY}, _LEMRINUX_BLUR=$(blur_prop)"
wait_visual 20 "app window after full screen" "$SHOT_DIR/aw-05-after-full.png" \
  assert_rounded_glass "$GX" "$GY" "$GW" "$GH"
assert_video_rect "after full screen" "$SHOT_DIR/aw-05-after-full.png" "$GX" "$GY" "$GW" "$GH"
stop_app

# Phase 2: Liquid Glass off -> solid app window, no blur.
start_app off '{"version":3,"platform":"android","rememberPlatform":true,"lang":"en","theme":"dark","glassOn":false}'
wait_blur 0
echo "glass off: _LEMRINUX_BLUR=$(blur_prop), $(kde_prop | tr '\n' ' ')"
wait_visual 15 "app window glass off solid" "$SHOT_DIR/aw-06-off.png" \
  assert_solid_dark "$((GX + 50))" "$((GY + 300))" 80 80
assert_video_rect "glass off" "$SHOT_DIR/aw-06-off.png" "$GX" "$GY" "$GW" "$GH"
grep -q "backdrop: app window blur off round=true dark=true" "$LOG" || fail "missing app-window blur-off log"
stop_app

# Phase 3: 0% thickness -> clear glass, no blur, sharp dimmed backdrop.
start_app clear '{"version":3,"platform":"android","rememberPlatform":true,"lang":"en","theme":"dark","glassOn":true,"glassThick":0}'
wait_blur 0
echo "clear glass: _LEMRINUX_BLUR=$(blur_prop)"
wait_visual 15 "app window clear glass" "$SHOT_DIR/aw-07-clear.png" \
  assert_clear_glass "$((GX + 50))" "$((GY + 300))" 80 80
assert_video_rect "clear glass" "$SHOT_DIR/aw-07-clear.png" "$GX" "$GY" "$GW" "$GH"
grep -q "backdrop: app window blur off round=true dark=true thick=0.00" "$LOG" || fail "missing app-window clear log"
stop_app

echo "APP-WINDOW REAL BLUR PASS"
