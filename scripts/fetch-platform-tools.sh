#!/usr/bin/env bash
# Fetch Google's official Android platform-tools (adb 37.0.1) for packaging.
# The archive and extracted files are pinned by size/SHA-256 so release builds
# on clean CI runners are reproducible and never depend on a system adb.
set -Eeuo pipefail

SELF_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
ROOT=$(cd "$SELF_DIR/.." && pwd)
cd "$ROOT"

for cmd in curl unzip sha256sum install; do
  command -v "$cmd" >/dev/null 2>&1 || {
    echo "fetch-platform-tools: required command not found: $cmd" >&2
    exit 1
  }
done

PT_VERSION="37.0.1"
PT_URL="https://dl.google.com/android/repository/platform-tools_r${PT_VERSION}-linux.zip"
PT_SIZE="9054187"
PT_ZIP_SHA256="d230f13842f60f782a8645f9c813f8f845bf36089ea7289f28c48f17979313f1"
ADB_SHA256="a902be8f45c6c62e76c9efaf6947a0fa747c9cabd89a2ac8e0d16ecb30b3ed01"
NOTICE_SHA256="c29da8f704720fa1d3d802b834b86d9c023f20ae2596a8f2a4e17ed5490b17ae"
ZIP="$ROOT/.cache/platform-tools_r${PT_VERSION}-linux.zip"

verify_pinned() {
  local file="$1" expected="$2"
  printf '%s  %s\n' "$expected" "$file" | sha256sum -c - >/dev/null 2>&1
}

if [ -x platform-tools/adb ] && [ -f platform-tools/NOTICE.txt ] &&
   verify_pinned platform-tools/adb "$ADB_SHA256" &&
   verify_pinned platform-tools/NOTICE.txt "$NOTICE_SHA256"; then
  echo "platform-tools $PT_VERSION already present"
  ./platform-tools/adb version | sed -n '1,2p'
  exit 0
fi

echo "==> downloading official adb platform-tools $PT_VERSION"
mkdir -p "$ROOT/.cache" "$ROOT/platform-tools"
if ! { [ -f "$ZIP" ] && [ "$(stat -c %s "$ZIP")" = "$PT_SIZE" ] && verify_pinned "$ZIP" "$PT_ZIP_SHA256"; }; then
  rm -f "$ZIP.part"
  curl -fL --retry 3 -o "$ZIP.part" "$PT_URL"
  [ "$(stat -c %s "$ZIP.part")" = "$PT_SIZE" ] ||
    { echo "fetch-platform-tools: wrong archive size" >&2; rm -f "$ZIP.part"; exit 1; }
  verify_pinned "$ZIP.part" "$PT_ZIP_SHA256" ||
    { echo "fetch-platform-tools: archive checksum mismatch" >&2; rm -f "$ZIP.part"; exit 1; }
  mv -f "$ZIP.part" "$ZIP"
fi
verify_pinned "$ZIP" "$PT_ZIP_SHA256"

WORK=$(mktemp -d "${TMPDIR:-/tmp}/lemrinux-platform-tools.XXXXXX")
cleanup() { rm -rf "$WORK"; }
trap cleanup EXIT

unzip -o -q "$ZIP" platform-tools/adb platform-tools/NOTICE.txt -d "$WORK"
verify_pinned "$WORK/platform-tools/adb" "$ADB_SHA256" ||
  { echo "fetch-platform-tools: extracted adb checksum mismatch" >&2; exit 1; }
verify_pinned "$WORK/platform-tools/NOTICE.txt" "$NOTICE_SHA256" ||
  { echo "fetch-platform-tools: extracted NOTICE checksum mismatch" >&2; exit 1; }

install -m 0755 "$WORK/platform-tools/adb" platform-tools/adb
install -m 0644 "$WORK/platform-tools/NOTICE.txt" platform-tools/NOTICE.txt
./platform-tools/adb version | sed -n '1,2p'
