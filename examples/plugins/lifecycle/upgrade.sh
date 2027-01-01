#!/usr/bin/env bash
# Build a local studio v2 fixture from the shared v1 example. Never touch v1.
set -euo pipefail
source_dir="$(cd "$(dirname "$0")/../studio" && pwd)"
dest="${1:?pass a new directory for studio v2}"
mkdir "$dest"
cp "$source_dir/view.js" "$dest/"
if [[ -d "$source_dir/skills" ]]; then cp -R "$source_dir/skills" "$dest/"; fi
jq '.version = "2.0.0" | .data.version = 2 |
    .data.fields.label = "string" | .data.initial.label = "New palette" |
    .migrations = [{from:1,add:{label:"Imported palette"}}]' \
    "$source_dir/manifest.json" > "$dest/manifest.json"
# Preserve the additional state field on subsequent writes.
sed 's/host.set({ swatches })/host.set({ ...host.get(), swatches })/' \
    "$source_dir/main.js" > "$dest/main.js"
