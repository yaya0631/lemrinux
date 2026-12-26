#!/usr/bin/env bash
# Publish the Lemrinux public site root (landing page and one-command installer)
# together with the signed APT repository into a gh-pages checkout.
#
# Usage: bash scripts/build-site.sh <site-root>
#   <site-root>/apt/pool/... must already contain the release .deb file(s).
# Environment:
#   GNUPGHOME and optional APT_GPG_PASSPHRASE for scripts/build-apt-repo.sh
set -Eeuo pipefail
umask 022

SELF_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
ROOT=$(cd "$SELF_DIR/.." && pwd)
SITE="${1:?usage: $0 <site-root>}"
[ -d "$SITE" ] || { echo "missing site directory: $SITE" >&2; exit 1; }
SITE=$(cd "$SITE" && pwd)
[ -d "$SITE/apt/pool" ] || { echo "missing APT pool directory: $SITE/apt/pool" >&2; exit 1; }

FINGERPRINT=$(tr -d '[:space:]' < "$ROOT/packaging/apt/fingerprint.txt")
[ -n "$FINGERPRINT" ] || { echo "missing APT signing key fingerprint" >&2; exit 1; }

bash "$ROOT/scripts/build-apt-repo.sh" "$SITE/apt"

LANDING_TMP="$SITE/.index.html.tmp"
sed "s/@FINGERPRINT@/$FINGERPRINT/g" "$ROOT/packaging/pages/index.html" > "$LANDING_TMP"
if grep -Fq '@FINGERPRINT@' "$LANDING_TMP"; then
  rm -f "$LANDING_TMP"
  echo "public landing page: unresolved @FINGERPRINT@ placeholder" >&2
  exit 1
fi
chmod 0644 "$LANDING_TMP"
mv -f "$LANDING_TMP" "$SITE/index.html"

install -m 0755 "$ROOT/scripts/install.sh" "$SITE/install.sh"

echo "public site updated under $SITE"
find "$SITE" -maxdepth 2 -type f | sort
