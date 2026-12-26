#!/usr/bin/env bash
# Build a portable Lemrinux tarball for Linux. Produces
# dist/Lemrinux-v<version>-Linux.tar.gz, matching the updater's tarball layout:
# root/usr/bin/Lemrinux with libplayfair.so, adb platform-tools, viewer, blur
# helper, icons, desktop entry, documentation and license notices.
#
# Run: bash scripts/build-tarball.sh
# Environment overrides:
#   OUT_DIR=/path       output folder (default: <repo>/dist)
set -Eeuo pipefail
umask 022

SELF_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
ROOT=$(cd "$SELF_DIR/.." && pwd)
cd "$ROOT"

VERSION=$(sed -n 's/^version = "\([^"]*\)"/\1/p' Cargo.toml | head -n 1)
[ -n "$VERSION" ] || { echo "could not read version from Cargo.toml" >&2; exit 1; }

bash "$ROOT/scripts/fetch-platform-tools.sh"

OUT_DIR="${OUT_DIR:-$ROOT/dist}"
mkdir -p "$OUT_DIR"
case "$OUT_DIR" in
  /*) ;;
  *) OUT_DIR="$ROOT/$OUT_DIR" ;;
esac

for f in \
  platform-tools/adb \
  platform-tools/NOTICE.txt \
  LemrinuxDev/resources/assets/logo-256.png \
  LemrinuxDev/resources/native/playfair/export.c \
  LemrinuxDev/resources/native/playfair/playfair.c \
  LemrinuxDev/resources/native/playfair/omg_hax.c \
  LemrinuxDev/resources/native/playfair/hand_garble.c \
  LemrinuxDev/resources/native/playfair/modified_md5.c \
  LemrinuxDev/resources/native/playfair/sap_hash.c \
  LemrinuxDev/resources/native/playfair/LICENSE.md \
  LemrinuxDev/resources/third_party/scrcpy/LICENSE \
  LemrinuxDev/docs/rust/THIRD_PARTY.md \
  scripts/setup-x11-blur.sh \
  scripts/lemrinux-picom.conf \
  packaging/lemrinux.desktop \
  docs/privacy.html \
  README.md \
  LICENSE; do
  [ -f "$f" ] || { echo "missing required packaging file: $f" >&2; exit 1; }
done

echo "==> building release binaries (Lemrinux $VERSION)"
cargo build --release -p lemrinux-app -p lemrinux-phone-viewer
for bin in target/release/Lemrinux target/release/lemrinux-phone-viewer; do
  [ -x "$bin" ] || { echo "missing built binary: $bin" >&2; exit 1; }
done

WORK=$(mktemp -d "${TMPDIR:-/tmp}/lemrinux-tarball.XXXXXX")
cleanup() { rm -rf "$WORK"; }
trap cleanup EXIT
BASE="lemrinux-v${VERSION}"
STAGE="$WORK/$BASE"
mkdir -p "$STAGE/usr/bin/platform-tools" \
         "$STAGE/usr/share/applications" \
         "$STAGE/usr/share/icons/hicolor/256x256/apps" \
         "$STAGE/usr/share/lemrinux" \
         "$STAGE/usr/share/doc/lemrinux"

install -m 0755 target/release/Lemrinux "$STAGE/usr/bin/Lemrinux"
install -m 0755 target/release/lemrinux-phone-viewer "$STAGE/usr/bin/lemrinux-phone-viewer"
install -m 0755 platform-tools/adb "$STAGE/usr/bin/platform-tools/adb"
install -m 0644 platform-tools/NOTICE.txt "$STAGE/usr/bin/platform-tools/NOTICE.txt"

# FairPlay helper loaded at runtime via find_native() next to the executable.
P=LemrinuxDev/resources/native/playfair
gcc -O2 -fPIC -shared -w -D'__declspec(x)=' -o "$STAGE/usr/bin/libplayfair.so" \
  "$P/export.c" "$P/playfair.c" "$P/omg_hax.c" "$P/hand_garble.c" \
  "$P/modified_md5.c" "$P/sap_hash.c"
chmod 0755 "$STAGE/usr/bin/libplayfair.so"

install -m 0755 scripts/setup-x11-blur.sh "$STAGE/usr/bin/lemrinux-setup-blur"
install -m 0644 scripts/lemrinux-picom.conf "$STAGE/usr/share/lemrinux/lemrinux-picom.conf"
install -m 0644 LemrinuxDev/resources/assets/logo-256.png \
  "$STAGE/usr/share/icons/hicolor/256x256/apps/lemrinux.png"
install -m 0644 packaging/lemrinux.desktop "$STAGE/usr/share/applications/lemrinux.desktop"

install -m 0644 LICENSE "$STAGE/usr/share/doc/lemrinux/LICENSE"
install -m 0644 README.md "$STAGE/usr/share/doc/lemrinux/README.md"
install -m 0644 LemrinuxDev/docs/rust/THIRD_PARTY.md \
  "$STAGE/usr/share/doc/lemrinux/THIRD_PARTY.md"
install -m 0644 "$P/LICENSE.md" "$STAGE/usr/share/doc/lemrinux/playfair-LICENSE.md"
install -m 0644 LemrinuxDev/resources/third_party/scrcpy/LICENSE \
  "$STAGE/usr/share/doc/lemrinux/scrcpy-LICENSE"
install -m 0644 platform-tools/NOTICE.txt "$STAGE/usr/share/doc/lemrinux/adb-NOTICE.txt"
install -m 0644 docs/privacy.html "$STAGE/usr/share/doc/lemrinux/privacy.html"

OUT="$OUT_DIR/Lemrinux-v${VERSION}-Linux.tar.gz"
TMP_OUT="$WORK/out.tar.gz"
tar -C "$WORK" \
  --sort=name --owner=0 --group=0 --numeric-owner \
  -cf - "$BASE" | gzip -9nc > "$TMP_OUT"
mv -f "$TMP_OUT" "$OUT"

# Verify the archive layout and executable bits.
tar -tzf "$OUT" >/dev/null
mkdir -p "$WORK/extract"
tar -xzf "$OUT" -C "$WORK/extract"
[ -x "$WORK/extract/$BASE/usr/bin/Lemrinux" ]
[ -x "$WORK/extract/$BASE/usr/bin/lemrinux-phone-viewer" ]
[ -x "$WORK/extract/$BASE/usr/bin/platform-tools/adb" ]
[ -f "$WORK/extract/$BASE/usr/bin/libplayfair.so" ]
[ -x "$WORK/extract/$BASE/usr/bin/lemrinux-setup-blur" ]
[ -f "$WORK/extract/$BASE/usr/share/applications/lemrinux.desktop" ]
desktop-file-validate "$WORK/extract/$BASE/usr/share/applications/lemrinux.desktop"
if ldd "$WORK/extract/$BASE/usr/bin/Lemrinux" | grep -q 'not found'; then
  echo "unresolved shared library in tarball Lemrinux:" >&2
  ldd "$WORK/extract/$BASE/usr/bin/Lemrinux" | grep 'not found' >&2
  exit 1
fi

echo
echo "Built $OUT"
ls -lh "$OUT"
sha256sum "$OUT"
echo "Run it with: $BASE/usr/bin/Lemrinux"
