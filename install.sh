#!/usr/bin/env bash
# Official Lemrinux installer for Ubuntu 24.04 / Linux Mint 22.x (amd64).
#
# Adds the signed Lemrinux APT repository, verifies its signing key, refreshes
# APT and installs the lemrinux package. Once configured, normal APT manages
# the app:
#   sudo apt update
#   sudo apt install lemrinux
#
# Usage:
#   curl -fsSL https://yaya0631.github.io/lemrinux/install.sh | sudo bash
#   bash scripts/install.sh --dry-run
set -Eeuo pipefail

APT_URL="https://yaya0631.github.io/lemrinux/apt"
KEYRING_URL="$APT_URL/lemrinux-archive-keyring.gpg"
EXPECTED_FINGERPRINT="038E5A343C434A8AA7AD911EC7A0FDD8F0DADA1F"
KEYRING_PATH="/usr/share/keyrings/lemrinux-archive-keyring.gpg"
SOURCES_PATH="/etc/apt/sources.list.d/lemrinux.sources"
DRY_RUN=0

usage() {
  cat <<'USAGE'
Install Lemrinux from the official signed APT repository.

Supported systems: Ubuntu 24.04 / Linux Mint 22.x (amd64).

Usage:
  sudo bash install.sh            Add the repository and install Lemrinux
  bash install.sh --dry-run       Check the system and repository key only
  bash install.sh --help          Show this help

One-command install:
  curl -fsSL https://yaya0631.github.io/lemrinux/install.sh | sudo bash
USAGE
}

die() {
  printf 'lemrinux-install: error: %s\n' "$*" >&2
  exit 1
}

case "${1:-}" in
  "") ;;
  --dry-run) DRY_RUN=1 ;;
  --help|-h) usage; exit 0 ;;
  *) usage >&2; die "unknown option: $1" ;;
esac
[ "$#" -le 1 ] || die "unexpected extra arguments"

[ -n "${BASH_VERSION:-}" ] || die "run this installer with bash"
[ -r /etc/os-release ] || die "cannot read /etc/os-release"
# shellcheck disable=SC1091
. /etc/os-release

ARCH=$(dpkg --print-architecture 2>/dev/null || true)
[ "$ARCH" = "amd64" ] || die "Lemrinux packages are built for amd64 (found '${ARCH:-unknown}')"

SUPPORTED=0
case "${ID:-}" in
  linuxmint)
    case "${VERSION_ID:-}" in 22|22.*) SUPPORTED=1 ;; esac
    ;;
  ubuntu)
    if [ "${VERSION_ID:-}" = "24.04" ] || [ "${UBUNTU_CODENAME:-}" = "noble" ]; then SUPPORTED=1; fi
    ;;
  *)
    if [ "${UBUNTU_CODENAME:-}" = "noble" ]; then SUPPORTED=1; fi
    ;;
esac
if [ "$SUPPORTED" -ne 1 ]; then
  die "this package targets Ubuntu 24.04 / Linux Mint 22.x (amd64); for other distributions use the AppImage or tarball from https://github.com/yaya0631/lemrinux/releases"
fi

if [ "$DRY_RUN" -eq 0 ] && [ "${EUID:-$(id -u)}" -ne 0 ]; then
  die "run as root, for example: curl -fsSL https://yaya0631.github.io/lemrinux/install.sh | sudo bash"
fi

for cmd in apt-get dpkg; do
  command -v "$cmd" >/dev/null 2>&1 || die "required command not found: $cmd"
done

MISSING_PKGS=()
command -v curl >/dev/null 2>&1 || MISSING_PKGS+=(curl)
command -v gpg >/dev/null 2>&1 || MISSING_PKGS+=(gnupg)
if ! dpkg -s ca-certificates >/dev/null 2>&1; then
  MISSING_PKGS+=(ca-certificates)
fi

if [ "$DRY_RUN" -eq 1 ]; then
  echo "Dry run: no system files will be changed."
  echo "Detected: ${PRETTY_NAME:-unknown} (${ARCH})"
  if [ "${#MISSING_PKGS[@]}" -gt 0 ]; then
    echo "Would install prerequisites: ${MISSING_PKGS[*]}"
  else
    echo "Prerequisites present: curl, gpg, ca-certificates"
  fi
else
  if [ "${#MISSING_PKGS[@]}" -gt 0 ]; then
    echo "==> Installing prerequisites: ${MISSING_PKGS[*]}"
    apt-get update -o Acquire::Retries=3
    DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends "${MISSING_PKGS[@]}"
  fi
fi

TMP=$(mktemp -d "${TMPDIR:-/tmp}/lemrinux-install.XXXXXX")
trap 'rm -rf "$TMP"' EXIT
KEYRING_TMP="$TMP/lemrinux-archive-keyring.gpg"

if command -v curl >/dev/null 2>&1; then
  echo "==> Fetching Lemrinux archive keyring"
  curl --proto '=https' --tlsv1.2 -fsSL --retry 3 -o "$KEYRING_TMP" "$KEYRING_URL"
  if command -v gpg >/dev/null 2>&1; then
    FPR=$(gpg --batch --with-colons --show-keys "$KEYRING_TMP" 2>/dev/null |
      awk -F: '$1 == "fpr" { print $10; exit }')
    [ "$FPR" = "$EXPECTED_FINGERPRINT" ] ||
      die "downloaded keyring fingerprint '$FPR' does not match expected '$EXPECTED_FINGERPRINT'"
    echo "Verified key fingerprint: $FPR"
  else
    [ "$DRY_RUN" -eq 1 ] || die "gpg is required to verify the archive keyring"
    echo "Would verify key fingerprint: $EXPECTED_FINGERPRINT (after installing gnupg)"
  fi
else
  [ "$DRY_RUN" -eq 1 ] || die "curl is required to download the archive keyring"
  echo "Would fetch and verify keyring: $KEYRING_URL"
fi

if [ "$DRY_RUN" -eq 1 ]; then
  echo "Would install keyring: $KEYRING_PATH"
  echo "Would write APT source: $SOURCES_PATH"
  echo "Would run: apt-get update && apt-get install -y lemrinux"
  exit 0
fi

echo "==> Installing archive keyring and APT source"
install -d -m 0755 /usr/share/keyrings /etc/apt/sources.list.d
install -m 0644 "$KEYRING_TMP" "$KEYRING_PATH"

write_sources_file() {
  local target="$1"
  cat > "$target" <<'LEMRINUX_SOURCES'
Types: deb
URIs: https://yaya0631.github.io/lemrinux/apt
Suites: stable beta
Components: main
Architectures: amd64
Signed-By: /usr/share/keyrings/lemrinux-archive-keyring.gpg
LEMRINUX_SOURCES
}
write_sources_file "$TMP/lemrinux.sources"
install -m 0644 "$TMP/lemrinux.sources" "$SOURCES_PATH"

echo "==> Refreshing APT package lists"
apt-get update -o Acquire::Retries=3

echo "==> Installing Lemrinux"
DEBIAN_FRONTEND=noninteractive apt-get install -y lemrinux

cat <<'DONE'

Lemrinux is installed.
Future updates: sudo apt update && sudo apt upgrade lemrinux, or use the
updater inside Lemrinux. On X11 run lemrinux-setup-blur once to enable
backdrop blur.
DONE
