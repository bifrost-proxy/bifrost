#!/usr/bin/env bash

set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT_DIR"

require_command() {
  local command_name="$1"
  if ! command -v "$command_name" >/dev/null 2>&1; then
    echo "error: required command not found: $command_name" >&2
    return 1
  fi
}

require_command cargo
require_command cargo-deny

echo "==> Checking duplicate Rust dependencies with cargo-deny"
cargo deny check bans --hide-inclusion-graph

if [[ "${SKIP_UDEPS:-0}" == "1" ]]; then
  echo "==> Skipping cargo-udeps (SKIP_UDEPS=1; no Cargo manifest/lockfile or crate Rust changes)"
  exit 0
fi

require_command cargo-udeps
require_command rustup

toolchain="${CARGO_UDEPS_TOOLCHAIN:-nightly}"
if ! nightly_rustc="$(rustup which --toolchain "$toolchain" rustc)"; then
  echo "error: Rust $toolchain is required for cargo-udeps" >&2
  echo "hint: rustup toolchain install $toolchain --profile minimal" >&2
  exit 1
fi

echo "==> Checking unused Rust dependencies with cargo-udeps"
RUSTUP_TOOLCHAIN="$toolchain" \
  RUSTC="$nightly_rustc" \
  SKIP_FRONTEND_BUILD=1 \
  CARGO_BUILD_JOBS="${CARGO_UDEPS_JOBS:-2}" \
  cargo udeps --workspace --all-targets --all-features --locked
