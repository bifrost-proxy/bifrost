#!/usr/bin/env bash
set -euo pipefail

VERSION="${1:?version required}"
TARGET="${2:?target required}"
ARCHIVE_NAME="bifrost-v${VERSION}-${TARGET}"
OUTPUT="${3:-dist}"
mkdir -p "${OUTPUT}"
STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT
mkdir "${STAGE}/${ARCHIVE_NAME}"
cp "target/${TARGET}/release/bifrost" "${STAGE}/${ARCHIVE_NAME}/"
strip "${STAGE}/${ARCHIVE_NAME}/bifrost" 2>/dev/null || true
cp README.md "${STAGE}/${ARCHIVE_NAME}/" 2>/dev/null || true
cp LICENSE "${STAGE}/${ARCHIVE_NAME}/" 2>/dev/null || true
case "$TARGET" in
  *-apple-darwin) launcher=Bifrost-VPN.command ;;
  *) launcher=Bifrost-VPN.sh ;;
esac
script_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
install -m 755 "$script_dir/../vpn/open.sh" "${STAGE}/${ARCHIVE_NAME}/$launcher"
cd "${OUTPUT}"
tar -czf "${ARCHIVE_NAME}.tar.gz" -C "${STAGE}" "${ARCHIVE_NAME}" &
pid_gz=$!
if command -v xz >/dev/null 2>&1; then
  (tar -cf - -C "${STAGE}" "${ARCHIVE_NAME}" | xz -T0 -c >"${ARCHIVE_NAME}.tar.xz") &
else
  tar -cJf "${ARCHIVE_NAME}.tar.xz" -C "${STAGE}" "${ARCHIVE_NAME}" &
fi
pid_xz=$!
rc=0
wait "$pid_gz" || rc=$?
wait "$pid_xz" || rc=$?
exit "$rc"
