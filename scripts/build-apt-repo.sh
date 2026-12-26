#!/usr/bin/env bash
# Build the signed APT repository under <apt-root> from every .deb in
# <apt-root>/pool. Final releases go to the stable suite; prereleases (Debian
# versions containing `~`) go to the beta suite, which is marked NotAutomatic
# so stable installations don't switch channel by accident.
#
# Usage: bash scripts/build-apt-repo.sh <apt-root>
# Environment:
#   APT_GPG_PASSPHRASE   passphrase for the signing key (if protected)
#   LEMRINUX_APT_KEY     key fingerprint override (default: packaging/apt/fingerprint.txt)
#   GNUPGHOME            GnuPG home containing the matching secret key
set -Eeuo pipefail
umask 022

SELF_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
ROOT=$(cd "$SELF_DIR/.." && pwd)
APT_ROOT="${1:?usage: $0 <apt-root>}"
mkdir -p "$APT_ROOT"
APT_ROOT=$(cd "$APT_ROOT" && pwd)

[ -d "$APT_ROOT/pool" ] || { echo "missing pool directory: $APT_ROOT/pool" >&2; exit 1; }
FINGERPRINT="${LEMRINUX_APT_KEY:-$(tr -d '[:space:]' < "$ROOT/packaging/apt/fingerprint.txt")}"
[ -n "$FINGERPRINT" ] || { echo "missing APT signing key fingerprint" >&2; exit 1; }
KEYRING="$ROOT/packaging/apt/lemrinux-archive-keyring.gpg"
[ -s "$KEYRING" ] || { echo "missing public keyring: $KEYRING" >&2; exit 1; }

WORK=$(mktemp -d "${TMPDIR:-/tmp}/lemrinux-apt-repo.XXXXXX")
cleanup() { rm -rf "$WORK"; }
trap cleanup EXIT

for suite in stable beta; do
  mkdir -p "$WORK/$suite/pool" "$APT_ROOT/dists/$suite/main/binary-amd64"
done

shopt -s nullglob globstar
for deb in "$APT_ROOT"/pool/**/*.deb; do
  rel="${deb#"$APT_ROOT"/}"
  package=$(dpkg-deb -f "$deb" Package)
  version=$(dpkg-deb -f "$deb" Version)
  arch=$(dpkg-deb -f "$deb" Architecture)
  [ "$package" = "lemrinux" ] || { echo "unexpected package '$package' in $deb" >&2; exit 1; }
  [ "$arch" = "amd64" ] || { echo "unexpected architecture '$arch' in $deb" >&2; exit 1; }
  [ -n "$version" ] || { echo "package has no version: $deb" >&2; exit 1; }
  case "$version" in
    *~*) suite=beta ;;
    *) suite=stable ;;
  esac
  mkdir -p "$WORK/$suite/$(dirname "$rel")"
  cp -l "$deb" "$WORK/$suite/$rel" 2>/dev/null || cp "$deb" "$WORK/$suite/$rel"
done
shopt -u nullglob globstar

sign_gpg() {
  if [ -n "${APT_GPG_PASSPHRASE:-}" ]; then
    printf '%s' "$APT_GPG_PASSPHRASE" |
      gpg --batch --yes --pinentry-mode loopback --passphrase-fd 0 \
        --local-user "$FINGERPRINT" "$@"
  else
    gpg --batch --yes --pinentry-mode loopback --passphrase '' \
      --local-user "$FINGERPRINT" "$@"
  fi
}

for suite in stable beta; do
  stage="$WORK/$suite"
  out="$APT_ROOT/dists/$suite"
  rm -f "$out/InRelease" "$out/Release" "$out/Release.gpg" \
    "$out/main/binary-amd64/Packages" "$out/main/binary-amd64/Packages.gz"
  mkdir -p "$out/main/binary-amd64"

  (
    cd "$stage"
    dpkg-scanpackages --multiversion pool > "$out/main/binary-amd64/Packages"
  )
  gzip -9nc "$out/main/binary-amd64/Packages" > "$out/main/binary-amd64/Packages.gz"

  description="Lemrinux APT repository (stable channel)"
  [ "$suite" = beta ] && description="Lemrinux APT repository (beta prereleases)"
  (
    cd "$out"
    apt-ftparchive \
      -o APT::FTPArchive::Release::Origin="Lemrinux" \
      -o APT::FTPArchive::Release::Label="Lemrinux" \
      -o APT::FTPArchive::Release::Suite="$suite" \
      -o APT::FTPArchive::Release::Codename="$suite" \
      -o APT::FTPArchive::Release::Architectures="amd64" \
      -o APT::FTPArchive::Release::Components="main" \
      -o APT::FTPArchive::Release::Description="$description" \
      release . > "$WORK/Release.$suite"
  )
  if [ "$suite" = beta ]; then
    printf '\nNotAutomatic: yes\nButAutomaticUpgrades: yes\n' >> "$WORK/Release.$suite"
  fi
  mv "$WORK/Release.$suite" "$out/Release"

  sign_gpg --digest-algo SHA256 --clearsign \
    -o "$out/InRelease" "$out/Release"
  sign_gpg --digest-algo SHA256 --armor --detach-sign \
    -o "$out/Release.gpg" "$out/Release"
  gpgv --keyring "$KEYRING" "$out/InRelease" >/dev/null
done

install -m 0644 "$KEYRING" "$APT_ROOT/lemrinux-archive-keyring.gpg"
sed "s/@FINGERPRINT@/$FINGERPRINT/g" "$ROOT/packaging/apt/index.html" \
  > "$APT_ROOT/index.html"
chmod 0644 "$APT_ROOT/index.html"

echo "APT repository updated under $APT_ROOT"
find "$APT_ROOT/dists" -maxdepth 4 -type f | sort
