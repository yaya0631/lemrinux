#!/usr/bin/env bash
# Print the CHANGELOG.md section for one version, used as GitHub release notes.
# Usage: bash scripts/changelog-notes.sh <version>
set -Eeuo pipefail

SELF_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
ROOT=$(cd "$SELF_DIR/.." && pwd)
VERSION="${1:?usage: $0 <version>}"

NOTES=$(awk -v heading="## $VERSION" '
  index($0, heading) == 1 && (length($0) == length(heading) || substr($0, length(heading) + 1, 1) ~ /[ (—:-]/) {
    found = 1
    next
  }
  found && /^## / { exit }
  found { print }
' "$ROOT/CHANGELOG.md")

if [ -z "$(printf '%s' "$NOTES" | tr -d '[:space:]')" ]; then
  echo "no CHANGELOG.md section for $VERSION" >&2
  exit 1
fi
printf '%s\n' "$NOTES" | sed -e '/./,$!d'
