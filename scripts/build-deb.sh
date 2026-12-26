#!/usr/bin/env bash
# Build an installable Lemrinux Debian package for Ubuntu 24.04 / Linux Mint
# 22.x (amd64, FFmpeg 6 libraries). Produces dist/Lemrinux-v<version>-Linux.deb.
#
# Layout:
#   /usr/lib/lemrinux/             application, viewer, libplayfair.so, adb,
#                                  lemrinux-apt-update helper
#   /usr/bin/lemrinux              launcher symlink
#   /usr/bin/lemrinux-setup-blur   X11 picom blur setup helper
#   /usr/share/lemrinux/           picom configuration
#   /usr/share/keyrings/           APT archive signing keyring
#   /etc/apt/sources.list.d/       signed Lemrinux APT repository source
#   /usr/share/{applications,icons,doc}/...
#
# Run: bash scripts/build-deb.sh
# Environment overrides:
#   OUT_DIR=/path       output folder (default: <repo>/dist)
#   PACKAGE_VERSION=x   Debian version (default: <Debian version of Cargo version>-1)
set -Eeuo pipefail
umask 022

SELF_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
ROOT=$(cd "$SELF_DIR/.." && pwd)
cd "$ROOT"

VERSION=$(sed -n 's/^version = "\([^"]*\)"/\1/p' Cargo.toml | head -n 1)
[ -n "$VERSION" ] || { echo "could not read version from Cargo.toml" >&2; exit 1; }
# SemVer prereleases use `~` in Debian versions so 2.6.0~beta.1 sorts before
# 2.6.0; hyphens in prerelease identifiers become dots.
DEBIAN_UPSTREAM="${VERSION%%-*}"
if [[ "$VERSION" == *-* ]]; then
  PRERELEASE="${VERSION#*-}"
  DEBIAN_UPSTREAM="${DEBIAN_UPSTREAM}~${PRERELEASE//-/.}"
fi
PACKAGE_VERSION="${PACKAGE_VERSION:-${DEBIAN_UPSTREAM}-1}"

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
  packaging/apt/lemrinux.sources \
  packaging/apt/lemrinux-archive-keyring.gpg \
  packaging/debian/copyright \
  packaging/debian/changelog \
  packaging/debian/postinst \
  packaging/debian/postrm \
  packaging/debian/lemrinux-apt-update \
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

WORK=$(mktemp -d "${TMPDIR:-/tmp}/lemrinux-deb.XXXXXX")
cleanup() { rm -rf "$WORK"; }
trap cleanup EXIT
PKG="$WORK/lemrinux"
mkdir -p "$PKG/DEBIAN" \
         "$PKG/usr/bin" \
         "$PKG/usr/lib/lemrinux/platform-tools" \
         "$PKG/etc/apt/sources.list.d" \
         "$PKG/usr/share/applications" \
         "$PKG/usr/share/icons/hicolor/256x256/apps" \
         "$PKG/usr/share/keyrings" \
         "$PKG/usr/share/lemrinux" \
         "$PKG/usr/share/doc/lemrinux"

install -m 0755 target/release/Lemrinux "$PKG/usr/lib/lemrinux/Lemrinux"
ln -s ../lib/lemrinux/Lemrinux "$PKG/usr/bin/lemrinux"
install -m 0755 target/release/lemrinux-phone-viewer \
  "$PKG/usr/lib/lemrinux/lemrinux-phone-viewer"
install -m 0755 platform-tools/adb "$PKG/usr/lib/lemrinux/platform-tools/adb"
install -m 0644 platform-tools/NOTICE.txt \
  "$PKG/usr/lib/lemrinux/platform-tools/NOTICE.txt"
install -m 0755 packaging/debian/lemrinux-apt-update \
  "$PKG/usr/lib/lemrinux/lemrinux-apt-update"
sh -n "$PKG/usr/lib/lemrinux/lemrinux-apt-update"
install -m 0644 packaging/apt/lemrinux-archive-keyring.gpg \
  "$PKG/usr/share/keyrings/lemrinux-archive-keyring.gpg"
install -m 0644 packaging/apt/lemrinux.sources \
  "$PKG/etc/apt/sources.list.d/lemrinux.sources"
printf '%s\n' /etc/apt/sources.list.d/lemrinux.sources > "$PKG/DEBIAN/conffiles"
chmod 0644 "$PKG/DEBIAN/conffiles"

# FairPlay helper loaded at runtime via find_native() next to the executable.
P=LemrinuxDev/resources/native/playfair
gcc -O2 -fPIC -shared -w -D'__declspec(x)=' -o "$PKG/usr/lib/lemrinux/libplayfair.so" \
  "$P/export.c" "$P/playfair.c" "$P/omg_hax.c" "$P/hand_garble.c" \
  "$P/modified_md5.c" "$P/sap_hash.c"
chmod 0755 "$PKG/usr/lib/lemrinux/libplayfair.so"

install -m 0755 scripts/setup-x11-blur.sh "$PKG/usr/bin/lemrinux-setup-blur"
install -m 0644 scripts/lemrinux-picom.conf \
  "$PKG/usr/share/lemrinux/lemrinux-picom.conf"
install -m 0644 packaging/lemrinux.desktop \
  "$PKG/usr/share/applications/lemrinux.desktop"
install -m 0644 LemrinuxDev/resources/assets/logo-256.png \
  "$PKG/usr/share/icons/hicolor/256x256/apps/lemrinux.png"

install -m 0644 LICENSE "$PKG/usr/share/doc/lemrinux/LICENSE"
install -m 0644 README.md "$PKG/usr/share/doc/lemrinux/README.md"
install -m 0644 LemrinuxDev/docs/rust/THIRD_PARTY.md \
  "$PKG/usr/share/doc/lemrinux/THIRD_PARTY.md"
install -m 0644 "$P/LICENSE.md" \
  "$PKG/usr/share/doc/lemrinux/playfair-LICENSE.md"
install -m 0644 LemrinuxDev/resources/third_party/scrcpy/LICENSE \
  "$PKG/usr/share/doc/lemrinux/scrcpy-LICENSE"
install -m 0644 docs/privacy.html "$PKG/usr/share/doc/lemrinux/privacy.html"
install -m 0644 platform-tools/NOTICE.txt \
  "$PKG/usr/share/doc/lemrinux/adb-NOTICE.txt"
install -m 0644 packaging/debian/copyright \
  "$PKG/usr/share/doc/lemrinux/copyright"
gzip -9nc packaging/debian/changelog \
  > "$PKG/usr/share/doc/lemrinux/changelog.Debian.gz"
chmod 0644 "$PKG/usr/share/doc/lemrinux/changelog.Debian.gz"

install -m 0755 packaging/debian/postinst "$PKG/DEBIAN/postinst"
install -m 0755 packaging/debian/postrm "$PKG/DEBIAN/postrm"

INSTALLED_SIZE=$(du -sk --exclude=DEBIAN "$PKG" | cut -f1)
DEPENDS="libc6 (>= 2.39), libgcc-s1, libpulse0, libfontconfig1, libusb-1.0-0, libavutil58, libavcodec60, libswscale7, libswresample4, curl, ca-certificates, pkexec, libgl1, libegl1, libx11-6, libxext6, libxfixes3, libxrender1, libxcursor1, libxi6, libxrandr2, libxkbcommon0, libxkbcommon-x11-0"
RECOMMENDS="xclip | xsel, zenity | kdialog, tesseract-ocr, tesseract-ocr-eng, libsecret-tools, usbmuxd, libimobiledevice-utils, picom, intel-media-va-driver | i965-va-driver | mesa-va-drivers"

cat > "$PKG/DEBIAN/control" <<EOF
Package: lemrinux
Version: $PACKAGE_VERSION
Architecture: amd64
Maintainer: Bouhali Lyes <matoub3100@gmail.com>
Installed-Size: $INSTALLED_SIZE
Depends: $DEPENDS
Recommends: $RECOMMENDS
Section: utils
Priority: optional
Homepage: https://github.com/yaya0631/lemrinux
Description: phone screen mirroring and control for Linux
 Lemrinux mirrors Android, iPhone and iPad screens from a Linux desktop
 over USB or Wi-Fi. It provides a Rust and Slint desktop interface with
 FFmpeg/VAAPI video decoding, PulseAudio audio, Android control through
 adb and scrcpy, AirPlay receiver support and experimental Apple USB
 workflows.
 .
 Lemrinux is a native Linux screen-mirroring application. This package bundles the
 official Google adb platform-tools, the FairPlay helper library, the
 X11 picom blur setup helper, icons, desktop entry, documentation and
 license notices. It configures the signed Lemrinux APT repository so
 updates can be installed from the app with administrator authorization.
EOF
chmod 0644 "$PKG/DEBIAN/control"

(
  cd "$PKG"
  find . -path ./DEBIAN -prune -o -type f -print0 \
    | sort -z \
    | xargs -0 md5sum \
    | sed 's|  \./|  |'
) > "$PKG/DEBIAN/md5sums"
chmod 0644 "$PKG/DEBIAN/md5sums"

OUT="$OUT_DIR/Lemrinux-v${VERSION}-Linux.deb"
TMP_OUT="$WORK/out.deb"
echo "==> packaging Lemrinux $PACKAGE_VERSION"
dpkg-deb --root-owner-group -Zxz -b "$PKG" "$TMP_OUT" >/dev/null
mv -f "$TMP_OUT" "$OUT"

# Verify the package metadata, payload and desktop entry.
dpkg-deb --info "$OUT" >/dev/null
mkdir -p "$WORK/extract"
dpkg-deb -x "$OUT" "$WORK/extract"
[ -x "$WORK/extract/usr/lib/lemrinux/Lemrinux" ]
[ -x "$WORK/extract/usr/lib/lemrinux/lemrinux-phone-viewer" ]
[ -x "$WORK/extract/usr/lib/lemrinux/platform-tools/adb" ]
[ -f "$WORK/extract/usr/lib/lemrinux/libplayfair.so" ]
[ -x "$WORK/extract/usr/lib/lemrinux/lemrinux-apt-update" ]
[ -f "$WORK/extract/usr/share/keyrings/lemrinux-archive-keyring.gpg" ]
[ -f "$WORK/extract/etc/apt/sources.list.d/lemrinux.sources" ]
mkdir -p "$WORK/control"
dpkg-deb -e "$OUT" "$WORK/control"
grep -qx /etc/apt/sources.list.d/lemrinux.sources "$WORK/control/conffiles"
[ -x "$WORK/extract/usr/bin/lemrinux-setup-blur" ]
[ "$(readlink "$WORK/extract/usr/bin/lemrinux")" = "../lib/lemrinux/Lemrinux" ]
[ -f "$WORK/extract/usr/share/applications/lemrinux.desktop" ]
[ -f "$WORK/extract/usr/share/icons/hicolor/256x256/apps/lemrinux.png" ]
[ -f "$WORK/extract/usr/share/lemrinux/lemrinux-picom.conf" ]
desktop-file-validate "$WORK/extract/usr/share/applications/lemrinux.desktop"
if ldd "$WORK/extract/usr/lib/lemrinux/Lemrinux" | grep -q 'not found'; then
  echo "unresolved shared library in packaged Lemrinux:" >&2
  ldd "$WORK/extract/usr/lib/lemrinux/Lemrinux" | grep 'not found' >&2
  exit 1
fi

echo
echo "Built $OUT"
ls -lh "$OUT"
sha256sum "$OUT"
echo "Install with: sudo apt install '$OUT'"
