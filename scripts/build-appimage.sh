#!/usr/bin/env bash
# Build a self-contained Lemrinux AppImage (type 2) for Gear Lever,
# AppImageUpdate and other AppImage launchers. Produces
# dist/Lemrinux-v<version>-Linux.AppImage and its updateable .zsync metadata.
#
# The AppImage bundles the release application binary, the phone viewer,
# libplayfair.so, Google's official adb (platform-tools), icons, desktop entry,
# the X11 blur setup helper/configuration, and license notices. System runtime
# libraries (FFmpeg/VAAPI, PulseAudio, X11, Slint dependencies) remain normal
# distribution packages as documented in README.md.
#
# The AppImage embeds GitHub release update information via appimagetool -u so
# Gear Lever and AppImageUpdate can detect new releases. Generating the .zsync
# file requires zsyncmake from the distribution `zsync` package.
#
# Run: bash scripts/build-appimage.sh
# Environment overrides:
#   OUT_DIR=/path       output folder (default: <repo>/dist)
#   APPIMAGE_RUNTIME=/path/to/runtime-x86_64  use an existing type-2 runtime
set -Eeuo pipefail
umask 022

SELF_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
ROOT=$(cd "$SELF_DIR/.." && pwd)
cd "$ROOT"

VERSION=$(sed -n 's/^version = "\([^"]*\)"/\1/p' Cargo.toml | head -n 1)
[ -n "$VERSION" ] || { echo "could not read version from Cargo.toml" >&2; exit 1; }

for cmd in zsyncmake desktop-file-validate sha1sum; do
  command -v "$cmd" >/dev/null 2>&1 || {
    echo "build-appimage: required command not found: $cmd (install the 'zsync' package for zsyncmake)" >&2
    exit 1
  }
done

bash "$ROOT/scripts/fetch-platform-tools.sh"
bash "$ROOT/scripts/fetch-appimagetool.sh"
APPIMAGETOOL="$ROOT/.cache/appimagetool-x86_64.AppImage"
UPDATE_INFO="gh-releases-zsync|yaya0631|lemrinux|latest|Lemrinux-*-Linux.AppImage.zsync"

OUT_DIR="${OUT_DIR:-$ROOT/dist}"
mkdir -p "$OUT_DIR"
case "$OUT_DIR" in
  /*) ;;
  *) OUT_DIR="$ROOT/$OUT_DIR" ;;
esac

RUNTIME_URL="https://github.com/AppImage/type2-runtime/releases/download/continuous/runtime-x86_64"
# Official static type-2 runtime (fedfad5) fetched on 2026-12-25.
RUNTIME_SHA256="617aa77314d57c8b8e4fae9c3f0b35af7b30d5529cb69e98f64f92510ed98a46"
if [ -n "${APPIMAGE_RUNTIME:-}" ]; then
  RUNTIME="$APPIMAGE_RUNTIME"
else
  RUNTIME="$ROOT/.cache/appimage-runtime-x86_64"
  if [ ! -f "$RUNTIME" ]; then
    echo "==> downloading AppImage type-2 runtime"
    mkdir -p "$(dirname "$RUNTIME")"
    curl -fL --retry 3 -o "$RUNTIME.tmp" "$RUNTIME_URL"
    mv "$RUNTIME.tmp" "$RUNTIME"
  fi
  echo "$RUNTIME_SHA256  $RUNTIME" | sha256sum -c -
fi
[ -s "$RUNTIME" ] || { echo "missing AppImage runtime: $RUNTIME" >&2; exit 1; }

for f in \
  platform-tools/adb \
  platform-tools/NOTICE.txt \
  LemrinuxDev/resources/assets/logo.png \
  LemrinuxDev/resources/assets/logo-256.png \
  LemrinuxDev/resources/native/playfair/export.c \
  LemrinuxDev/resources/native/playfair/playfair.c \
  LemrinuxDev/resources/native/playfair/omg_hax.c \
  LemrinuxDev/resources/native/playfair/hand_garble.c \
  LemrinuxDev/resources/native/playfair/modified_md5.c \
  LemrinuxDev/resources/native/playfair/sap_hash.c \
  scripts/setup-x11-blur.sh \
  scripts/lemrinux-picom.conf; do
  [ -f "$f" ] || { echo "missing required packaging file: $f" >&2; exit 1; }
done

echo "==> building release binaries (Lemrinux $VERSION)"
cargo build --release -p lemrinux-app -p lemrinux-phone-viewer
for bin in target/release/Lemrinux target/release/lemrinux-phone-viewer; do
  [ -x "$bin" ] || { echo "missing built binary: $bin" >&2; exit 1; }
done

WORK=$(mktemp -d "${TMPDIR:-/tmp}/lemrinux-appimage.XXXXXX")
cleanup() { rm -rf "$WORK"; }
trap cleanup EXIT
APPDIR="$WORK/Lemrinux.AppDir"
mkdir -p "$APPDIR/usr/bin/platform-tools" \
         "$APPDIR/usr/share/applications" \
         "$APPDIR/usr/share/icons/hicolor/256x256/apps" \
         "$APPDIR/usr/share/lemrinux" \
         "$APPDIR/usr/share/doc/lemrinux"

install -m 0755 target/release/Lemrinux "$APPDIR/usr/bin/Lemrinux"
install -m 0755 target/release/lemrinux-phone-viewer "$APPDIR/usr/bin/lemrinux-phone-viewer"
install -m 0755 platform-tools/adb "$APPDIR/usr/bin/platform-tools/adb"
install -m 0644 platform-tools/NOTICE.txt "$APPDIR/usr/bin/platform-tools/NOTICE.txt"

# FairPlay helper loaded at runtime via find_native() next to the executable.
P=LemrinuxDev/resources/native/playfair
gcc -O2 -fPIC -shared -w -D'__declspec(x)=' -o "$APPDIR/usr/bin/libplayfair.so" \
  "$P/export.c" "$P/playfair.c" "$P/omg_hax.c" "$P/hand_garble.c" \
  "$P/modified_md5.c" "$P/sap_hash.c"
chmod 0755 "$APPDIR/usr/bin/libplayfair.so"

install -m 0755 scripts/setup-x11-blur.sh "$APPDIR/usr/bin/lemrinux-setup-blur"
install -m 0644 scripts/lemrinux-picom.conf "$APPDIR/usr/share/lemrinux/lemrinux-picom.conf"

install -m 0644 LemrinuxDev/resources/assets/logo.png "$APPDIR/lemrinux.png"
install -m 0644 LemrinuxDev/resources/assets/logo-256.png \
  "$APPDIR/usr/share/icons/hicolor/256x256/apps/lemrinux.png"
ln -sf lemrinux.png "$APPDIR/.DirIcon"

cat > "$APPDIR/lemrinux.desktop" <<EOF
[Desktop Entry]
Type=Application
Version=1.0
Name=Lemrinux
Comment=Phone screen mirroring for Linux
Exec=Lemrinux
Icon=lemrinux
Terminal=false
Categories=Network;RemoteAccess;
Keywords=phone;screen;mirror;android;iphone;ipad;airplay;scrcpy;
StartupWMClass=Lemrinux
X-AppImage-Name=Lemrinux
X-AppImage-Version=$VERSION
EOF
chmod 0644 "$APPDIR/lemrinux.desktop"
install -m 0644 "$APPDIR/lemrinux.desktop" "$APPDIR/usr/share/applications/lemrinux.desktop"

cat > "$APPDIR/AppRun" <<'EOF'
#!/bin/sh
HERE="$(dirname "$(readlink -f "$0")")"
case "${1:-}" in
  --setup-blur)
    shift
    exec "${HERE}/usr/bin/lemrinux-setup-blur" "$@"
    ;;
esac
export PATH="${HERE}/usr/bin:${HERE}/usr/bin/platform-tools:${PATH:-/usr/bin:/bin}"
export LD_LIBRARY_PATH="${HERE}/usr/bin${LD_LIBRARY_PATH:+:${LD_LIBRARY_PATH}}"
exec "${HERE}/usr/bin/Lemrinux" "$@"
EOF
chmod 0755 "$APPDIR/AppRun"

install -m 0644 LICENSE "$APPDIR/usr/share/doc/lemrinux/LICENSE"
[ -f LemrinuxDev/docs/rust/THIRD_PARTY.md ] && \
  install -m 0644 LemrinuxDev/docs/rust/THIRD_PARTY.md "$APPDIR/usr/share/doc/lemrinux/THIRD_PARTY.md"
[ -f "$P/LICENSE.md" ] && install -m 0644 "$P/LICENSE.md" "$APPDIR/usr/share/doc/lemrinux/playfair-LICENSE.md"
[ -f LemrinuxDev/resources/third_party/scrcpy/LICENSE ] && \
  install -m 0644 LemrinuxDev/resources/third_party/scrcpy/LICENSE "$APPDIR/usr/share/doc/lemrinux/scrcpy-LICENSE"
[ -f docs/privacy.html ] && install -m 0644 docs/privacy.html "$APPDIR/usr/share/doc/lemrinux/privacy.html"
install -m 0644 platform-tools/NOTICE.txt "$APPDIR/usr/share/doc/lemrinux/adb-NOTICE.txt"

OUT_NAME="Lemrinux-v${VERSION}-Linux.AppImage"
OUT="$OUT_DIR/$OUT_NAME"
ZSYNC_OUT="$OUT.zsync"
STAGE="$WORK/output"
mkdir -p "$STAGE"
(
  cd "$STAGE"
  ARCH=x86_64 APPIMAGE_EXTRACT_AND_RUN=1 "$APPIMAGETOOL" \
    --no-appstream \
    --runtime-file "$RUNTIME" \
    -u "$UPDATE_INFO" \
    "$APPDIR" "$STAGE/$OUT_NAME"
)
[ -x "$STAGE/$OUT_NAME" ] || { echo "appimagetool did not create $OUT_NAME" >&2; exit 1; }
[ -s "$STAGE/$OUT_NAME.zsync" ] ||
  { echo "appimagetool did not create $OUT_NAME.zsync; is zsyncmake installed?" >&2; exit 1; }
mv -f "$STAGE/$OUT_NAME" "$OUT"
mv -f "$STAGE/$OUT_NAME.zsync" "$ZSYNC_OUT"

# Verify embedded update information, the generated zsync metadata, and the
# appended filesystem from the final AppImage.
"$OUT" --appimage-offset >/dev/null
EMBEDDED_UPDATE_INFO=$("$OUT" --appimage-updateinformation)
[ "$EMBEDDED_UPDATE_INFO" = "$UPDATE_INFO" ] ||
  { echo "AppImage update information mismatch: '$EMBEDDED_UPDATE_INFO'" >&2; exit 1; }
grep -aFx "Filename: $OUT_NAME" "$ZSYNC_OUT" >/dev/null ||
  { echo "zsync Filename mismatch" >&2; exit 1; }
ACTUAL_SIZE=$(stat -c %s "$OUT")
grep -aFx "Length: $ACTUAL_SIZE" "$ZSYNC_OUT" >/dev/null ||
  { echo "zsync Length mismatch" >&2; exit 1; }
ACTUAL_SHA1=$(sha1sum "$OUT" | awk '{print $1}')
grep -aFx "SHA-1: $ACTUAL_SHA1" "$ZSYNC_OUT" >/dev/null ||
  { echo "zsync SHA-1 mismatch" >&2; exit 1; }

mkdir -p "$WORK/extract"
(
  cd "$WORK/extract"
  "$OUT" --appimage-extract >/dev/null
  [ -x squashfs-root/AppRun ]
  [ -x squashfs-root/usr/bin/Lemrinux ]
  [ -x squashfs-root/usr/bin/platform-tools/adb ]
  [ -x squashfs-root/usr/bin/lemrinux-setup-blur ]
  [ -f squashfs-root/usr/bin/libplayfair.so ]
  [ -f squashfs-root/lemrinux.desktop ]
  [ -f squashfs-root/lemrinux.png ]
  [ "$(readlink squashfs-root/.DirIcon)" = "lemrinux.png" ]
  desktop-file-validate squashfs-root/lemrinux.desktop
)

echo
echo "Built $OUT"
echo "Built $ZSYNC_OUT"
echo "Update information: $EMBEDDED_UPDATE_INFO"
ls -lh "$OUT" "$ZSYNC_OUT"
sha256sum "$OUT" "$ZSYNC_OUT"
echo "Install it with Gear Lever (Open/Add AppImage), or run:"
echo "  chmod +x '$OUT' && '$OUT'"
