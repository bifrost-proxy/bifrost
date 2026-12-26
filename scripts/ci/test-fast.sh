#!/usr/bin/env bash
#
# Fast local Rust test runner for Bifrost (`make test-fast`).
#
# - Uses `cargo nextest run` when `cargo-nextest` is installed, falling back
#   cleanly to `cargo test`.
# - Automatically sets `SKIP_FRONTEND_BUILD=1` when `web/` has no uncommitted
#   or branch diff against origin/main (unless caller explicitly set it).
# - Clears ambient HTTP(S)/ALL proxy env vars and exports `NO_PROXY=*` so
#   running a local Bifrost proxy on port 9900 or VPN TUN never causes false
#   ECONNRESET failures.
#
# Usage:
#   bash scripts/ci/test-fast.sh [--dry-run] [-- <cargo test/nextest args...>]
#   bash scripts/ci/test-fast.sh -p bifrost-core

set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT_DIR"

DRY_RUN=0
PASS_ARGS=()

while [[ $# -gt 0 ]]; do
  case "$1" in
    --dry-run)
      DRY_RUN=1
      shift
      ;;
    --)
      shift
      PASS_ARGS+=("$@")
      break
      ;;
    *)
      PASS_ARGS+=("$1")
      shift
      ;;
  esac
done

unset HTTP_PROXY HTTPS_PROXY ALL_PROXY http_proxy https_proxy all_proxy
export NO_PROXY='*'
export no_proxy='*'
export BIFROST_DISABLE_TRAY="${BIFROST_DISABLE_TRAY:-1}"
export BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT="${BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT:-1}"

web_has_changes() {
  local base_ref="" candidate
  for candidate in "${TEST_FAST_BASE_REF:-}" "origin/main" "main" "HEAD"; do
    [[ -n "$candidate" ]] || continue
    if git rev-parse --verify --quiet "$candidate" >/dev/null 2>&1; then
      base_ref="$candidate"
      break
    fi
  done
  if [[ -n "$base_ref" ]]; then
    local merge_base
    merge_base="$(git merge-base "$base_ref" HEAD 2>/dev/null || printf '%s' "$base_ref")"
    if [[ -n "$(git diff --name-only "$merge_base" -- 'web/**')" ]]; then
      return 0
    fi
  fi
  if [[ -n "$(git ls-files --others --exclude-standard -- 'web/**')" ]]; then
    return 0
  fi
  return 1
}

if [[ -z "${SKIP_FRONTEND_BUILD+x}" ]]; then
  if ! web_has_changes; then
    export SKIP_FRONTEND_BUILD=1
    echo "[test-fast] web/ unchanged; defaulting SKIP_FRONTEND_BUILD=1"
  fi
fi

CMD=()
if [[ "${BIFROST_TEST_FAST_NO_NEXTEST:-0}" != "1" ]] && command -v cargo-nextest >/dev/null 2>&1; then
  CMD=(cargo nextest run)
else
  CMD=(cargo test)
fi

if [[ "${#PASS_ARGS[@]}" -eq 0 ]]; then
  CMD+=(--workspace --all-features)
else
  CMD+=("${PASS_ARGS[@]}")
fi

echo "+ SKIP_FRONTEND_BUILD=${SKIP_FRONTEND_BUILD:-<unset>} NO_PROXY=${NO_PROXY} ${CMD[*]}"
if [[ "$DRY_RUN" -eq 1 ]]; then
  exit 0
fi

exec "${CMD[@]}"
