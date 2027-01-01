#!/usr/bin/env bash
# Real Admin worker, QuickJS, local inference endpoint and persistent outbox.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
source "$ROOT/e2e-tests/test_utils/process.sh"
BIN="${BIFROST_BIN:-$ROOT/target/debug/bifrost}"
export BIFROST_DISABLE_TRAY=1 BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT=1
unset BIFROST_MANAGER_TASK_ID BIFROST_MANAGER_SESSION BIFROST_EXTERNAL_CLI_WORKER BIFROST_PLUGIN_AGENT_TOKEN BIFROST_PLUGIN_TOKEN
export BIFROST_DATA_DIR
BIFROST_DATA_DIR="$(mktemp -d "$ROOT/.bifrost-e2e-async.XXXXXX")"
stop_service() {
    if [[ -n "${pid:-}" ]]; then
        kill -INT "$pid" 2>/dev/null || true
        wait "$pid" || true
        pid=""
    fi
}
cleanup() {
    stop_service
    kill "$endpoint" 2>/dev/null || true
    wait "$endpoint" || true
    rm -rf "$BIFROST_DATA_DIR"
}
mark_e2e_data_root "$BIFROST_DATA_DIR"
python3 "$ROOT/e2e-tests/test_data/plugin_async.py" "$BIFROST_DATA_DIR/port" >"$BIFROST_DATA_DIR/endpoint.log" 2>&1 &
endpoint=$!
trap cleanup EXIT
port="$(allocate_free_port)"
[[ "$port" != 9900 ]]
plugin() { "$BIN" -p "$port" plugin "$@" --json; }
start_service() {
    BIFROST_PLUGIN_TOKEN="" "$BIN" start -p "$port" --skip-cert-check --no-system-proxy --access-mode local_only >"$BIFROST_DATA_DIR/service.log" 2>&1 &
    pid=$!
    wait_for_http_ready "http://127.0.0.1:$port/_bifrost/api/proxy/address"
}
grant() {
    local code
    code="$(plugin jobs preview "$1" "$2" | jq -er .confirm)"
    plugin jobs grant "$1" "$2" --confirm "$code" | jq -e .ok >/dev/null
}
submit() {
    local body
    body="$(jq -cn --arg cap "$1" --argjson params "$2" '{capability:$cap,params:$params}')"
    plugin run lab submit --key "$3" --input "$body" | jq -er '.jobs[0]'
}
approve() {
    local code
    code="$(plugin jobs show lab "$1" | jq -er 'select(.status=="pending") | .confirm')"
    plugin jobs approve lab "$1" --confirm "$code" | jq -e .ok >/dev/null
}
finished() {
    local detail
    for _ in {1..100}; do
        detail="$(plugin jobs show "$1" "$2")"
        if jq -e '.status=="succeeded" or .status=="failed" or .status=="cancelled"' <<<"$detail" >/dev/null; then
            jq -e --arg expected "${3:-succeeded}" '.status==$expected' <<<"$detail" >/dev/null || { echo "$detail" >&2; return 1; }
            echo "$detail"
            return
        fi
        sleep 0.15
    done
    return 1
}
owner="$(plugin init | jq -er .token)"
start_service
export BIFROST_PLUGIN_TOKEN="$owner"
plugin install "$ROOT/examples/plugins/studio"
plugin create studio second --space demo
for _ in {1..50}; do [[ -s "$BIFROST_DATA_DIR/port" ]] && break; sleep 0.1; done
host="http://127.0.0.1:$(cat "$BIFROST_DATA_DIR/port")"
mkdir "$BIFROST_DATA_DIR/lab"
cp "$ROOT/examples/plugins/async-lab/main.js" "$BIFROST_DATA_DIR/lab/"
jq --arg host "$host" '
    .capabilities |= map(.resource |= sub("http://127.0.0.1:18881";$host)) |
    .capabilities += [{id:"redirect",action:"submit",kind:"http",resource:($host+"/redirect")}]' \
    "$ROOT/examples/plugins/async-lab/manifest.json" >"$BIFROST_DATA_DIR/lab/manifest.json"
plugin install "$BIFROST_DATA_DIR/lab"
plugin create async-lab lab --space demo
if submit digest '{"text":"abc"}' first 2>/dev/null; then exit 1; fi
for name in digest qr file update news classify reminder alert snapshot redirect; do grant lab "$name"; done
plugin events subscribe lab job.completed receive
job="$(submit digest '{"text":"abc"}' first)"
[[ "$(submit digest '{"text":"abc"}' first)" == "$job" ]]
finished lab "$job" | jq -e '.result.sha256=="ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"'
for _ in {1..60}; do
    last="$(plugin run lab latest)"
    if jq -e '.output.received==1' <<<"$last" >/dev/null; then break; fi
    sleep 0.15
done
jq -e --arg job "$job" '.output.received==1 and .output.last.payload.job==$job' <<<"$last"
plugin events unsubscribe lab job.completed
finished lab "$(submit qr '{"text":"Lagoon"}' qr)" | jq -e '.result.width>0'
finished lab "$(submit file '{"op":"write","content":"Lagoon"}' write)" | jq -e .result.ok
finished lab "$(submit file '{"op":"read"}' read)" | jq -e '.result.content=="Lagoon"'
finished lab "$(submit file '{"op":"delete"}' delete)" | jq -e .result.ok
finished lab "$(submit file '{"op":"read"}' empty)" | jq -e '.result.content==null'
plugin events subscribe lab studio.update receive
finished lab "$(submit update '{"name":"Blue"}' event)" | jq -e '.result.received==2'
plugin events list lab | jq -e '.subscriptions[0].topic=="studio.update"'
job="$(submit alert '{"message":"Draft ready"}' note)"
if plugin jobs approve lab "$job" --confirm invalid 2>/dev/null; then exit 1; fi
approve "$job"
finished lab "$job" | jq -e .result.delivered
plugin jobs list lab | jq -e '.inbox[0].message=="Draft ready"'
job="$(submit news '{}' fetch)"
approve "$job"
finished lab "$job" | jq -e '(.result.text|fromjson|.palette)=="lagoon"'
job="$(submit redirect '{}' redirect)"
approve "$job"
finished lab "$job" failed | jq -e '.attempts==1'
! grep -q '/forbidden' "$BIFROST_DATA_DIR/endpoint.log" || exit 1
job="$(submit classify '{"prompt":"winter blue ocean"}' cool)"
approve "$job"
finished lab "$job" | jq -e '.result.text=="cool"'
job="$(submit classify '{"prompt":"summer red flame"}' warm)"
approve "$job"
finished lab "$job" | jq -e '.result.text=="warm"'
job="$(submit snapshot '{}' palette)"
approve "$job"
finished lab "$job" | jq -e '.result.total==0'
job="$(submit alert '{"message":"Do not deliver"}' cancel)"
plugin jobs cancel lab "$job"
finished lab "$job" cancelled | jq -e '.attempts==0'
plugin events subscribe lab studio.reminder receive
job="$(submit reminder "{\"at\":$(($(date +%s)+7)),\"payload\":{\"note\":\"after restart\"}}" later)"
plugin jobs show lab "$job" | jq -e '.runs_utc_ms|length==1'
approve "$job"
stop_service
start_service
finished lab "$job" | jq -e '.result.received==3'
plugin run lab latest | jq -e '.output.last.payload.note=="after restart"'
plugin jobs revoke lab digest
if submit digest '{"text":"abc"}' again 2>/dev/null; then exit 1; fi
plugin audit | jq -e 'any(.[];.action=="job.approve")'
echo "Plugin async E2E passed"
