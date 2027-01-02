#!/usr/bin/env bash
# Exercises the real local Admin service and MCP stdio without a provider or account.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
source "$ROOT/e2e-tests/test_utils/process.sh"
BIN="${BIFROST_BIN:-$ROOT/target/debug/bifrost}"
export BIFROST_DISABLE_TRAY=1 BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT=1
unset BIFROST_MANAGER_TASK_ID BIFROST_MANAGER_SESSION BIFROST_EXTERNAL_CLI_WORKER BIFROST_PLUGIN_AGENT_TOKEN
export BIFROST_DATA_DIR
BIFROST_DATA_DIR="$(mktemp -d "$ROOT/.bifrost-e2e-family.XXXXXX")"
cleanup() {
    if [[ -n "${pid:-}" ]]; then
        kill -INT "$pid" 2>/dev/null || true
        wait "$pid" || true
    fi
    rm -rf "$BIFROST_DATA_DIR"
}
trap cleanup EXIT
mark_e2e_data_root "$BIFROST_DATA_DIR"
port="$(allocate_free_port)"
[[ "$port" != 9900 ]]
export BIFROST_PLUGIN_PORT="$port"
plugin() { "$BIN" -p "$port" plugin "$@" --json; }
# Development works before an owner or an HTTP service exists.
seed="$BIFROST_DATA_DIR/notes"
mkdir "$seed"
plugin dev new "$seed" --id daily >/dev/null
plugin dev check "$seed" | jq -e '.valid' >/dev/null
plugin dev test "$seed" | jq -e '.isolated and .passed == 3' >/dev/null
owner="$(plugin init | jq -er .token)"
url="http://127.0.0.1:$port/_bifrost/api"
start_service() {
    BIFROST_PLUGIN_TOKEN="" "$BIN" start --host 127.0.0.1 -p "$port" --no-intercept --skip-cert-check --no-system-proxy --access-mode local_only >"$BIFROST_DATA_DIR/service.log" 2>&1 &
    pid=$!
    wait_for_http_ready "$url/proxy/address"
}
start_service
status="$(curl --noproxy '*' -sS -o /dev/null -w '%{http_code}' -X POST "$url/plugins" -d '{"op":"list","role":"owner"}')"
[[ "$status" == 403 ]]
export BIFROST_PLUGIN_TOKEN="$owner"
export BIFROST_BIN="$BIN"
plugin install "$seed" >/dev/null
plugin create daily lab --space scratch >/dev/null
tester="$(plugin mount lab --provider local --member tester --permissions notes | jq -er .token)"
BIFROST_PLUGIN_TOKEN="$tester" plugin run lab add --input '{"text":"Read"}' --key trial >/dev/null
BIFROST_PLUGIN_TOKEN="$tester" plugin run lab list --input '{}' | jq -e '.output.rows == [{"text":"Read"}]' >/dev/null
unset tester
plugin install "$ROOT/examples/plugins/family" >/dev/null
plugin create family home --space demo >/dev/null
python3 -B "$ROOT/e2e-tests/test_utils/plugin_family.py"
python3 -B "$ROOT/e2e-tests/test_utils/plugin_development.py"
echo "Family plugin E2E passed"
