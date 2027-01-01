#!/usr/bin/env bash
# Record policy on loopback only, with synthetic provider IDs.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
BIN="${BIFROST_BIN:-$ROOT/target/debug/bifrost}"
export BIFROST_DISABLE_TRAY=1 BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT=1
unset BIFROST_MANAGER_TASK_ID BIFROST_MANAGER_SESSION BIFROST_EXTERNAL_CLI_WORKER BIFROST_PLUGIN_AGENT_TOKEN
export BIFROST_DATA_DIR
BIFROST_DATA_DIR="$(mktemp -d "$ROOT/.bifrost-e2e-policy.XXXXXX")"
cleanup() {
    if [[ -n "${pid:-}" ]]; then
        kill -INT "$pid" 2>/dev/null || true
        wait "$pid" || true
    fi
    rm -rf "$BIFROST_DATA_DIR"
}
trap cleanup EXIT
source "$ROOT/e2e-tests/test_utils/process.sh"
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
plugin install "$ROOT/examples/plugins/policy" >/dev/null
plugin create policy lab --space demo >/dev/null
plugin records lab | jq -e '.ledger.policy.owner=="member" and .ledger.policy.rules[0].scope=="own"'
plugin space role demo admin policy --permissions browse,manage >/dev/null
plugin space role demo child policy --permissions browse >/dev/null
plugin space assign demo alex admin >/dev/null
plugin space assign demo bea child >/dev/null
bind_subject() {
    local challenge
    challenge="$(plugin space bind demo "$1" --provider "$2" --member test | jq -er .challenge)"
    plugin space confirm "$challenge" | jq -er .token
}
reject() {
    local code="$1" message
    shift
    if message="$(plugin "$@" 2>&1)"; then
        echo "Unexpected success for $1" >&2
        exit 1
    fi
    grep -q "($code)" <<<"$message"
}
first="$(bind_subject alex red)"
second="$(bind_subject alex green)"
other="$(bind_subject bea blue)"
member="$(BIFROST_PLUGIN_TOKEN="$first" plugin run lab summary | jq -er .output.member)"
other_id="$(BIFROST_PLUGIN_TOKEN="$other" plugin run lab summary | jq -er .output.member)"
[[ "$member" != "$other_id" ]]
credit() {
    plugin run lab award --input "$(jq -cn --arg m "$1" --argjson n "$2" '{member:$m,delta:$n,note:"Reading",review:77}')" --key "$3"
}
credit "$member" 5 first | jq -e '.revision==1'
credit "$other_id" 8 second | jq -e '.revision==2'
edit='{"id":"entry-0","note":"edited"}'
BIFROST_PLUGIN_TOKEN="$first" plugin run lab annotate --input "$edit" --key edit | jq -e '.revision==3 and .output.entry.review==77'
BIFROST_PLUGIN_TOKEN="$second" plugin run lab annotate --input "$edit" --key edit | jq -e '.revision==3'
plugin space override demo alex lab --permissions browse >/dev/null
export BIFROST_PLUGIN_TOKEN="$second"
reject 409 run lab annotate --input "$edit" --key edit
reject 403 records lab
reject 403 run lab award --key fake --input "$(jq -cn --arg m "$member" '{member:$m,delta:50,note:"extra",review:0}')"
reject 400 run lab annotate --input '{"id":"entry-1","note":"forged"}' --key denied
plugin describe lab | jq -e '.record_access.ledger.own.write==["note"] and .record_access.ledger.all.read==[]'
plugin run lab annotate --input "$edit" --key retry | jq -e '.revision==4 and (.output.entry|has("review")|not)'
curl --noproxy '*' -fsS "$url/plugins" -H "X-Bifrost-Plugin: $first" -H 'Content-Type: application/json' \
    -d '{"op":"run","instance":"lab","action":"summary","input":{}}' |
    jq -e --arg id "$member" '.output | .member==$id and .balance==5 and .count==1 and (.rows[0]|has("review")|not)'
export BIFROST_PLUGIN_TOKEN="$other"
printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"plugin","arguments":{"op":"run","instance":"lab","action":"summary","input":{}}}}' |
    "$BIN" mcp | jq -se 'any(.[]; .id==1 and (.result.content[0].text|fromjson|.output|.balance==8 and .count==1 and (.rows[0]|has("review")|not)))'
export BIFROST_PLUGIN_TOKEN="$owner"
plugin run lab summary | jq -e '.revision==4 and .output.balance==13 and .output.rows[1].review==77 and .output.rows[0].note=="Reading"'
echo "Plugin policy E2E passed"
