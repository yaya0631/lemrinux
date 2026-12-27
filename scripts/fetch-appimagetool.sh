#!/usr/bin/env bash
# Fetch the pinned official appimagetool AppImage used to package Lemrinux.
# appimagetool embeds AppImage update information (-u) and generates the
# matching .zsync file when zsyncmake (Ubuntu package: zsync) is installed.
set -Eeuo pipefail

SELF_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
ROOT=$(cd "$SELF_DIR/.." && pwd)
cd "$ROOT"

for cmd in curl sha256sum; do
  command -v "$cmd" >/dev/null 2>&1 || {
    echo "fetch-appimagetool: required command not found: $cmd" >&2
    exit 1
  }
done

TOOL_VERSION="1.9.1"
TOOL_URL="https://github.com/AppImage/appimagetool/releases/download/${TOOL_VERSION}/appimagetool-x86_64.AppImage"
TOOL_SHA256="ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0"
TOOL="$ROOT/.cache/appimagetool-x86_64.AppImage"

verify_pinned() {
  local file="$1" expected="$2"
  printf '%s  %s\n' "$expected" "$file" | sha256sum -c - >/dev/null 2>&1
}

if [ -x "$TOOL" ] && verify_pinned "$TOOL" "$TOOL_SHA256"; then
  echo "appimagetool $TOOL_VERSION already present"
  exit 0
fi

echo "==> downloading official appimagetool $TOOL_VERSION"
mkdir -p "$ROOT/.cache"
rm -f "$TOOL.part"
curl -fL --retry 3 -o "$TOOL.part" "$TOOL_URL"
verify_pinned "$TOOL.part" "$TOOL_SHA256" ||
  { echo "fetch-appimagetool: checksum mismatch" >&2; rm -f "$TOOL.part"; exit 1; }
chmod 0755 "$TOOL.part"
mv -f "$TOOL.part" "$TOOL"
echo "appimagetool $TOOL_VERSION ready: $TOOL"
