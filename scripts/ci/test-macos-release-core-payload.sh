#!/usr/bin/env bash

set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
TEMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TEMP_DIR"' EXIT

CLI_ROOT="$TEMP_DIR/bifrost-v0.0.0-aarch64-apple-darwin"
APP_ROOT="$TEMP_DIR/Bifrost.app"
mkdir -p "$CLI_ROOT" "$APP_ROOT/Contents/MacOS" "$APP_ROOT/Contents/Resources"
printf 'fixture binary\n' >"$CLI_ROOT/bifrost"
printf 'fixture readme\n' >"$CLI_ROOT/README.md"
printf 'fixture binary\n' >"$APP_ROOT/Contents/MacOS/bifrost"

bash "$ROOT_DIR/scripts/ci/check-macos-release-core-payload.sh" "$CLI_ROOT/bifrost"
tar -C "$TEMP_DIR" -czf "$TEMP_DIR/bifrost.tar.gz" "$(basename "$CLI_ROOT")"
tar -C "$TEMP_DIR" -cJf "$TEMP_DIR/bifrost.tar.xz" "$(basename "$CLI_ROOT")"
bash "$ROOT_DIR/scripts/ci/check-macos-release-core-payload.sh" "$TEMP_DIR/bifrost.tar.gz"
bash "$ROOT_DIR/scripts/ci/check-macos-release-core-payload.sh" "$TEMP_DIR/bifrost.tar.xz"
bash "$ROOT_DIR/scripts/ci/check-macos-release-core-payload.sh" "$APP_ROOT"
hdiutil create -quiet -fs HFS+ -srcfolder "$APP_ROOT" "$TEMP_DIR/bifrost.dmg"
bash "$ROOT_DIR/scripts/ci/check-macos-release-core-payload.sh" "$TEMP_DIR/bifrost.dmg"

mkdir -p "$CLI_ROOT/site-packages/runtime"
printf 'dynamic runtime\n' >"$CLI_ROOT/site-packages/runtime/python3.12"
tar -C "$TEMP_DIR" -czf "$TEMP_DIR/forbidden-runtime.tar.gz" "$(basename "$CLI_ROOT")"
if bash "$ROOT_DIR/scripts/ci/check-macos-release-core-payload.sh" \
  "$TEMP_DIR/forbidden-runtime.tar.gz"; then
  echo "Core package guard accepted a bundled Python runtime" >&2
  exit 1
fi

printf 'dynamic weight\n' >"$APP_ROOT/Contents/Resources/model.safetensors"
if bash "$ROOT_DIR/scripts/ci/check-macos-release-core-payload.sh" "$APP_ROOT"; then
  echo "Core package guard accepted a bundled model weight" >&2
  exit 1
fi

if BIFROST_MACOS_CORE_MAX_BYTES=1 \
  bash "$ROOT_DIR/scripts/ci/check-macos-release-core-payload.sh" \
  "$TEMP_DIR/bifrost.tar.gz"; then
  echo "Core package guard accepted an oversized payload" >&2
  exit 1
fi

echo "PASS: macOS core release payload guard fixture"

# Exercise both release formats on the same runner without executing foreign code.
for arch in arm64 x86_64; do
  app="$TEMP_DIR/$arch/Test.app"
  sidecar="$app/Contents/Resources/resources/bin/bifrost"
  mkdir -p "$app/Contents/MacOS" "$(dirname "$sidecar")"
  cat >"$app/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
  <key>CFBundleIdentifier</key><string>test.bifrost.release</string>
  <key>CFBundleExecutable</key><string>Test</string>
  <key>CFBundlePackageType</key><string>APPL</string>
</dict></plist>
PLIST
  printf 'int strip_probe(void){return 0;} int main(void){return strip_probe();}\n' |
    clang -arch "$arch" -x c - -o "$sidecar"
  cp "$sidecar" "$app/Contents/MacOS/Test"
  nm "$sidecar" | grep '_strip_probe'
  APPLE_SIGNING_IDENTITY=- bash "$ROOT_DIR/scripts/resign-macos-app.sh" "$app"
  for exe in "$app/Contents/MacOS/Test" "$sidecar"; do
    if nm "$exe" | grep '_strip_probe'; then
      echo "Release binary still contains private symbols ($exe)" >&2
      exit 1
    fi
  done
  dmg="$TEMP_DIR/$arch.dmg"
  bash "$ROOT_DIR/scripts/package-macos-dmg.sh" "$app" "$dmg"
  expected=UDZO
  if [[ "$arch" == arm64 ]]; then expected=ULMO; fi
  actual="$(hdiutil imageinfo -plist "$dmg" | plutil -extract Format raw -)"
  if [[ "$actual" != "$expected" ]]; then
    echo "Unexpected $arch DMG format $actual, expected $expected" >&2
    exit 1
  fi
  bash "$ROOT_DIR/scripts/ci/check-macos-release-core-payload.sh" "$dmg"
done
