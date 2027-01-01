#!/usr/bin/env bash
# Real owner, member, signed distribution and offline recovery on an isolated local service.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
BIN="${BIFROST_BIN:-$ROOT/target/debug/bifrost}"
export BIFROST_DISABLE_TRAY=1 BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT=1
unset BIFROST_MANAGER_TASK_ID BIFROST_MANAGER_SESSION BIFROST_EXTERNAL_CLI_WORKER BIFROST_PLUGIN_AGENT_TOKEN BIFROST_PLUGIN_TOKEN
work="$(mktemp -d "$ROOT/.bifrost-e2e-lifecycle.XXXXXX")"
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
pub="$(plugin release keygen "$work/key" | jq -er .publisher)"
reject plugin release keygen "$work/key"
plugin release pack "$ROOT/examples/plugins/studio" --key "$work/key" --output "$work/v1.json" >/dev/null
plugin release publish "$work/v1.json" "$work/releases" --publisher "$pub" >/dev/null
reject plugin release publish "$work/v1.json" "$work/releases" --publisher "$pub"
plugin release list "$work/releases" --publisher "$pub" | jq -e 'length==1 and .[0].plugin=="studio"'
plugin release install "$work/releases" studio 1.0.0 --publisher "$pub" | jq -e '.version=="1.0.0"'
plugin create studio sample --space demo >/dev/null
member="$(plugin mount sample --provider test --member reader --permissions browse)"
reader="$(jq -er .token <<<"$member")"
plugin run sample paint --key first --input '{"name":"Sky","color":"#457EDD"}' | jq -e '.revision==1'
bash "$ROOT/examples/plugins/lifecycle/upgrade.sh" "$work/studio2"
plugin release pack "$work/studio2" --key "$work/key" --output "$work/v2.json" >/dev/null
jq '.payload += " "' "$work/v2.json" >"$work/invalid.json"
reject plugin release publish "$work/invalid.json" "$work/releases" --publisher "$pub"
plugin release publish "$work/v2.json" "$work/releases" --publisher "$pub" >/dev/null
reject plugin release install "$work/releases" studio 2.0.0 --publisher unknown
reject plugin install "$work/studio2"
plugin release install "$work/releases" studio 2.0.0 --publisher "$pub" | jq -e '.backup!=null'
BIFROST_PLUGIN_TOKEN="$reader" plugin run sample palette | jq -e '.output.total==1 and .revision==2'
BIFROST_PLUGIN_TOKEN="$reader" reject plugin backup studio
plugin unmount "$(jq -er .mount <<<"$member")" >/dev/null
plugin run sample paint --key second --input '{"name":"Sand","color":"#FDAE33"}' | jq -e '.output.total==2'
snapshot="$(plugin backup studio | jq -er .backup)"
plugin rollback studio 1.0.0 | jq -e '.version=="1.0.0"'
plugin run sample palette | jq -e '.output.total==1'
BIFROST_PLUGIN_TOKEN="$reader" reject plugin run sample palette
plugin restore studio "$snapshot" | jq -e '.version=="2.0.0"'
plugin run sample palette | jq -e '.output.total==2'
plugin history studio | jq -e '(.backups|length)>=4'
plugin uninstall studio >/dev/null
reject plugin install "$work/studio2"
plugin release install "$work/releases" studio 2.0.0 --publisher "$pub" >/dev/null
plugin run sample palette | jq -e '.output.total==2'
rotated="$(plugin credential rotate)"
reject plugin list
reject plugin credential recover <<<"$(jq -er .recovery <<<"$secrets")"
recovery="$(jq -er .recovery <<<"$rotated")"
replaced="$(plugin credential recover <<<"$recovery")"
reject plugin credential recover <<<"$recovery"
BIFROST_PLUGIN_TOKEN="$(jq -er .token <<<"$rotated")" reject plugin list
export BIFROST_PLUGIN_TOKEN="$(jq -er .token <<<"$replaced")"
plugin audit | jq -e 'any(.[];.action=="rotate") and any(.[];.action=="recover") and any(.[];.action=="restore")'
echo 'Plugin lifecycle E2E passed'
