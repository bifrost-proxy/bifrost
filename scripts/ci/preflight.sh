#!/usr/bin/env bash
#
# Fast (<5s) local pre-push guardrail for Bifrost.
#
# Catches the highest-frequency CI failures locally before pushing:
#   1. cargo fmt --all -- --check (plus desktop/src-tauri when touched or --all)
#   2. Root & desktop Cargo.lock sync (scripts/ci/sync-cargo-lockfiles.sh --check)
#   3. Bounded-module <= 1500 lines contract (matches test_upgrade_restart_e2e.sh)
#   4. Static Windows "/tmp/..." pitfall check on changed Rust test files
#   5. Shell syntax check (changed .sh files by default, or all with --all)
#   6. E2E shell CI coverage guard (scripts/ci/check-e2e-shell-ci-coverage.sh)
#
# Usage:
#   bash scripts/ci/preflight.sh [--all] [--base-ref <ref>]

set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT_DIR"

CHECK_ALL=0
BASE_REF="${PREFLIGHT_BASE_REF:-}"

usage() {
  sed -n '2,/^$/s/^# \?//p' "$0"
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --all)
      CHECK_ALL=1
      shift
      ;;
    --base-ref)
      if [[ $# -lt 2 || -z "${2:-}" ]]; then
        echo "Missing value for --base-ref" >&2
        usage >&2
        exit 2
      fi
      BASE_REF="$2"
      shift 2
      ;;
    -h | --help)
      usage
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

resolve_cargo() {
  if command -v rustup >/dev/null 2>&1; then
    local candidate
    candidate="$(rustup which cargo 2>/dev/null || true)"
    if [[ -n "$candidate" && -x "$candidate" ]]; then
      printf '%s\n' "$candidate"
      return 0
    fi
  fi
  printf 'cargo\n'
}

resolve_base_ref() {
  local candidate
  for candidate in "$BASE_REF" "origin/main" "main" "HEAD"; do
    [[ -n "$candidate" ]] || continue
    if git rev-parse --verify --quiet "$candidate" >/dev/null 2>&1; then
      printf '%s\n' "$candidate"
      return 0
    fi
  done
  printf 'HEAD\n'
}

CARGO_BIN="$(resolve_cargo)"
RESOLVED_BASE="$(resolve_base_ref)"
MERGE_BASE="$(git merge-base "$RESOLVED_BASE" HEAD 2>/dev/null || printf '%s' "$RESOLVED_BASE")"

# Bypass mise shim overhead in child cargo invocations when rustup provided a direct binary.
CARGO_DIR="$(dirname "$CARGO_BIN")"
if [[ "$CARGO_DIR" != "." && -d "$CARGO_DIR" ]]; then
  export PATH="$CARGO_DIR:$PATH"
fi

desktop_touched() {
  [[ "$CHECK_ALL" -eq 1 ]] && return 0
  if [[ -n "$(git diff --name-only "$MERGE_BASE" -- 'desktop/src-tauri/**')" ]]; then
    return 0
  fi
  if [[ -n "$(git ls-files --others --exclude-standard -- 'desktop/src-tauri/**')" ]]; then
    return 0
  fi
  return 1
}

collect_changed_shell_files() {
  {
    git diff --name-only --diff-filter=AM "$MERGE_BASE" -- '*.sh'
    git ls-files --others --exclude-standard -- '*.sh'
  } | sed '/^[[:space:]]*$/d' | sort -u
}

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT

START_MS="$(python3 -c 'import time; print(int(time.monotonic() * 1000))')"

CHECK_NAMES=()
CHECK_PIDS=()
CHECK_LOGS=()

launch_check() {
  local name="$1"
  shift
  local idx="${#CHECK_NAMES[@]}"
  local log_file="$TMP_DIR/check-${idx}.log"
  CHECK_NAMES+=("$name")
  CHECK_LOGS+=("$log_file")
  (
    "$@"
  ) >"$log_file" 2>&1 &
  CHECK_PIDS+=("$!")
}

launch_check "cargo fmt (workspace)" "$CARGO_BIN" fmt --all -- --check
if desktop_touched; then
  launch_check "cargo fmt (desktop)" "$CARGO_BIN" fmt --manifest-path desktop/src-tauri/Cargo.toml --all -- --check
fi
launch_check "Cargo lockfiles" bash scripts/ci/sync-cargo-lockfiles.sh --check
launch_check "Bounded modules & Windows /tmp guard" python3 scripts/ci/preflight_checks.py --base-ref "$RESOLVED_BASE"
launch_check "E2E shell CI coverage" bash scripts/ci/check-e2e-shell-ci-coverage.sh

if [[ "$CHECK_ALL" -eq 1 ]]; then
  launch_check "Shell syntax (all)" bash scripts/ci/check-shell-syntax.sh
else
  CHANGED_SH=()
  while IFS= read -r sh_file; do
    [[ -n "$sh_file" ]] && CHANGED_SH+=("$sh_file")
  done < <(collect_changed_shell_files)
  if [[ "${#CHANGED_SH[@]}" -gt 0 ]]; then
    launch_check "Shell syntax (${#CHANGED_SH[@]} changed)" bash scripts/ci/check-shell-syntax.sh "${CHANGED_SH[@]}"
  else
    launch_check "Shell syntax (scripts/ci & e2e-tests)" bash scripts/ci/check-shell-syntax.sh
  fi
fi

FAIL_COUNT=0
for idx in "${!CHECK_NAMES[@]}"; do
  name="${CHECK_NAMES[$idx]}"
  pid="${CHECK_PIDS[$idx]}"
  log_file="${CHECK_LOGS[$idx]}"
  if wait "$pid"; then
    printf '  [PASS] %s\n' "$name"
  else
    printf '  [FAIL] %s\n' "$name" >&2
    sed 's/^/         /' "$log_file" >&2
    FAIL_COUNT=$((FAIL_COUNT + 1))
  fi
done

END_MS="$(python3 -c 'import time; print(int(time.monotonic() * 1000))')"
ELAPSED="$(python3 -c 'import sys; print(f"{max(0, int(sys.argv[2]) - int(sys.argv[1])) / 1000:.2f}s")' "$START_MS" "$END_MS")"

if [[ "$FAIL_COUNT" -gt 0 ]]; then
  echo "Preflight FAILED (${FAIL_COUNT} check(s) failed in ${ELAPSED})." >&2
  exit 1
fi

echo "Preflight PASSED (${#CHECK_NAMES[@]} checks in ${ELAPSED})."
