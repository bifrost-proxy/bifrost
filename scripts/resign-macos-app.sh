#!/bin/bash
set -euo pipefail

if [[ $# -lt 1 ]]; then
  echo "Usage: $0 <path-to-app-bundle>" >&2
  exit 1
fi

APP_PATH="$1"

if [[ ! -d "${APP_PATH}" ]]; then
  echo "App bundle not found: ${APP_PATH}" >&2
  exit 1
fi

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

sign_args=(--force --sign "${IDENTITY}")
if [[ "${IDENTITY}" != "-" ]]; then
  sign_args+=(--options runtime)
fi

sign_executables_in_dir() {
  local dir="$1"
  if [[ ! -d "${dir}" ]]; then
    return 0
  fi

  while IFS= read -r -d '' file; do
    # Strip before the final signature. Keep scripts and other resources intact.
    if [[ "$(file -b "$file")" == *Mach-O* ]]; then
      strip "$file"
      # A release binary still needs its dynamic symbols. An unstripped Rust
      # executable can carry tens of MiB of private names in LC_SYMTAB.
      local strings
      strings="$(otool -l "$file" | awk '
        $1 == "cmd" { symtab = ($2 == "LC_SYMTAB") }
        symtab && $1 == "strsize" { if ($2 > max) max = $2; found = 1 }
        END { if (!found) exit 1; print max + 0 }
      ')"
      if (( strings > 4 * 1024 * 1024 )); then
        echo "Oversized Mach-O string table after strip ($strings bytes): $file" >&2
        return 1
      fi
      echo "Stripped $file (string table: $strings bytes)"
    fi
    codesign "${sign_args[@]}" "${file}"
  done < <(find "${dir}" -type f -perm -111 -print0)
}

sign_executables_in_dir "${APP_PATH}/Contents/MacOS"
sign_executables_in_dir "${APP_PATH}/Contents/Resources/resources/bin"

if [[ -d "${APP_PATH}/Contents/Helpers" ]]; then
  while IFS= read -r -d '' helper_app; do
    sign_executables_in_dir "${helper_app}/Contents/MacOS"
    codesign "${sign_args[@]}" --deep "${helper_app}"
  done < <(find "${APP_PATH}/Contents/Helpers" -maxdepth 1 -type d -name "*.app" -print0)
fi

codesign "${sign_args[@]}" --deep "${APP_PATH}"
codesign --verify --deep --strict --verbose=4 "${APP_PATH}"

echo "Re-signed macOS app bundle: ${APP_PATH}"
