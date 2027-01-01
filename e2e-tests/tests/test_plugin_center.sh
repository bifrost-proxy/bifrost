#!/usr/bin/env bash
# Exercises the real local Admin service and MCP stdio without a provider or account.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
source "$ROOT/e2e-tests/test_utils/process.sh"
BIN="${BIFROST_BIN:-$ROOT/target/debug/bifrost}"
export BIFROST_DISABLE_TRAY=1 BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT=1
unset BIFROST_MANAGER_TASK_ID BIFROST_MANAGER_SESSION BIFROST_EXTERNAL_CLI_WORKER BIFROST_PLUGIN_AGENT_TOKEN
export BIFROST_DATA_DIR
BIFROST_DATA_DIR="$(mktemp -d "$ROOT/.bifrost-e2e-studio.XXXXXX")"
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
owner="$(plugin init | jq -er .token)"
url="http://127.0.0.1:$port/_bifrost/api"
start_service() {
    BIFROST_PLUGIN_TOKEN="" "$BIN" start -p "$port" --skip-cert-check --no-system-proxy --access-mode local_only >"$BIFROST_DATA_DIR/service.log" 2>&1 &
    pid=$!
    wait_for_http_ready "$url/proxy/address"
}
start_service
status="$(curl --noproxy '*' -sS -o /dev/null -w '%{http_code}' -X POST "$url/plugins" -d '{"op":"list","role":"owner"}')"
[[ "$status" == 403 ]]
export BIFROST_PLUGIN_TOKEN="$owner"
plugin help | jq -e '.name=="plugin"'
plugin install "$ROOT/examples/plugins/studio"
plugin create studio first --space blue
plugin create studio second --space green
plugin list | jq -e '.instances|length==2'
reader="$(plugin mount first --provider test --member reader --permissions browse)"
writer="$(plugin mount first --provider other --member writer --permissions browse,paint)"
export BIFROST_PLUGIN_TOKEN="$(jq -er .token <<<"$writer")"
export STUDIO_READER_FILE="$BIFROST_DATA_DIR/browse" STUDIO_INSTANCE=first BIFROST_BIN="$BIN"
jq -er .token <<<"$reader" > "$STUDIO_READER_FILE"
[[ "$(sh "$ROOT/examples/plugins/studio/check.sh")" == NO_ACTION ]]
for attempt in 1 2; do
    plugin run first paint --input '{"name":"Iris","color":"#7033AC"}' --key one | jq -e '.revision==1 and .output.total==1'
done
[[ "$(sh "$ROOT/examples/plugins/studio/check.sh")" == "Swatches: 1" ]]
export BIFROST_PLUGIN_TOKEN="$(jq -er .token <<<"$reader")"
plugin describe first | jq -e '[.actions[].id]==["palette"] and (.views|length)==2'
if plugin run first paint --input '{"name":"Iris","color":"#7033AC"}' --key denied; then exit 1; fi
if plugin run second palette; then exit 1; fi
printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"tools/list"}' \
    '{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"plugin","arguments":{"op":"run","instance":"first","action":"palette","input":{}}}}' |
    "$BIN" mcp | jq -se 'any(.[]; .id==1 and any(.result.tools[]; .name=="plugin")) and any(.[]; .id==2 and (.result.content[0].text|fromjson|.output.total)==1)'
export BIFROST_PLUGIN_TOKEN="$owner"
plugin unmount "$(jq -er .mount <<<"$reader")"
if BIFROST_PLUGIN_TOKEN="$(jq -er .token <<<"$reader")" plugin run first palette; then exit 1; fi
plugin disable studio
if plugin run first palette; then exit 1; fi
plugin enable studio
plugin uninstall studio
plugin list | jq -e '.instances==[] and .mounts==[]'
plugin install "$ROOT/examples/plugins/studio"
plugin run first palette | jq -e '.output.total==1'
plugin run second palette | jq -e '.output.total==0'
plugin audit | jq -e 'any(.[]; .outcome=="rejected")'
python3 "$ROOT/e2e-tests/test_utils/plugin_records.py"
cd "$ROOT"
python3 -B e2e-tests/test_utils/plugin_joint.py before
kill -INT "$pid"
wait "$pid" || true
unset pid
python3 -B e2e-tests/test_utils/plugin_joint.py stopped
start_service
python3 -B e2e-tests/test_utils/plugin_joint.py after
echo "Plugin center E2E passed"
