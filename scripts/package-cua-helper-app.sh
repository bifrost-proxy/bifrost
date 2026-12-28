#!/bin/bash
set -euo pipefail

if [[ $# -lt 2 ]]; then
  echo "Usage: $0 <bifrost-cua-helper-path> <output-dir>" >&2
  exit 1
fi

HELPER_BIN="$1"
OUTPUT_DIR="$2"

if [[ ! -f "${HELPER_BIN}" || "${HELPER_BIN##*/}" != bifrost-cua-helper ]]; then
  echo "Expected the dedicated bifrost-cua-helper binary: ${HELPER_BIN}" >&2
  exit 1
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

VERSION="${BIFROST_VERSION:-}"
if [[ -z "${VERSION}" && -f "${REPO_ROOT}/Cargo.toml" ]]; then
  VERSION="$(grep -m1 '^version = ' "${REPO_ROOT}/Cargo.toml" | sed 's/version = "\(.*\)"/\1/' || true)"
fi
VERSION="${VERSION:-0.0.0}"

HELPER_APP_NAME="Bifrost Computer Use.app"
HELPER_EXECUTABLE_NAME="BifrostComputerUse"
HELPER_BUNDLE_ID="com.bifrost.computer-use"
HELPER_PROTOCOL_VERSION="${BIFROST_HELPER_PROTOCOL_VERSION:-2}"
HELPER_APP_PATH="${OUTPUT_DIR}/${HELPER_APP_NAME}"

mkdir -p "${HELPER_APP_PATH}/Contents/MacOS" "${HELPER_APP_PATH}/Contents/Resources"

cp -f "${REPO_ROOT}/assets/bifrost.icns" "${HELPER_APP_PATH}/Contents/Resources/bifrost.icns"
cp -f "${HELPER_BIN}" "${HELPER_APP_PATH}/Contents/MacOS/${HELPER_EXECUTABLE_NAME}"
chmod 755 "${HELPER_APP_PATH}/Contents/MacOS/${HELPER_EXECUTABLE_NAME}"

cat > "${HELPER_APP_PATH}/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>en</string>
  <key>CFBundleDisplayName</key>
  <string>Bifrost Computer Use</string>
  <key>CFBundleExecutable</key>
  <string>${HELPER_EXECUTABLE_NAME}</string>
  <key>CFBundleIconFile</key>
  <string>bifrost.icns</string>
  <key>CFBundleIdentifier</key>
  <string>${HELPER_BUNDLE_ID}</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>Bifrost Computer Use</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>${VERSION}</string>
  <key>CFBundleVersion</key>
  <string>${VERSION}</string>
  <key>BifrostHelperProtocolVersion</key>
  <integer>${HELPER_PROTOCOL_VERSION}</integer>
  <key>LSUIElement</key>
  <true/>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSAccessibilityUsageDescription</key>
  <string>Bifrost Computer Use requires Accessibility permission to read UI structure and perform remote keyboard and mouse actions.</string>
  <key>NSScreenCaptureUsageDescription</key>
  <string>Bifrost Computer Use requires Screen Recording permission to capture desktop and application window screenshots for remote sessions.</string>
  <key>NSAppleEventsUsageDescription</key>
  <string>Bifrost Computer Use requires Automation permission to activate applications and coordinate window focus.</string>
</dict>
</plist>
EOF

IDENTITY="${APPLE_SIGNING_IDENTITY:-}"
if [[ -z "${IDENTITY}" ]]; then
  if [[ -n "${APPLE_CERTIFICATE:-}" ]]; then
    IDENTITY="$(security find-identity -v -p codesigning | awk -F '"' '/Developer ID Application/ { print $2; exit }')"
    if [[ -z "${IDENTITY}" ]]; then
      echo "Unable to detect a Developer ID Application signing identity." >&2
      exit 1
    fi
  else
    IDENTITY="-"
  fi
fi

sign_args=(--force --deep --sign "${IDENTITY}")
if [[ "${IDENTITY}" != "-" ]]; then
  sign_args+=(--options runtime)
fi

if command -v codesign >/dev/null 2>&1; then
  codesign "${sign_args[@]}" "${HELPER_APP_PATH}"
  codesign --verify --deep --strict --verbose=4 "${HELPER_APP_PATH}"
fi

echo "Packaged and signed CUA helper app bundle: ${HELPER_APP_PATH}"
