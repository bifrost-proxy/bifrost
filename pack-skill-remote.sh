#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
SRC_DIR="$SCRIPT_DIR/skills/bifrost"
OUT="${1:-$SCRIPT_DIR/bifrost-remote.zip}"
TMP_DIR=$(mktemp -d)

trap 'rm -rf "$TMP_DIR"' EXIT

if [[ ! -f "$SRC_DIR/SKILL.md" ]]; then
  echo "❌ Missing $SRC_DIR/SKILL.md" >&2
  exit 1
fi

mkdir -p "$TMP_DIR/bifrost"
cp -R "$SRC_DIR"/. "$TMP_DIR/bifrost/"

rm -f "$OUT"
(cd "$TMP_DIR" && zip -r "$OUT" bifrost/)

echo "✅ Created $OUT (unified skills/bifrost bundle)"
