#!/usr/bin/env bash
# Run just one Bifrost release job in a disposable macOS VM. Never run the
# Actions listener on the host or pass the host's GitHub credentials to Tart.
set +x
set -euo pipefail
umask 077

mode="${1:-}"
case "$mode" in
  check | start | manual) ;;
  *)
    echo "Usage: bash $0 check|start|manual" >&2
    exit 2
    ;;
esac
if [[ "$(uname -sm)" != "Darwin arm64" ]]; then
  echo "Use an Apple Silicon Mac with Tart installed." >&2
  exit 1
fi
export PATH="$PATH:$HOME/Library/Application Support/BifrostRelease/tart.app/Contents/MacOS"
command -v tart >/dev/null || {
  echo "Install Tart from https://tart.run/quick-start/" >&2
  exit 1
}

vmctl() (
  unset GH_TOKEN GITHUB_TOKEN
  export TART_NO_AUTO_PRUNE=1
  exec tart "$@"
)

base=bifrost-macos-base
if ! vmctl get "$base" >/dev/null 2>&1; then
  echo "Downloading the macOS 15 Xcode base image (tens of GB)."
  vmctl clone ghcr.io/cirruslabs/macos-sequoia-xcode:latest "$base"
fi
vm="bifrost-release-$(uuidgen | tr '[:upper:]' '[:lower:]')"
vmctl clone "$base" "$vm"
cleanup() {
  if [[ -n "${vm_pid:-}" ]]; then
    vmctl stop "$vm" --timeout 12 || true
    wait "$vm_pid" || true
  fi
  vmctl delete "$vm"
}
trap cleanup EXIT
trap 'exit 130' INT TERM HUP

vmctl set "$vm" --cpu 8 --memory 16384
vmctl run "$vm" --no-graphics --no-audio --no-clipboard --no-usb-accessories &
vm_pid=$!
for ((i = 0; i < 90; i++)); do
  kill -0 "$vm_pid" || exit 1
  if vmctl exec "$vm" /usr/bin/true 2>/dev/null; then break; fi
  sleep 2
done
if ((i == 90)); then
  echo "Tart guest agent did not start within three minutes." >&2
  exit 1
fi

# Use the guest agent, no shared host directory or forwarded SSH agent.
# shellcheck disable=SC2016 # Expand guest variables inside the VM only.
vmctl exec "$vm" /bin/bash -euc '
  export PATH="/opt/homebrew/bin:$HOME/.cargo/bin:$PATH"
  test "$(uname -m)" = arm64
  test "$(id -u)" != 0
  xcodebuild -version
  xcrun --sdk macosx --show-sdk-path
  for cmd in git clang codesign hdiutil lipo python3; do command -v "$cmd"; done
  mkdir "$HOME/bifrost-actions"
  cd "$HOME/bifrost-actions"
  for arch in x86_64 arm64; do
    echo "int main(void) {return 0;}" | xcrun clang -arch "$arch" -x c - -o "check-$arch"
    codesign --force --sign - "check-$arch"
    test "$(lipo -archs "check-$arch")" = "$arch"
  done
  curl --retry 3 -fsSL https://api.github.com/repos/actions/runner/releases/latest -o release.json
  python3 - << "PY"
import json, re
data = json.load(open("release.json"))
version = data["tag_name"].removeprefix("v")
if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version):
    raise ValueError("Invalid runner version")
name = f"actions-runner-osx-arm64-{version}.tar.gz"
asset = next(a for a in data["assets"] if a["name"] == name)
digest = asset["digest"]
if not re.fullmatch(r"sha256:[0-9a-f]{64}", digest):
    raise ValueError("Invalid runner digest")
with open("checksum", "w") as out:
    print(digest[7:], " runner.tar.gz", file=out)
with open("url", "w") as out:
    print(f"https://github.com/actions/runner/releases/download/v{version}/{name}", file=out)
PY
  curl --retry 3 -fsSL "$(cat url)" -o runner.tar.gz
  shasum -a 256 -c checksum
  tar -xzf runner.tar.gz
  ./bin/Runner.Listener --version
'
if [[ "$mode" = check ]]; then
  echo "VM check passed. No runner registered."
  exit 0
fi

# Only the short-lived repository registration token crosses stdin. Do not
# include a token in the CLI arguments, logs, VM image or runner job environment.
if [[ "$mode" = manual ]]; then
  echo "https://github.com/bifrost-proxy/bifrost/settings/actions/runners/new"
  read -rs -p "Paste the one-hour runner registration token (not a PAT): " registration </dev/tty
  echo
else
  registration="$(gh api --hostname github.com --method POST \
    repos/bifrost-proxy/bifrost/actions/runners/registration-token --jq .token)" || {
    echo "Use manual mode with the registration token from GitHub Settings." >&2
    exit 1
  }
fi
[[ -n "$registration" && "$registration" != null ]] || exit 1
# shellcheck disable=SC2016 # Expand guest variables inside the VM only.
printf '%s\n' "$registration" | vmctl exec -i "$vm" /bin/bash -euc '
  export PATH="/opt/homebrew/bin:$HOME/.cargo/bin:$PATH"
  cd "$HOME/bifrost-actions"
  IFS= read -r registration
  ACTIONS_RUNNER_INPUT_TOKEN="$registration" ./config.sh --unattended --ephemeral \
    --url https://github.com/bifrost-proxy/bifrost --name "$1" --labels bifrost-release
' runner "$vm"
unset registration
# shellcheck disable=SC2016 # Expand guest variables inside the VM only.
vmctl exec "$vm" /bin/bash -euc '
  export PATH="/opt/homebrew/bin:$HOME/.cargo/bin:$PATH"
  cd "$HOME/bifrost-actions"
  exec ./run.sh
'
