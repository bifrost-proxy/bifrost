#!/usr/bin/env bash
# Synthetic child and parent. No real identities, messages, schedules or external calls.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
BIN="${BIFROST_BIN:-$ROOT/target/debug/bifrost}"
export BIFROST_DISABLE_TRAY=1 BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT=1
unset BIFROST_MANAGER_TASK_ID BIFROST_MANAGER_SESSION BIFROST_EXTERNAL_CLI_WORKER BIFROST_PLUGIN_AGENT_TOKEN BIFROST_PLUGIN_TOKEN
work="$(mktemp -d "$ROOT/.bifrost-e2e-approval.XXXXXX")"
export BIFROST_DATA_DIR="$work/data"
source "$ROOT/e2e-tests/test_utils/process.sh"
mark_e2e_data_root "$BIFROST_DATA_DIR"
cleanup() {
    if [[ -n "${pid:-}" ]]; then
        kill -INT "$pid" 2>/dev/null || true
        wait "$pid" || true
    fi
    rm -rf "$work"
}
trap cleanup EXIT
port="$(allocate_free_port)"
[[ "$port" != 9900 ]]
plugin() { "$BIN" -p "$port" plugin "$@" --json; }
reject() { if "$@" >/dev/null 2>&1; then echo "Unexpected success" >&2; exit 1; fi; }
secrets="$(plugin init)"
owner="$(jq -er .token <<<"$secrets")"
"$BIN" start -p "$port" --skip-cert-check --no-system-proxy --access-mode local_only >"$work/service.log" 2>&1 &
pid=$!
wait_for_http_ready "http://127.0.0.1:$port/_bifrost/api/proxy/address"
export BIFROST_PLUGIN_TOKEN="$owner"
export BIFROST_PLUGIN_PORT="$port"
plugin install "$ROOT/examples/plugins/approval" >/dev/null
plugin create approval home --space demo >/dev/null
kid="$(plugin mount home --provider mock --member child --permissions browse,redeem | jq -er .token)"
parent="$(plugin mount home --provider mock --member parent --permissions browse,review,manage | jq -er .token)"
child() { BIFROST_PLUGIN_TOKEN="$kid" plugin "$@"; }
adult() { BIFROST_PLUGIN_TOKEN="$parent" plugin "$@"; }
balance() { child run home summary | jq -e --argjson n "$1" '.output.balance==$n'; }
child describe home | jq -e '.approvals[0] | .can_request and (.can_review|not) and (.can_undo|not)'
input='{"units":2}'
reject child run home debit --key direct --input "$input"
reject child approval request home debit --key fake --input '{"units":2,"member":"other"}'
reject adult run home refund --key direct --input "$input"
quote="$(child approval preview home debit --key one --input "$input")"
jq -e '.status=="preview" and .output.balance==98' <<<"$quote"
balance 100
child approval list home | jq -e 'length==0'
ticket="$(child approval request home debit --key one --input "$input" --digest "$(jq -er .digest <<<"$quote")" --revision 0 --generation "$(jq -er .generation <<<"$quote")" | jq -er .id)"
reject child approval approve home "$ticket"
reject adult approval execute home "$ticket"
reject child approval execute home "$ticket"
printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"plugin","arguments":{"op":"approval","command":"list","instance":"home"}}}' |
    BIFROST_PLUGIN_TOKEN="$parent" "$BIN" mcp | jq -se 'any(.[]; .id==1 and (.result.content[0].text|fromjson|.[0].can_review))'
printf 'header = "X-Bifrost-Plugin: %s"\n' "$parent" |
    curl -fsS --noproxy '*' -K - -H 'Content-Type: application/json' -d "$(jq -nc --arg id "$ticket" '{op:"approval",command:"approve",instance:"home",id:$id}')" "http://127.0.0.1:$port/_bifrost/api/plugins" |
    jq -e '.status=="approved"'
reject adult approval approve home "$ticket"
balance 100
for attempt in 1 2; do
    child approval execute home "$ticket" | jq -e '.status=="executed" and .revision==1'
done
balance 98
reject child approval undo home "$ticket"
for attempt in 1 2; do
    adult approval undo home "$ticket" | jq -e '.status=="compensated" and .revision==2'
done
balance 100
for decision in cancel reject; do
    ticket="$(child approval request home debit --key "$decision" --input "$input" | jq -er .id)"
    if [[ "$decision" == cancel ]]; then
        child approval cancel home "$ticket" | jq -e '.status=="cancelled"'
    else
        adult approval reject home "$ticket" | jq -e '.status=="rejected"'
    fi
    reject child approval execute home "$ticket"
done
balance 100
# Replacing the synthetic owner's authority invalidates both sides of
# outstanding approvals, even when the new owner has identical permissions.
owner_ticket="$(plugin approval request home debit --input "$input" --key by-owner | jq -er .id)"
reject plugin approval approve home "$owner_ticket"
adult approval approve home "$owner_ticket" | jq -e '.status=="approved"'
child_ticket="$(child approval request home debit --input "$input" --key by-child | jq -er .id)"
plugin approval approve home "$child_ticket" | jq -e '.status=="approved"'
replacement="$(plugin credential rotate | jq -er .token)"
reject plugin approval list home
export BIFROST_PLUGIN_TOKEN="$replacement"
reject plugin approval execute home "$owner_ticket"
reject child approval execute home "$child_ticket"
plugin approval list home | jq -e 'length>=2 and all(.[:2][]; .status=="stale")'
plugin approval list home --before "$child_ticket" | jq -e --arg id "$owner_ticket" '.[0].id==$id'
balance 100
echo "Plugin approval OK"
