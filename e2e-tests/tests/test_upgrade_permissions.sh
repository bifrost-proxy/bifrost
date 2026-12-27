#!/usr/bin/env bash
# A manual install must fail before reading an archive in an unwritable directory.
set -euo pipefail
root="$(cd "$(dirname "$0")/../.." && pwd)"
bin="${BIFROST_BIN:-$root/target/debug/bifrost}"
tmp="$(mktemp -d)"
release="$tmp/releases/v1"
cleanup() {
    chmod u+w "$release" 2>/dev/null || true
    rm -rf "$tmp"
}
trap cleanup EXIT
mkdir -p "$release" "$tmp/data" "$tmp/no-app"
cp "$bin" "$release/bifrost"
launcher="$release/bifrost"
if [[ "$(uname -s)" == Linux ]]; then
    # Linux resolves a launcher symlink via /proc/self/exe. macOS can retain argv[0].
    launcher="$tmp/bifrost"
    ln -s "$release/bifrost" "$launcher"
fi
chmod 0555 "$release"
if [[ -w "$release" ]]; then
    echo "SKIP run as an unprivileged Unix user to enforce directory permissions"
    exit 0
fi

# A missing local archive makes an accidental attempt to fetch assets offline and observable.
if output=$(PATH="$release:/usr/bin:/bin" BIFROST_DATA_DIR="$tmp/data" \
    BIFROST_APP_INSTALL_DIR="$tmp/no-app" \
    BIFROST_DESKTOP_MANAGED_UPGRADE_SKIP_APP=1 \
    BIFROST_DESKTOP_MANAGED_UPGRADE_SKIP_RESTART=1 \
    BIFROST_UPGRADE_TEST_ALLOW_RELEASE_OVERRIDES=1 \
    BIFROST_UPGRADE_TEST_LATEST_VERSION=99.0.1 \
    BIFROST_UPGRADE_TEST_ARCHIVE="$tmp/missing.tar.gz" \
    "$launcher" update 2>&1); then
    echo "FAIL update unexpectedly succeeded" >&2
    exit 1
fi
echo "$output"
if [[ "$output" != *"Install method: Manual"* \
    || "$output" != *"Cannot replace "*"/releases/v1/bifrost"* \
    || "$output" != *"installation directory must be writable"* \
    || "$output" != *"installation owner"* \
    || "$output" == *"Fetching official release checksums"* \
    || "$output" == *"Using local test archive"* \
    || "$output" == *"Retrying with musl"* \
    || "$output" == *"Replacing binary at:"* \
    || "$(ls -A "$release")" != bifrost ]]; then
    echo "FAIL expected an actionable permission error before asset access" >&2
    exit 1
fi
cmp "$bin" "$release/bifrost"
echo "PASS update protected the original binary and skipped archive access"
