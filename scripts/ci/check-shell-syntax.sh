#!/usr/bin/env bash

# Parse every tracked Bash script. This is deliberately repository-wide: a new
# script must enter the syntax gate automatically without updating an allowlist.

set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT_DIR"

files=()
if [[ "$#" -gt 0 ]]; then
  files=("$@")
else
  while IFS= read -r script; do
    [[ -n "$script" ]] && files+=("$script")
  done < <(git ls-files '*.sh' | sort)
fi

checked="${#files[@]}"
jobs="${BIFROST_SHELL_SYNTAX_JOBS:-8}"
if [[ ! "$jobs" =~ ^[0-9]+$ || "$jobs" -lt 1 ]]; then
  jobs=1
fi

failed_file="$(mktemp)"
trap 'rm -f "$failed_file"' EXIT

if [[ "$checked" -gt 0 ]]; then
  printf '%s\0' "${files[@]}" | xargs -0 -P "$jobs" -n 1 bash -c '
    if ! bash -n "$2"; then
      echo "ERROR: bash syntax check failed: $2" >&2
      printf "%s\n" "$2" >>"$1"
    fi
  ' _ "$failed_file" || true
fi

failed="$(wc -l <"$failed_file" | tr -d ' ')"

echo "Shell syntax: checked=$checked failed=$failed"
[[ "$failed" -eq 0 ]]
