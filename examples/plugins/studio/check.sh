#!/bin/sh
# Optional trusted Manager preflight script, never loaded by QuickJS.
set -eu
: "${STUDIO_READER_FILE:?provide a private file with a browse-only token}"
: "${STUDIO_INSTANCE:?choose a studio instance}"
: "${BIFROST_PLUGIN_PORT:?choose the local service port}"
export BIFROST_PLUGIN_TOKEN
BIFROST_PLUGIN_TOKEN=$(cat "$STUDIO_READER_FILE")
receipt=$("${BIFROST_BIN:-bifrost}" -p "$BIFROST_PLUGIN_PORT" plugin run "$STUDIO_INSTANCE" palette --json)
printf '%s\n' "$receipt" | jq -er 'if .output.total == 0 then "NO_ACTION" else "Swatches: \(.output.total)" end'
