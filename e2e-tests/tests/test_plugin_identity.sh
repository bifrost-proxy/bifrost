#!/usr/bin/env bash
# Space grants and skill discovery on loopback only, with synthetic provider IDs.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
source "$ROOT/e2e-tests/test_utils/process.sh"
BIN="${BIFROST_BIN:-$ROOT/target/debug/bifrost}"
export BIFROST_DISABLE_TRAY=1 BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT=1
unset BIFROST_MANAGER_TASK_ID BIFROST_MANAGER_SESSION BIFROST_EXTERNAL_CLI_WORKER BIFROST_PLUGIN_AGENT_TOKEN
export BIFROST_DATA_DIR
BIFROST_DATA_DIR="$(mktemp -d "$ROOT/.bifrost-e2e-identity.XXXXXX")"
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
"$BIN" start -p "$port" --skip-cert-check --no-system-proxy --access-mode local_only >"$BIFROST_DATA_DIR/service.log" 2>&1 &
pid=$!
url="http://127.0.0.1:$port/_bifrost/api"
wait_for_http_ready "$url/proxy/address"
export BIFROST_PLUGIN_TOKEN="$owner"
plugin install "$ROOT/examples/plugins/studio" >/dev/null
plugin install "$ROOT/examples/plugins/notebook" >/dev/null
plugin create studio lab --space demo >/dev/null
plugin create studio private --space blue >/dev/null
plugin create notebook notes --space demo >/dev/null
plugin space role demo editor studio --permissions browse,paint >/dev/null
plugin space role demo editor notebook --permissions read,write >/dev/null
plugin space assign demo alex editor >/dev/null
plugin space assign demo bea editor >/dev/null
link_provider() {
    local preview
    preview="$(plugin space bind demo "$1" --provider "$2" --member test)"
    jq -e --arg who "$1" --arg via "$2" '.subject==$who and .provider==$via and .space=="demo" and .token==null' <<<"$preview" >/dev/null
    plugin space confirm "$(jq -er .challenge <<<"$preview")"
}
expect_denied() {
    local message
    if message="$(plugin "$@" 2>&1)"; then
        echo "Expected access denied for $1" >&2
        exit 1
    fi
    grep -q '403' <<<"$message"
}
first="$(link_provider alex red)"
second="$(link_provider alex green)"
third="$(link_provider bea orange)"
export BIFROST_PLUGIN_TOKEN="$(jq -er .token <<<"$first")"
plugin list | jq -e '[.instances[].id]==["lab","notes"]'
plugin skills --query paint | jq -e '.untrusted and [.skills[].name]==["paint-guide"] and .skills[0].content==null'
plugin skills lab --path skills/examples/query.md | jq -e '.content|contains("palette")'
expect_denied skills private
expect_denied space list
plugin run notes save --input '{"text":"blue"}' --key one | jq -e '.revision==1'
export BIFROST_PLUGIN_TOKEN="$(jq -er .token <<<"$second")"
plugin run notes save --input '{"text":"blue"}' --key one | jq -e '.revision==1'
plugin run notes mine | jq -e '.output.text=="blue"'
export BIFROST_PLUGIN_TOKEN="$(jq -er .token <<<"$third")"
plugin run notes mine | jq -e '.output.text==""'
# The host rejects spoofed identity fields before entering QuickJS.
status="$(curl --noproxy '*' -sS -o /dev/null -w '%{http_code}' -X POST "$url/plugins" \
    -H "X-Bifrost-Plugin: $BIFROST_PLUGIN_TOKEN" -H 'Content-Type: application/json' \
    -d '{"op":"run","instance":"notes","action":"mine","input":{},"context":{"member":"alex"}}')"
[[ "$status" == 400 ]]
export BIFROST_PLUGIN_TOKEN="$owner"
plugin space override demo alex lab --permissions browse >/dev/null
export BIFROST_PLUGIN_TOKEN="$(jq -er .token <<<"$second")"
expect_denied skills lab --path skills/painting/workflows/add.md
printf '%s\n' \
    '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"plugin","arguments":{"op":"skills","instance":"lab"}}}' \
    '{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"plugin","arguments":{"op":"skills","instance":"lab","path":"skills/SKILL.md"}}}' \
    '{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"plugin","arguments":{"op":"space","command":"list"}}}' |
    "$BIN" mcp | jq -se 'any(.[]; .id==1 and (.result.content[0].text|fromjson|[.skills[].name])==["palette-guide"]) and
        any(.[]; .id==2 and (.result.content[0].text|fromjson|.content|contains("Read the palette"))) and
        any(.[]; .id==3 and .result.isError)'
export BIFROST_PLUGIN_TOKEN="$owner"
plugin space override demo alex lab --deny >/dev/null
BIFROST_PLUGIN_TOKEN="$(jq -er .token <<<"$first")" expect_denied run lab palette
plugin space override demo alex lab --inherit >/dev/null
BIFROST_PLUGIN_TOKEN="$(jq -er .token <<<"$first")" plugin run lab palette | jq -e '.output.total==0'
plugin space unbind "$(jq -er .binding <<<"$second")" >/dev/null
BIFROST_PLUGIN_TOKEN="$(jq -er .token <<<"$second")" expect_denied list
plugin space remove demo alex >/dev/null
BIFROST_PLUGIN_TOKEN="$(jq -er .token <<<"$first")" expect_denied list
plugin audit | jq -e 'any(.[]; .action=="space.confirm") and any(.[]; .action=="skills" and .outcome=="rejected")'
echo "Plugin identity E2E passed"
