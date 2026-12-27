#!/usr/bin/env bash
# Product release invariants for Lemrinux. Runs in CI on every push and before
# publishing a release. Checks that the Cargo version, Debian changelog,
# CHANGELOG.md notes, APT metadata/keyring and (optionally) release tag agree.
#
# Usage: bash scripts/check-release-metadata.sh [tag]
#   tag is optional; when given it must equal v<Cargo version>.
set -Eeuo pipefail

SELF_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
ROOT=$(cd "$SELF_DIR/.." && pwd)
cd "$ROOT"

VERSION=$(sed -n 's/^version = "\([^"]*\)"$/\1/p' Cargo.toml | head -n 1)
[ -n "$VERSION" ] || { echo "Cargo.toml: missing workspace version" >&2; exit 1; }
[[ "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] ||
  { echo "Cargo.toml: '$VERSION' is not SemVer" >&2; exit 1; }

DEBIAN_UPSTREAM="${VERSION%%-*}"
if [[ "$VERSION" == *-* ]]; then
  PRERELEASE="${VERSION#*-}"
  DEBIAN_UPSTREAM="${DEBIAN_UPSTREAM}~${PRERELEASE//-/.}"
fi
DEBIAN_VERSION="${DEBIAN_UPSTREAM}-1"

TOP=$(head -n 1 packaging/debian/changelog)
if [[ "$TOP" != "lemrinux ($DEBIAN_VERSION) "* ]]; then
  echo "packaging/debian/changelog: top entry is '$TOP'" >&2
  echo "expected: lemrinux ($DEBIAN_VERSION) unstable; urgency=medium" >&2
  exit 1
fi
if ! [[ "$TOP" =~ ^lemrinux\ \([^\)]+\)\ [a-z-]+\;\ urgency= ]]; then
  echo "packaging/debian/changelog: malformed top entry '$TOP'" >&2
  exit 1
fi

if ! grep -q "^## $VERSION[ (]" CHANGELOG.md; then
  echo "CHANGELOG.md: missing '## $VERSION' section" >&2
  exit 1
fi
bash scripts/changelog-notes.sh "$VERSION" | grep -q '[^[:space:]]' ||
  { echo "CHANGELOG.md: release notes for $VERSION are empty" >&2; exit 1; }

grep -qx 'Types: deb' packaging/apt/lemrinux.sources &&
  grep -qx 'URIs: https://yaya0631.github.io/lemrinux/apt' packaging/apt/lemrinux.sources &&
  grep -qx 'Suites: stable beta' packaging/apt/lemrinux.sources &&
  grep -qx 'Architectures: amd64' packaging/apt/lemrinux.sources &&
  grep -qx 'Signed-By: /usr/share/keyrings/lemrinux-archive-keyring.gpg' packaging/apt/lemrinux.sources ||
  { echo "packaging/apt/lemrinux.sources: unexpected APT source metadata" >&2; exit 1; }

FINGERPRINT=$(tr -d '[:space:]' < packaging/apt/fingerprint.txt)
[[ "$FINGERPRINT" =~ ^[0-9A-F]{40}$ ]] ||
  { echo "packaging/apt/fingerprint.txt: not a 40-character key fingerprint" >&2; exit 1; }
KEY_FPR=$(gpg --batch --with-colons --show-keys packaging/apt/lemrinux-archive-keyring.gpg 2>/dev/null |
  awk -F: '$1 == "fpr" { print $10; exit }')
[ "$KEY_FPR" = "$FINGERPRINT" ] ||
  { echo "packaging/apt/lemrinux-archive-keyring.gpg does not match fingerprint.txt" >&2; exit 1; }

grep -Fq 'APT_URL="https://yaya0631.github.io/lemrinux/apt"' scripts/install.sh &&
  grep -Fq "EXPECTED_FINGERPRINT=\"$FINGERPRINT\"" scripts/install.sh &&
  grep -Fq 'KEYRING_PATH="/usr/share/keyrings/lemrinux-archive-keyring.gpg"' scripts/install.sh &&
  grep -Fq 'SOURCES_PATH="/etc/apt/sources.list.d/lemrinux.sources"' scripts/install.sh &&
  grep -Fq 'curl -fsSL https://yaya0631.github.io/lemrinux/install.sh | sudo bash' scripts/install.sh ||
  { echo "scripts/install.sh: repository URL, fingerprint, paths or install command mismatch" >&2; exit 1; }

INSTALLER_SOURCES=$(awk '/<<.LEMRINUX_SOURCES./{f=1;next} f && /^LEMRINUX_SOURCES$/{exit} f' scripts/install.sh)
SOURCES_FILE=$(< packaging/apt/lemrinux.sources)
[ "$INSTALLER_SOURCES" = "$SOURCES_FILE" ] ||
  { echo "scripts/install.sh: embedded APT source does not match packaging/apt/lemrinux.sources" >&2; exit 1; }

[ -s packaging/pages/index.html ] &&
  grep -Fq 'curl -fsSL https://yaya0631.github.io/lemrinux/install.sh | sudo bash' packaging/pages/index.html &&
  grep -Fq '@FINGERPRINT@' packaging/pages/index.html ||
  { echo "packaging/pages/index.html: missing install command or fingerprint placeholder" >&2; exit 1; }

APPIMAGE_UPDATE_INFO='gh-releases-zsync|yaya0631|lemrinux|latest|Lemrinux-*-Linux.AppImage.zsync'
grep -Fq "UPDATE_INFO=\"$APPIMAGE_UPDATE_INFO\"" scripts/build-appimage.sh &&
  grep -Fq -- '-u "$UPDATE_INFO"' scripts/build-appimage.sh &&
  grep -Fq 'fetch-appimagetool.sh' scripts/build-appimage.sh &&
  grep -Fq 'zsyncmake' scripts/build-appimage.sh &&
  grep -Fq 'bash scripts/fetch-appimagetool.sh' .github/workflows/release.yml &&
  grep -Fq "gh-releases-zsync|yaya0631|lemrinux|latest|Lemrinux-*-Linux.AppImage.zsync" .github/workflows/release.yml &&
  grep -Fq -- '--appimage-updateinformation' .github/workflows/release.yml &&
  grep -Fq '"Lemrinux-v${VERSION}-Linux.AppImage.zsync"' .github/workflows/release.yml &&
  grep -Fq '"dist/Lemrinux-v${VERSION}-Linux.AppImage.zsync"' .github/workflows/release.yml ||
  { echo "AppImage update metadata (.zsync) is not wired consistently across build and release workflow" >&2; exit 1; }

sh -n packaging/debian/lemrinux-apt-update
sh -n packaging/debian/postinst
sh -n packaging/debian/postrm
for script in scripts/build-deb.sh scripts/build-appimage.sh scripts/build-tarball.sh \
  scripts/fetch-platform-tools.sh scripts/fetch-appimagetool.sh scripts/build-apt-repo.sh scripts/build-site.sh \
  scripts/install.sh scripts/changelog-notes.sh scripts/check-release-metadata.sh; do
  bash -n "$script"
done
for script in scripts/fetch-platform-tools.sh scripts/fetch-appimagetool.sh scripts/build-site.sh scripts/install.sh; do
  [ -x "$script" ] || { echo "$script: not executable" >&2; exit 1; }
done

if [ "${1:-}" != "" ] && [ "$1" != "v$VERSION" ]; then
  echo "release tag '$1' does not match Cargo version v$VERSION" >&2
  exit 1
fi

echo "release metadata OK: Lemrinux $VERSION (Debian $DEBIAN_VERSION, key $FINGERPRINT)"
