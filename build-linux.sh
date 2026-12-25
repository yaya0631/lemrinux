#!/usr/bin/env bash
# Linux Mint / Ubuntu build for the port: portable crates, the FFmpeg
# decoder, and the stage-2 phone viewer.
set -euo pipefail
cd "$(dirname "$0")"
sudo apt update
sudo apt install -y cargo-1.97 rustc-1.97 gcc pkg-config curl unzip adb xvfb \
  android-sdk-platform-tools-common \
  libpulse-dev \
  libavcodec-dev libavformat-dev libavutil-dev libswscale-dev libswresample-dev \
  libfontconfig1-dev libfreetype-dev libxkbcommon-dev libxkbcommon-x11-dev \
  libgl1-mesa-dev libx11-dev libxcomposite-dev libxext-dev \
  libxcursor-dev libxrandr-dev libxi-dev \
  tesseract-ocr tesseract-ocr-eng xclip xsel zenity \
  libsecret-tools usbmuxd libimobiledevice-utils libusb-1.0-0-dev \
  intel-media-va-driver i965-va-driver mesa-va-drivers picom
export PATH=/usr/lib/rust-1.97/bin:$PATH

P=LemrinuxDev/resources/native/playfair
gcc -O2 -fPIC -shared -w -D'__declspec(x)=' -o $P/libplayfair.so \
  $P/{export,playfair,omg_hax,hand_garble,modified_md5,sap_hash}.c

S=LemrinuxDev/resources/third_party/scrcpy
F=scrcpy-server-v5.0.1
[ -f $S/$F ] || curl -fL -o $S/$F https://github.com/Genymobile/scrcpy/releases/download/v5.0.1/$F
(cd $S && grep " $F\$" SHA256SUMS.txt | sha256sum -c -)

# Official Google platform-tools (adb 37.0.1). Mint's apt adb 34 has mDNS
# stubs, so QR pairing needs this adb for host:mdns:* discovery. The bytes
# are pinned by size and SHA-256; it lives next to the checkout's binary so
# find_adb() picks it before the apt one.
PT_ZIP=.cache/platform-tools_r37.0.1-linux.zip
PT_URL=https://dl.google.com/android/repository/platform-tools_r37.0.1-linux.zip
PT_SIZE=9054187
PT_SHA256=d230f13842f60f782a8645f9c813f8f845bf36089ea7289f28c48f17979313f1
mkdir -p .cache
if [ ! -f "$PT_ZIP" ] || [ "$(stat -c %s "$PT_ZIP")" != "$PT_SIZE" ]; then
  curl -fL --retry 3 -o "$PT_ZIP.part" "$PT_URL"
  mv "$PT_ZIP.part" "$PT_ZIP"
fi
[ "$(stat -c %s "$PT_ZIP")" = "$PT_SIZE" ] || { echo "platform-tools zip: wrong size" >&2; exit 1; }
echo "$PT_SHA256  $PT_ZIP" | sha256sum -c -
if [ ! -x platform-tools/adb ]; then
  unzip -o -q "$PT_ZIP" platform-tools/adb platform-tools/NOTICE.txt -d .
  chmod +x platform-tools/adb
fi
./platform-tools/adb version

cargo test -p lemrinux-core -p lemrinux-video -p lemrinux-android -p lemrinux-audio -p lemrinux-airplay -p lemrinux-apple
cargo test -p lemrinux-phone-viewer
cargo build -p lemrinux-phone-viewer
cargo test -p lemrinux-app
cargo build -p lemrinux-app

# No phone needed: run the real app with the recorded stream for a few
# seconds and check its log shows the picture.
FIXTURE=apps/desktop/tests/fixtures/android/synthetic-h264-360x640.scrcpy
SMOKE=$(mktemp -d)
mkdir -p "$SMOKE/data" "$SMOKE/config"
printf '%s\n' '{"platform":"android","rememberPlatform":true,"lang":"en","theme":"dark"}' > "$SMOKE/prefs.json"
XDG_DATA_HOME="$SMOKE/data" XDG_CONFIG_HOME="$SMOKE/config" \
  LEMRINUX_PREFS="$SMOKE/prefs.json" LEMRINUX_ANDROID_FIXTURE="$PWD/$FIXTURE" \
  xvfb-run -a -s "-screen 0 1280x900x24 +extension GLX" \
  timeout 15s env LIBGL_ALWAYS_SOFTWARE=1 target/debug/Lemrinux >/dev/null 2>&1 || true
grep -q "video: first picture 360x640" \
  "$SMOKE/data/Lemrinux-Next/logs/lemrinux-next-v25.log"
rm -rf "$SMOKE"

echo
echo "For real Liquid Glass backdrop blur on X11, run once in your desktop session:"
echo "  ./scripts/setup-x11-blur.sh"
echo "It configures picom v10+ (dual_kawase), its autostart entry, and turns"
echo "off xfwm4's built-in compositor on XFCE so picom can replace it."
echo
echo "Built. To run Lemrinux with a real phone (USB debugging on, cable plugged in):"
echo "  target/debug/Lemrinux"
echo "To replay the recording in the app window:"
echo "  LEMRINUX_ANDROID_FIXTURE=$FIXTURE target/debug/Lemrinux"
echo
echo "If the phone is not listed, check 'adb devices' and accept the"
echo "USB debugging prompt on the phone."
echo
echo "Files: the Files drawer (Android) uploads picked files and whole folders"
echo "into the open folder, with progress and cancel. See docs/linux-files.md"
echo "(Android 11+ blocks Android/data and Android/obb for USB tools)."
echo
echo "For iPhone/iPad (Apple Driver, Lemrinux Studio over USB, AirPlay) see:"
echo "  docs/linux-apple.md (udev rule, idevicepair pair, ufw, packages)."
