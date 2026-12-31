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
export BIFROST_MANAGER_CALLBACK_DEBOUNCE_MS=80

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_DIR="$(cd "$SCRIPT_DIR/../.." && pwd)"
BIFROST_BIN="${BIFROST_BIN:-$REPO_DIR/target/debug/bifrost}"

case "${BIFROST_BIN//\\//}" in
  target/release/bifrost|*/target/release/bifrost|target/release/bifrost.exe|*/target/release/bifrost.exe)
    echo "[im-agent-manager-e2e] SKIP fake OpenAPI: release build rejects Feishu loopback by design"
    exit 0
    ;;
esac

TEST_DIR="$(mktemp -d "${TMPDIR:-/tmp}/bifrost-agent-manager-e2e.XXXXXX")"
BIFROST_LOG="$TEST_DIR/bifrost.log"
FEISHU_LOG="$TEST_DIR/feishu_requests.jsonl"
PROMPT_LOG="$TEST_DIR/prompts.jsonl"
REPO_FIXTURE="$TEST_DIR/demo-repo"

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
    echo "[im-agent-manager-e2e] kept test dir: $TEST_DIR" >&2
  else
    rm -rf "$TEST_DIR"
  fi
}
trap cleanup EXIT

if [[ "${SKIP_BUILD:-false}" != "true" ]]; then
  SKIP_FRONTEND_BUILD=1 cargo build --bin bifrost
fi

# 1. Verify CLI help surface
AGENT_HELP="$("$BIFROST_BIN" agent --help)"
for sub in spawn list status logs send guide stop archive ask answer sessions adopt devices workspaces; do
  grep -Eq "^[[:space:]]+${sub}[[:space:]]+" <<<"$AGENT_HELP" || {
    echo "missing bifrost agent subcommand in help: $sub" >&2
    exit 1
  }
done
IM_ADD_HELP="$("$BIFROST_BIN" im provider add --help)"
grep -Fq -- "--mode" <<<"$IM_ADD_HELP"
grep -Fq -- "--manager-workspace" <<<"$IM_ADD_HELP"

# 2. Prepare temp git repo for Phase 2 worktree testing
mkdir -p "$REPO_FIXTURE"
git -C "$REPO_FIXTURE" init -q
git -C "$REPO_FIXTURE" config user.email "e2e@example.com"
git -C "$REPO_FIXTURE" config user.name "Bifrost E2E"
printf '# Demo Repo\n' >"$REPO_FIXTURE/README.md"
git -C "$REPO_FIXTURE" add README.md
git -C "$REPO_FIXTURE" commit -q -m "init"

# 3. Prepare fake remote dispatch binary for Phase 3
FAKE_REMOTE_BIN="$TEST_DIR/fake-remote-bifrost.sh"
cat >"$FAKE_REMOTE_BIN" <<'SH'
#!/bin/sh
echo "REMOTE_E2E_EXECUTED: $*"
exit 0
SH
chmod +x "$FAKE_REMOTE_BIN"
export BIFROST_MANAGER_REMOTE_BIN="$FAKE_REMOTE_BIN"

# 4. Seed sanitized paired remote device in BIFROST_DATA_DIR
cat >"$TEST_DIR/remote-connections.json" <<'JSON'
{
  "version": 2,
  "connections": [
    {
      "client_instance_id": "client-sg-e2e-001",
      "device_name": "sg-e2e",
      "platform": "linux",
      "relay_url": "https://relay.example.com",
      "grant_id": "g-e2e",
      "grant_mode": "permanent",
      "caller_fingerprint": "fp-e2e",
      "connected_at": 1700000000,
      "auth_method": "ssh_key",
      "shared_secret_encrypted": "DO_NOT_LEAK_SECRET",
      "grant_session_token": "DO_NOT_LEAK_TOKEN",
      "grant_session_expires_at": "2099-01-01T00:00:00Z"
    }
  ]
}
JSON

# 5. Start fake Feishu OpenAPI server (supports CardKit + messages + bot/v3/info)
python3 - "$FEISHU_PORT" "$FEISHU_LOG" <<'PY' &
import http.server
import json
import sys

port = int(sys.argv[1])
log_path = sys.argv[2]
seq = 0

class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, fmt, *args):
        pass

    def _reply(self, payload):
        raw = json.dumps(payload).encode("utf-8")
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def do_GET(self):
        with open(log_path, "a", encoding="utf-8") as f:
            f.write(json.dumps({"method": "GET", "path": self.path}) + "\n")
        if self.path.endswith("/bot/v3/info"):
            self._reply({"code": 0, "bot": {"open_id": "ou_e2e_bot", "app_name": "E2EBot"}})
        else:
            self._reply({"code": 0, "data": {}})

    def do_POST(self):
        global seq
        length = int(self.headers.get("Content-Length", "0"))
        body = self.rfile.read(length).decode("utf-8", errors="replace")
        try:
            parsed = json.loads(body) if body else {}
        except Exception:
            parsed = {"raw": body}
        with open(log_path, "a", encoding="utf-8") as f:
            f.write(json.dumps({"method": "POST", "path": self.path, "body": parsed}, ensure_ascii=False) + "\n")
        if self.path.endswith("/auth/v3/tenant_access_token/internal"):
            self._reply({"code": 0, "tenant_access_token": "tok_e2e", "expire": 7200})
        elif self.path.endswith("/cardkit/v1/cards"):
            seq += 1
            self._reply({"code": 0, "data": {"card_id": f"card_e2e_{seq}"}})
        else:
            seq += 1
            self._reply({"code": 0, "data": {"message_id": f"om_e2e_{seq}"}})

    def do_PUT(self):
        length = int(self.headers.get("Content-Length", "0"))
        _ = self.rfile.read(length)
        self._reply({"code": 0, "data": {}})

    def do_PATCH(self):
        length = int(self.headers.get("Content-Length", "0"))
        _ = self.rfile.read(length)
        self._reply({"code": 0, "data": {}})

http.server.HTTPServer(("127.0.0.1", port), Handler).serve_forever()
PY
FEISHU_PID=$!

# 6. Start isolated Bifrost instance
BIFROST_DATA_DIR="$TEST_DIR" "$BIFROST_BIN" start \
  --host 127.0.0.1 \
  -p "$BIFROST_PORT" \
  --unsafe-ssl \
  --skip-cert-check \
  --no-system-proxy \
  "${START_EXTRA_ARGS[@]}" \
  >"$BIFROST_LOG" 2>&1 &
BIFROST_PID=$!

for _ in $(seq 1 160); do
  if curl -fsS --noproxy '*' "http://127.0.0.1:$BIFROST_PORT/_bifrost/api/proxy/address" >/dev/null 2>&1; then
    break
  fi
  sleep 0.25
done
curl -fsS --noproxy '*' "http://127.0.0.1:$BIFROST_PORT/_bifrost/api/proxy/address" >/dev/null

# 7. Configure mock runner + 2 providers (default manager vs explicit direct)
python3 - "$BIFROST_PORT" "$FEISHU_PORT" "$REPO_FIXTURE" "$PROMPT_LOG" <<'PY'
import json
import sys
import urllib.request

port, feishu_port, repo_dir, prompt_log = sys.argv[1:5]
base = f"http://127.0.0.1:{port}/_bifrost/api/im-gateway"

def req(path, payload, method="POST"):
    r = urllib.request.Request(
        base + path,
        data=json.dumps(payload, ensure_ascii=False).encode(),
        headers={"content-type": "application/json"},
        method=method,
    )
    with urllib.request.urlopen(r, timeout=30) as resp:
        assert resp.status in (200, 201, 202), resp.read().decode()
        return json.loads(resp.read().decode())

runner_code = f"""
import json, os, sys
prompt = sys.stdin.read()
with open({prompt_log!r}, "a", encoding="utf-8") as f:
    f.write(json.dumps({{"cwd": os.getcwd(), "prompt": prompt}}, ensure_ascii=False) + "\\n")
print(json.dumps({{"type": "tool_started", "title": "exec", "content": "check repo"}}))
print(json.dumps({{"type": "assistant_final", "content": "E2E_RUNNER_OK"}}))
"""

req("/chat/config", {
    "version": 1,
    "defaultRunnerId": "e2e-mock",
    "runners": {
        "e2e-mock": {
            "enabled": True,
            "adapter": "mock",
            "adapterConfig": {"executable": sys.executable, "args": ["-c", runner_code]},
            "injectBifrostTools": False,
            "skillPaths": [],
            "deliveryMode": "final_reply",
        }
    },
    "channels": {},
}, "PATCH")

req("/agent", {
    "enabled": True,
    "runner": "e2e-mock",
    "work_dir": repo_dir,
}, "PATCH")

req("/providers", {
    "id": "mgr-alpha",
    "provider_type": "feishu",
    "display_name": "Alpha Manager",
    "enabled": True,
    "base_url": f"http://127.0.0.1:{feishu_port}/open-apis",
    "app_id": "cli_mgr_alpha",
    "app_secret": "sec_alpha",
    "owner_open_id": "ou_e2e_owner",
    "event_connection_enabled": False,
}, "POST")

req("/providers", {
    "id": "mgr-beta",
    "provider_type": "feishu",
    "display_name": "Beta Direct",
    "enabled": True,
    "base_url": f"http://127.0.0.1:{feishu_port}/open-apis",
    "app_id": "cli_mgr_beta",
    "app_secret": "sec_beta",
    "owner_open_id": "ou_e2e_owner",
    "event_connection_enabled": False,
    "agent_config": {"mode": "direct"},
}, "POST")
PY

# 8. Verify per-provider isolated workspaces & default manager mode via CLI
WS_JSON="$("$BIFROST_BIN" -H 127.0.0.1 -p "$BIFROST_PORT" agent workspaces --json)"
python3 - "$WS_JSON" <<'PY'
import json, sys
data = json.loads(sys.argv[1])
by_id = {w["providerId"]: w for w in data["workspaces"]}
assert by_id["mgr-alpha"]["mode"] == "manager", by_id
assert by_id["mgr-beta"]["mode"] == "direct", by_id
assert by_id["mgr-alpha"]["workspacePath"] != by_id["mgr-beta"]["workspacePath"]
PY

# 9. Verify Phase 3 sanitized devices CLI (no secret leakage!)
DEV_JSON="$("$BIFROST_BIN" -H 127.0.0.1 -p "$BIFROST_PORT" agent devices --json)"
python3 - "$DEV_JSON" <<'PY'
import json, sys
raw = sys.argv[1]
assert "DO_NOT_LEAK_SECRET" not in raw
assert "DO_NOT_LEAK_TOKEN" not in raw
devs = json.loads(raw)["devices"]
assert any(d["isLocal"] for d in devs)
assert any(d["deviceName"] == "sg-e2e" and not d["expired"] for d in devs)
PY

# 10. Phase 1+2: Spawn local worker with isolated git worktree + Feishu progress card via CLI
SPAWN_JSON="$("$BIFROST_BIN" -H 127.0.0.1 -p "$BIFROST_PORT" agent spawn \
  "Implement feature X" \
  --name "Feature X Worker" \
  --provider mgr-alpha \
  --parent-session "mgr-alpha:ou_e2e_owner" \
  --runner e2e-mock \
  --cwd "$REPO_FIXTURE" \
  --worktree \
  --branch "feat/e2e-x" \
  --receive-id-type chat_id \
  --receive-id oc_e2e_chat \
  --json)"

TASK_ID="$(python3 -c 'import json,sys; print(json.loads(sys.argv[1])["task"]["taskId"])' "$SPAWN_JSON")"
CARD_ID="$(python3 -c 'import json,sys; print(json.loads(sys.argv[1])["task"]["progressCardMessageId"])' "$SPAWN_JSON")"
WT_PATH="$(python3 -c 'import json,sys; print(json.loads(sys.argv[1])["task"]["worktreePath"])' "$SPAWN_JSON")"
test -n "$TASK_ID"
test -n "$CARD_ID"
test -d "$WT_PATH"

# Wait for worker to complete
for _ in $(seq 1 80); do
  ST="$("$BIFROST_BIN" -H 127.0.0.1 -p "$BIFROST_PORT" agent status "$TASK_ID" --json \
    | python3 -c 'import json,sys; print(json.load(sys.stdin)["task"]["status"])')"
  if [[ "$ST" == "completed" ]]; then
    break
  fi
  sleep 0.1
done
[[ "$ST" == "completed" ]]

"$BIFROST_BIN" -H 127.0.0.1 -p "$BIFROST_PORT" agent logs "$TASK_ID" --json | grep -q "E2E_RUNNER_OK"
"$BIFROST_BIN" -H 127.0.0.1 -p "$BIFROST_PORT" agent list --provider mgr-alpha --json | grep -q "$TASK_ID"

# 11. Core UX: Reply in thread under Worker's Feishu progress card -> Priority Worker Context!
sleep 0.5
curl -fsS --noproxy '*' -X POST \
  "http://127.0.0.1:$BIFROST_PORT/_bifrost/api/im-gateway/debug/mock-inbound" \
  -H "content-type: application/json" \
  -d "{\"providerId\":\"mgr-alpha\",\"chatId\":\"oc_e2e_chat\",\"chatType\":\"p2p\",\"userId\":\"ou_e2e_owner\",\"messageId\":\"om_thread_msg_1\",\"eventId\":\"evt_thread_1\",\"rootId\":\"$CARD_ID\",\"threadId\":\"omt_card_1\",\"text\":\"顺便帮这个 worker 补一下边界单测\"}" \
  >/dev/null

python3 - "$PROMPT_LOG" "$TASK_ID" <<'PY'
import json, sys, time
prompt_log, task_id = sys.argv[1:3]
found = False
for _ in range(80):
    try:
        lines = [json.loads(l) for l in open(prompt_log, encoding="utf-8") if l.strip()]
    except FileNotFoundError:
        lines = []
    for item in lines:
        if (
            "[Priority Worker Context" in item["prompt"]
            and f"Priority Task ID: {task_id}" in item["prompt"]
            and "agent-manager/mgr-alpha" in item["cwd"]
            and "顺便帮这个 worker 补一下边界单测" in item["prompt"]
        ):
            found = True
            break
    if found:
        break
    time.sleep(0.1)
assert found, f"Priority Worker Context not observed for {task_id}"
worker = next(item["prompt"] for item in lines if "[Bifrost Managed Worker Context]" in item["prompt"])
policy, task = worker.split("Task ID:", 1)
assert "agent spawn" in policy and "mcp__bifrost" in policy
assert task.lstrip().startswith(task_id) and f"agent ask {task_id}" in task
assert "[Bifrost IM Outbound Context" not in worker
PY

# 12. Phase 2: Ask + Feishu Choice Card + `/manager_choice` callback + Adopt + Archive worktree cleanup
"$BIFROST_BIN" -H 127.0.0.1 -p "$BIFROST_PORT" agent ask "$TASK_ID" \
  --question "Approve release?" --option "Approve" --option "Hold" --json >/dev/null

curl -fsS --noproxy '*' -X POST \
  "http://127.0.0.1:$BIFROST_PORT/_bifrost/api/im-gateway/debug/mock-inbound" \
  -H "content-type: application/json" \
  -d "{\"providerId\":\"mgr-alpha\",\"chatId\":\"oc_e2e_chat\",\"chatType\":\"p2p\",\"userId\":\"ou_e2e_owner\",\"messageId\":\"om_choice_1\",\"eventId\":\"evt_choice_1\",\"text\":\"/manager_choice $TASK_ID 0\"}" \
  >/dev/null

for _ in $(seq 1 80); do
  ST="$("$BIFROST_BIN" -H 127.0.0.1 -p "$BIFROST_PORT" agent status "$TASK_ID" --json \
    | python3 -c 'import json,sys; print(json.load(sys.stdin)["task"]["status"])')"
  if [[ "$ST" == "completed" ]]; then
    break
  fi
  sleep 0.1
done
[[ "$ST" == "completed" ]]

"$BIFROST_BIN" -H 127.0.0.1 -p "$BIFROST_PORT" agent archive "$TASK_ID" --cleanup-worktree --json | grep -q '"worktreeRemoved": true'
test ! -d "$WT_PATH"

ADOPT_JSON="$("$BIFROST_BIN" -H 127.0.0.1 -p "$BIFROST_PORT" agent adopt ext-cli-session-42 \
  --adapter codex --provider mgr-alpha --name "Adopted Terminal" --json)"
grep -q '"role": "adopted"' <<<"$ADOPT_JSON"

# 13. Phase 3: Cross-device remote spawn via CLI
REM_JSON="$("$BIFROST_BIN" -H 127.0.0.1 -p "$BIFROST_PORT" agent spawn \
  "Check remote uptime" \
  --name "Remote Uptime" \
  --provider mgr-alpha \
  --device sg-e2e \
  --silent \
  --no-notify \
  --json)"
REM_ID="$(python3 -c 'import json,sys; print(json.loads(sys.argv[1])["task"]["taskId"])' "$REM_JSON")"
for _ in $(seq 1 80); do
  REM_DETAIL="$("$BIFROST_BIN" -H 127.0.0.1 -p "$BIFROST_PORT" agent status "$REM_ID" --json)"
  REM_ST="$(python3 -c 'import json,sys; print(json.loads(sys.argv[1])["task"]["status"])' "$REM_DETAIL")"
  if [[ "$REM_ST" == "completed" ]]; then
    break
  fi
  sleep 0.1
done
[[ "$REM_ST" == "completed" ]]
grep -q "REMOTE_E2E_EXECUTED" <<<"$REM_DETAIL"

# 14. Verify CLI provider mode update switch
"$BIFROST_BIN" -H 127.0.0.1 -p "$BIFROST_PORT" im provider update mgr-beta --mode manager
"$BIFROST_BIN" -H 127.0.0.1 -p "$BIFROST_PORT" agent workspaces --provider mgr-beta --json | grep -q '"mode": "manager"'

echo "[im-agent-manager-e2e] ALL 3 PHASES PASS"
