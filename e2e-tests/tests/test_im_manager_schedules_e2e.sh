#!/usr/bin/env bash
set -euo pipefail

unset BIFROST_DETACHED_DAEMON_CHILD
unset BIFROST_EXTERNAL_CLI_WORKER
unset BIFROST_DESKTOP_CORE
unset BIFROST_EXTERNAL_CLI_WORKER_BOOTSTRAP_PROTOCOL
unset BIFROST_EXTERNAL_CLI_WORKER_BOOTSTRAP_REQUEST_PATH
unset BIFROST_EXTERNAL_CLI_WORKER_BOOTSTRAP_RUNS_ROOT
export BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT=1
export BIFROST_DISABLE_TRAY=1
export CARGO_NET_OFFLINE="${CARGO_NET_OFFLINE:-true}"
export HTTP_PROXY=http://127.0.0.1:9
export HTTPS_PROXY=http://127.0.0.1:9
export ALL_PROXY=http://127.0.0.1:9
export NO_PROXY=127.0.0.1,localhost
export http_proxy="$HTTP_PROXY"
export https_proxy="$HTTPS_PROXY"
export all_proxy="$ALL_PROXY"
export no_proxy="$NO_PROXY"
export BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL=1
export BIFROST_SCHEDULE_MAX_PER_PROVIDER=3

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_DIR="$(cd "$SCRIPT_DIR/../.." && pwd)"
BIFROST_BIN="${BIFROST_BIN:-$REPO_DIR/target/debug/bifrost}"

case "${BIFROST_BIN//\\//}" in
  target/release/bifrost|*/target/release/bifrost|target/release/bifrost.exe|*/target/release/bifrost.exe)
    echo "[im-manager-schedules-e2e] SKIP fake OpenAPI: release build rejects Feishu loopback by design"
    exit 0
    ;;
esac

TEST_DIR="$(mktemp -d "${TMPDIR:-/tmp}/bifrost-manager-schedules-e2e.XXXXXX")"
BIFROST_LOG="$TEST_DIR/bifrost.log"
FEISHU_LOG="$TEST_DIR/feishu_requests.jsonl"

pick_port() {
  python3 - <<'PY'
import socket
with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
    s.bind(("127.0.0.1", 0))
    print(s.getsockname()[1])
PY
}

BIFROST_PORT="${BIFROST_PORT:-$(pick_port)}"
FEISHU_PORT="$(pick_port)"
START_EXTRA_ARGS=()
if [[ "$(uname -s)" != "Linux" ]]; then
  START_EXTRA_ARGS+=(--no-tray)
fi

cleanup() {
  if [[ -n "${BIFROST_PID:-}" ]]; then
    kill "$BIFROST_PID" >/dev/null 2>&1 || true
    wait "$BIFROST_PID" >/dev/null 2>&1 || true
  fi
  if [[ -n "${FEISHU_PID:-}" ]]; then
    kill "$FEISHU_PID" >/dev/null 2>&1 || true
    wait "$FEISHU_PID" >/dev/null 2>&1 || true
  fi
  if [[ "${KEEP_TEST_DIR:-false}" == "true" ]]; then
    echo "[im-manager-schedules-e2e] kept test dir: $TEST_DIR" >&2
  else
    rm -rf "$TEST_DIR"
  fi
}
trap cleanup EXIT

if [[ "${SKIP_BUILD:-false}" != "true" ]]; then
  SKIP_FRONTEND_BUILD=1 cargo build --bin bifrost
fi

# 1. Verify CLI help surface
SCHED_HELP="$("$BIFROST_BIN" agent schedule --help)"
for sub in list preview add get update pause resume run logs delete; do
  grep -Eq "^[[:space:]]+${sub}[[:space:]]+" <<<"$SCHED_HELP" || {
    echo "missing bifrost agent schedule subcommand in help: $sub" >&2
    exit 1
  }
done

# 2. Start fake Feishu OpenAPI server
python3 - "$FEISHU_PORT" "$FEISHU_LOG" <<'PY' &
import http.server, json, sys

port = int(sys.argv[1])
log_path = sys.argv[2]
seq = 0

class Handler(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        global seq
        length = int(self.headers.get("Content-Length", "0"))
        raw = self.rfile.read(length).decode("utf-8", errors="replace")
        try:
            body = json.loads(raw) if raw else {}
        except Exception:
            body = {"raw": raw}
        with open(log_path, "a", encoding="utf-8") as f:
            f.write(json.dumps({"path": self.path, "body": body}, ensure_ascii=False) + "\n")
        if "tenant_access_token" in self.path:
            resp = {"code": 0, "tenant_access_token": "tok_e2e_sched", "expire": 7200}
        else:
            seq += 1
            resp = {"code": 0, "data": {"message_id": f"om_sched_{seq}"}}
        data = json.dumps(resp).encode("utf-8")
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)
    def log_message(self, fmt, *args):
        pass

http.server.ThreadingHTTPServer(("127.0.0.1", port), Handler).serve_forever()
PY
FEISHU_PID=$!

# 3. Start isolated Bifrost server
export BIFROST_DATA_DIR="$TEST_DIR/data"
mkdir -p "$BIFROST_DATA_DIR"
"$BIFROST_BIN" start --host 127.0.0.1 -p "$BIFROST_PORT" --unsafe-ssl --skip-cert-check --no-system-proxy "${START_EXTRA_ARGS[@]}" >"$BIFROST_LOG" 2>&1 &
BIFROST_PID=$!

API_BASE="http://127.0.0.1:${BIFROST_PORT}/_bifrost/api/im-gateway"
for _ in $(seq 1 80); do
  if curl -fsS --noproxy '*' "http://127.0.0.1:${BIFROST_PORT}/_bifrost/api/proxy/address" >/dev/null 2>&1; then
    break
  fi
  sleep 0.25
done
curl -fsS --noproxy '*' "http://127.0.0.1:${BIFROST_PORT}/_bifrost/api/proxy/address" >/dev/null

# 4. Configure mock External CLI runner + Manager-mode Feishu provider
curl -fsS --noproxy '*' -X PATCH "${API_BASE}/chat/config" \
  -H "Content-Type: application/json" \
  -d '{
    "version": 1,
    "defaultRunnerId": "mock-mgr",
    "runners": {
      "mock-mgr": {
        "enabled": true,
        "adapter": "mock",
        "adapterConfig": {
          "executable": "sh",
          "args": ["-c", "input=$(cat); if printf \"%s\" \"$input\" | grep -q SILENT_PROBE; then printf \"%s\\n\" '\''{\"type\":\"assistant_final\",\"content\":\"NO_ACTION\"}'\''; elif printf \"%s\" \"$input\" | grep -q FORCE_FAIL; then exit 3; else printf \"%s\\n\" '\''{\"type\":\"assistant_final\",\"content\":\"Scheduled Manager Digest OK\"}'\''; fi"]
        },
        "injectBifrostTools": false,
        "skillPaths": [],
        "deliveryMode": "final_reply"
      }
    },
    "channels": {}
  }' >/dev/null

curl -fsS --noproxy '*' -X POST "${API_BASE}/providers" \
  -H "Content-Type: application/json" \
  -d "{
    \"id\": \"feishu-e2e\",
    \"provider_type\": \"feishu\",
    \"display_name\": \"Feishu E2E Manager\",
    \"enabled\": true,
    \"base_url\": \"http://127.0.0.1:${FEISHU_PORT}/open-apis\",
    \"app_id\": \"cli_e2e_sched\",
    \"secret_ref\": \"sec_e2e\",
    \"owner_open_id\": \"ou_e2e_owner\",
    \"event_connection_enabled\": false,
    \"agent_config\": { \"mode\": \"manager\" }
  }" >/dev/null

# 5. CLI preview & create Cron Manager schedule
PREVIEW_OUT="$("$BIFROST_BIN" -H 127.0.0.1 -p "$BIFROST_PORT" agent schedule preview "Morning Digest" \
  --provider feishu-e2e \
  --cron "0 9 * * 1-5" --timezone "Asia/Shanghai" \
  --prompt "Summarize morning status" \
  --session-mode manager_session --delivery auto \
  --runner mock-mgr --effort low --max-failures 2 \
  --idempotency-key "e2e-morning-1" --json)"
echo "$PREVIEW_OUT" | python3 -c 'import json,sys; d=json.load(sys.stdin); assert len(d["upcoming_run_times"])==3 and d["schedule"]["task_type"]=="manager"'

ADD_OUT="$("$BIFROST_BIN" -H 127.0.0.1 -p "$BIFROST_PORT" agent schedule add "Morning Digest" \
  --provider feishu-e2e \
  --cron "0 9 * * 1-5" --timezone "Asia/Shanghai" \
  --prompt "Summarize morning status" \
  --session-mode manager_session --delivery auto \
  --runner mock-mgr --effort low --max-failures 2 \
  --idempotency-key "e2e-morning-1" --json)"
SCHED_ID="$(echo "$ADD_OUT" | python3 -c 'import json,sys; print(json.load(sys.stdin)["schedule"]["id"])')"

# 6. Trigger immediately via CLI -> delivers native Feishu post bubble
RUN_OUT="$("$BIFROST_BIN" -H 127.0.0.1 -p "$BIFROST_PORT" agent schedule run "$SCHED_ID" --json)"
echo "$RUN_OUT" | python3 -c 'import json,sys; d=json.load(sys.stdin); assert d["run"]["status"]=="success" and d["run"]["delivery_status"]=="delivered"'
grep -Fq '"msg_type": "post"' "$FEISHU_LOG"

# 7. One-shot silent NO_ACTION schedule -> executes once, suppresses IM message, auto-disables
ONCE_OUT="$("$BIFROST_BIN" -H 127.0.0.1 -p "$BIFROST_PORT" agent schedule add "Silent One-Shot" \
  --provider feishu-e2e --in 30m \
  --prompt "SILENT_PROBE" \
  --session-mode isolated_manager --delivery auto --runner mock-mgr --json)"
ONCE_ID="$(echo "$ONCE_OUT" | python3 -c 'import json,sys; print(json.load(sys.stdin)["schedule"]["id"])')"
FEISHU_LINES_BEFORE="$(wc -l < "$FEISHU_LOG")"
ONCE_RUN="$("$BIFROST_BIN" -H 127.0.0.1 -p "$BIFROST_PORT" agent schedule run "$ONCE_ID" --json)"
echo "$ONCE_RUN" | python3 -c 'import json,sys; d=json.load(sys.stdin); assert d["run"]["delivery_status"]=="silent_no_action"'
FEISHU_LINES_AFTER="$(wc -l < "$FEISHU_LOG")"
[[ "$FEISHU_LINES_BEFORE" -eq "$FEISHU_LINES_AFTER" ]]

ONCE_GET="$("$BIFROST_BIN" -H 127.0.0.1 -p "$BIFROST_PORT" agent schedule get "$ONCE_ID" --json)"
echo "$ONCE_GET" | python3 -c 'import json,sys; d=json.load(sys.stdin); assert d["schedule"]["enabled"] is False and d["schedule"]["run_count"]==1'

# 8. Security guardrail: worker session is rejected with HTTP 403
WORKER_STATUS="$(curl -s --noproxy '*' -o /dev/null -w '%{http_code}' -X POST "${API_BASE}/manager/schedules" \
  -H "Content-Type: application/json" \
  -H "X-Bifrost-Session-Key: mgr-worker:feishu-e2e:wt_rogue" \
  -d '{"name":"Rogue","providerId":"feishu-e2e","trigger":{"type":"interval","every_ms":60000},"prompt":"boom"}')"
[[ "$WORKER_STATUS" == "403" ]]

# 9. Circuit breaker: 2 consecutive failures auto-pause schedule, resume resets state
"$BIFROST_BIN" -H 127.0.0.1 -p "$BIFROST_PORT" agent schedule update "$SCHED_ID" --prompt "FORCE_FAIL" --json >/dev/null
"$BIFROST_BIN" -H 127.0.0.1 -p "$BIFROST_PORT" agent schedule run "$SCHED_ID" --json >/dev/null || true
"$BIFROST_BIN" -H 127.0.0.1 -p "$BIFROST_PORT" agent schedule run "$SCHED_ID" --json >/dev/null || true
AFTER_FAIL="$("$BIFROST_BIN" -H 127.0.0.1 -p "$BIFROST_PORT" agent schedule get "$SCHED_ID" --json)"
echo "$AFTER_FAIL" | python3 -c 'import json,sys; s=json.load(sys.stdin)["schedule"]; assert s["enabled"] is False and s["consecutive_failures"]==2 and "auto-paused" in (s.get("auto_paused_reason") or "")'

RESUMED="$("$BIFROST_BIN" -H 127.0.0.1 -p "$BIFROST_PORT" agent schedule resume "$SCHED_ID" --json)"
echo "$RESUMED" | python3 -c 'import json,sys; s=json.load(sys.stdin)["schedule"]; assert s["enabled"] is True and s["consecutive_failures"]==0 and s.get("auto_paused_reason") is None'

# 10. Pause, logs, list, delete
"$BIFROST_BIN" -H 127.0.0.1 -p "$BIFROST_PORT" agent schedule pause "$SCHED_ID" --json >/dev/null
"$BIFROST_BIN" -H 127.0.0.1 -p "$BIFROST_PORT" agent schedule logs "$SCHED_ID" --json | python3 -c 'import json,sys; assert len(json.load(sys.stdin)["runs"])>=3'
"$BIFROST_BIN" -H 127.0.0.1 -p "$BIFROST_PORT" agent schedule list --provider feishu-e2e --json | python3 -c 'import json,sys; assert json.load(sys.stdin)["summary"]["total"]==2'
"$BIFROST_BIN" -H 127.0.0.1 -p "$BIFROST_PORT" agent schedule delete "$SCHED_ID" --json >/dev/null
"$BIFROST_BIN" -H 127.0.0.1 -p "$BIFROST_PORT" agent schedule delete "$ONCE_ID" --json >/dev/null

echo "[im-manager-schedules-e2e] ALL ASSERTIONS PASSED"
