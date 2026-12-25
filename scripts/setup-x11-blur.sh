#!/usr/bin/env bash
# Install Lemrinux's real X11 compositor blur for the current user (no root):
#  - copies the picom configuration to ~/.config/Lemrinux-Next/picom.conf
#  - adds an XDG autostart entry so picom starts with the desktop session
#  - turns off xfwm4's built-in compositor on XFCE (picom replaces it)
#  - starts (or restarts) picom now
#
# Requires picom v10+ in PATH (Ubuntu/Mint: sudo apt install picom). The
# build-linux.sh setup installs it; or put a picom launcher in ~/.local/bin.
# Note: picom v10 has no --replace; it needs the old compositor (xfwm4's
# built-in compositor) off first, which this script does.
set -euo pipefail

[ -n "${DISPLAY:-}" ] || { echo "DISPLAY is not set; run this in your X11 desktop session" >&2; exit 1; }

SELF_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
CONF_SRC=""
for candidate in \
  "$SELF_DIR/lemrinux-picom.conf" \
  "$SELF_DIR/../share/lemrinux/lemrinux-picom.conf" \
  "/usr/share/lemrinux/lemrinux-picom.conf"; do
  if [ -f "$candidate" ]; then
    CONF_SRC="$candidate"
    break
  fi
done
[ -n "$CONF_SRC" ] || { echo "missing lemrinux-picom.conf" >&2; exit 1; }

CONFIG_HOME="${XDG_CONFIG_HOME:-$HOME/.config}"
CONF_DIR="$CONFIG_HOME/Lemrinux-Next"
CONF="$CONF_DIR/picom.conf"
RUN="$CONF_DIR/picom-run.sh"
AUTOSTART_DIR="$CONFIG_HOME/autostart"
AUTOSTART="$AUTOSTART_DIR/lemrinux-picom.desktop"

PICOM="${LEMRINUX_PICOM:-}"
if [ -z "$PICOM" ]; then
  if command -v picom >/dev/null 2>&1; then
    PICOM=$(command -v picom)
  elif [ -x "$HOME/.local/bin/picom" ]; then
    PICOM="$HOME/.local/bin/picom"
  else
    echo "picom v10+ not found. Install it with: sudo apt install picom" >&2
    echo "(or point LEMRINUX_PICOM at a picom binary)" >&2
    exit 1
  fi
fi
[ -x "$PICOM" ] || { echo "picom is not executable: $PICOM" >&2; exit 1; }
# grep reads all of --help: -q can close the pipe early and pipefail then
# reports picom's SIGPIPE as "does not support --blur-method".
if ! "$PICOM" --help 2>&1 | grep -- '--blur-method' >/dev/null; then
  echo "$PICOM does not support --blur-method (need picom v10+)" >&2
  exit 1
fi

mkdir -p "$CONF_DIR" "$AUTOSTART_DIR"
install -m 0644 "$CONF_SRC" "$CONF"

# Small launcher so the autostart entry never has to quote paths itself.
cat > "$RUN" <<RUNEOF
#!/bin/sh
exec "$PICOM" --config "$CONF" "\$@"
RUNEOF
chmod 755 "$RUN"

# XDG autostart entry for the next desktop session.
dquote() { printf '"%s"' "$(printf '%s' "$1" | sed 's/[\\"`$]/\\&/g')"; }
cat > "$AUTOSTART" <<EOF
[Desktop Entry]
Type=Application
Name=Lemrinux backdrop blur (picom)
Comment=Compositor blur for Lemrinux Liquid Glass
Exec=$(dquote "$RUN")
Terminal=false
NoDisplay=true
X-GNOME-Autostart-enabled=true
EOF
chmod 644 "$AUTOSTART"

# On XFCE, picom is the compositor: turn xfwm4's built-in compositor off so
# the two don't fight over _NET_WM_CM_S0. (The WM itself keeps managing
# windows.) picom v10 has no --replace, so the old owner must let go first.
if command -v xfconf-query >/dev/null 2>&1 && { [ "${XDG_CURRENT_DESKTOP:-}" = "XFCE" ] || pgrep -x xfwm4 >/dev/null 2>&1; }; then
  xfconf-query -c xfwm4 -p /general/use_compositing -s false >/dev/null 2>&1 || true
fi

# Picom processes of this X display only (other displays, test Xvfb servers
# and nested sessions must keep their compositors).
display_of() {
  tr '\0' '\n' < "/proc/$1/environ" 2>/dev/null | sed -n 's/^DISPLAY=//p' | head -n 1
}
display_picoms() {
  local p
  for p in $(pgrep -u "$(id -u)" -x picom 2>/dev/null || true); do
    [ "$(display_of "$p")" = "$DISPLAY" ] && echo "$p"
  done
}

# Stop our previous picom on this display (if any) and wait for it to exit.
old=$(display_picoms | tr '\n' ' ')
if [ -n "$old" ]; then
  # shellcheck disable=SC2086
  kill $old 2>/dev/null || true
  for _ in $(seq 1 50); do
    [ -z "$(display_picoms)" ] && break
    sleep 0.1
  done
  old=$(display_picoms | tr '\n' ' ')
  if [ -n "$old" ]; then
    # shellcheck disable=SC2086
    kill -9 $old 2>/dev/null || true
  fi
fi

# Start picom. Retry briefly: xfwm4 releases _NET_WM_CM_S0 asynchronously
# after the xfconf change (or another old compositor exits).
START_LOG="$CONF_DIR/picom-start.log"
started=0
for _ in $(seq 1 60); do
  if "$PICOM" --config "$CONF" --daemon >/dev/null 2>"$START_LOG"; then
    sleep 0.1
    if [ -n "$(display_picoms)" ]; then
      started=1
      break
    fi
  fi
  sleep 0.1
done
if [ "$started" != 1 ]; then
  echo "picom failed to start; another compositor may still be running on $DISPLAY." >&2
  echo "Details: $START_LOG" >&2
  sed -n '1,20p' "$START_LOG" >&2 2>/dev/null || true
  exit 1
fi
rm -f "$START_LOG"

echo "Real backdrop blur ready:"
echo "  config:    $CONF"
echo "  autostart: $AUTOSTART"
echo "  picom:     $PICOM --config $CONF (pid $(display_picoms | head -n 1))"
echo "  log out/in again to keep picom starting automatically; run this script"
echo "  after login if the XFCE startup order starts it before xfwm4 is ready."
