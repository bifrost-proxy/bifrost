#!/usr/bin/env bash
# Owner opt-in and nonce binding over real CLI / Admin HTTP. The Rust fixture
# additionally exercises individual revocation after dropping a Manager lease.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
source "$ROOT/e2e-tests/test_utils/process.sh"
BIN="${BIFROST_BIN:-$ROOT/target/debug/bifrost}"
export BIFROST_DISABLE_TRAY=1 BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT=1
export BIFROST_SYSTEM_PROXY_DISABLE_LIFECYCLE_HELPER=1
unset BIFROST_MANAGER_TASK_ID BIFROST_MANAGER_SESSION BIFROST_EXTERNAL_CLI_WORKER BIFROST_PLUGIN_AGENT_TOKEN BIFROST_PLUGIN_TOKEN BIFROST_PLUGIN_PORT
port="$(allocate_free_port)"
[[ "$port" != 9900 ]]
plugin() { "$BIN" -p "$port" plugin "$@" --json; }
own_dir=""
pid=""
cleanup() {
    if [[ -n "$pid" ]]; then
        kill -INT "$pid" 2>/dev/null || true
        wait "$pid" || true
    fi
    if [[ "$own_dir" == "$ROOT"/.bifrost-e2e-delegation.* ]]; then rm -rf "$own_dir"; fi
}
trap cleanup EXIT
if [[ "${1:-}" == --from-test ]]; then
    [[ "$BIFROST_DATA_DIR" == "$ROOT"/.bifrost-e2e-delegation.* && -s "$BIFROST_DATA_DIR/plugins.sqlite3" ]]
    owner="${DELEGATION_TEST_OWNER:?}"
    unset DELEGATION_TEST_OWNER
else
    own_dir="$(mktemp -d "$ROOT/.bifrost-e2e-delegation.XXXXXX")"
    export BIFROST_DATA_DIR="$own_dir"
    owner="$(plugin init | jq -er .token)"
fi
mark_e2e_data_root "$BIFROST_DATA_DIR"
"$BIN" start -p "$port" --no-system-proxy --skip-cert-check --access-mode local_only >"$BIFROST_DATA_DIR/service.log" 2>&1 &
pid=$!
wait_for_http_ready "http://127.0.0.1:$port/_bifrost/api/proxy/address"
export BIFROST_PLUGIN_TOKEN="$owner"
if [[ -n "$own_dir" ]]; then
    plugin install "$ROOT/examples/plugins/async-lab" >/dev/null
    plugin create async-lab a --space demo >/dev/null
else
    job="$(plugin jobs list a | jq -er '.jobs[]|select(.status=="pending" and .delegation.role=="manager")|.id')"
    review="$(plugin jobs show a "$job" | jq -er .confirm)"
    plugin jobs undelegate a "$job" | jq -e .ok
    if plugin jobs approve a "$job" --confirm "$review" 2>/dev/null; then exit 1; fi
    plugin jobs show a "$job" | jq -e '.delegation.revoked and .status=="cancelled" and .attempts==0'
    plugin audit | jq -e 'any(.[];.action=="job.undelegate")'
fi
code="$(plugin jobs preview a digest --delegate-seconds 3600 | jq -er 'select(.delegate_seconds==3600) | .confirm')"
if plugin jobs grant a digest --confirm "$code" 2>/dev/null; then exit 1; fi
plugin jobs grant a digest --delegate-seconds 3600 --confirm "$code" | jq -e .ok
if plugin jobs grant a digest --delegate-seconds 3600 --confirm "$code" 2>/dev/null; then exit 1; fi
plugin jobs list a | jq -e 'any(.capabilities[];.capability.id=="digest" and .granted and .delegate_seconds==3600)'
member="$(plugin mount a --provider synthetic --member parent --permissions operate | jq -er .token)"
if BIFROST_PLUGIN_TOKEN="$member" plugin jobs list a 2>/dev/null; then exit 1; fi
job="$(BIFROST_PLUGIN_TOKEN="$member" plugin run a submit --key normal --input '{"capability":"digest","params":{"text":"family"}}' | jq -er '.jobs[0]')"
plugin jobs show a "$job" | jq -e '.delegation==null'
if plugin jobs undelegate a "$job" 2>/dev/null; then exit 1; fi
plugin jobs revoke a digest | jq -e .ok
plugin jobs list a | jq -e 'any(.capabilities[];.capability.id=="digest" and (.granted|not) and .delegate_seconds==null)'
plugin audit | jq -e 'any(.[];.action=="job.delegation_limit" and .outcome=="3600")'
echo "Plugin delegation E2E passed"
