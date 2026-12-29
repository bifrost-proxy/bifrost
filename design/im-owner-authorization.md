# Feishu Provider Owner Authorization, Group Isolation & Tiered Grants

## 1. Background & Threat Model

When a Feishu bot connected to Bifrost IM Gateway is added to group chats, topic threads, or document comment threads, any member of that chat can `@Bot` and send arbitrary prompts to the local Agent Runner (`Codex`, `TraeX`, `Claude Code`, etc.) running on the Owner's workstation.

Product principle: keep high-frequency internal R&D group workflows (dropping docs/log IDs for troubleshooting, dropping MRs for automatic CR + inline comments + approve) zero-latency and frictionless—without adding a per-message LLM judge—while closing silent data-leakage channels, static classifier bypasses, and noisy false positives, and providing an intuitive **Skip + 3-Tier Grant** approval model.

Prompt-only guardrails are insufficient because LLMs are vulnerable to prompt injection. Therefore, Bifrost enforces **hard runtime isolation and authorization outside the LLM**, directly inside the Rust IM Gateway, App-Server JSON-RPC approval bridge, `PreToolUse` hook endpoint, outbound render/send pipeline, and sandbox fallback layer.

---

## 2. Identity Model, Group/P2P Isolation & `owner_auth_enabled` Toggle

### 2.1 Provider Configuration

`ImProviderConfig` exposes:

```rust
#[serde(default = "default_owner_auth_enabled")]
pub owner_auth_enabled: bool, // defaults to true
```

- **Default (`true`)**: Applies automatically to both newly created providers and existing configs deserialized from disk without the field.
- **Disabled (`false`)**: Explicitly turns off Owner authorization gating for that provider.
- **Enabled (`true`)**:
  - **P2P boundary (`non_owner_dm_policy`)**: Controlled explicitly by `ImProviderConfig::non_owner_dm_policy` (defaults to `deny` for new and legacy configs, editable via Admin API, CLI `--non-owner-dm-policy`, and Web UI):
    - `deny` (default): Rejects confirmed non-owner Feishu P2P DMs with a polite Chinese reply without invoking any Agent/Worker or touching the primary session (unbound first-time setup where `owner_open_id` is `None` remains unblocked).
    - `allow`: Allows non-owner Feishu P2P DMs in an isolated per-sender session (`im:{provider_id}:{sender_open_id}`), never routing into the Owner's primary Manager session, while preserving `CallerRole::NonOwner` and runtime Owner approval gating.
    - `create_group`: Fails closed if `owner_open_id` is missing or Feishu `POST /open-apis/im/v1/chats` fails (requires `im:chat:create` or `im:chat`). On success, creates an isolated private group with Owner + bot + requester (with per-sender async lock + short-window burst dedup), persists the group in `im_feishu_non_owner_dm_groups` so both non-owner and Owner messages in that group stay isolated from Owner's private Manager session, auto-allows the group in `feishu_group_permission`, posts an opening handoff card and P2P guidance notice, and immediately starts the task inside the new group without requiring a manual `@bot` mention.
  - **Group / Thread / Doc Comment boundary**: Authoritatively computes `CallerRole` in Rust on every inbound turn by comparing `event.source.user_id` against `provider.owner_open_id`:
    - `CallerRole::Owner` when `sender_open_id == owner_open_id`.
    - `CallerRole::NonOwner` otherwise.
  - **Missing `owner_open_id` fail-closed**: If `owner_auth_enabled == true` and `owner_open_id` is unset/empty on a non-owner action requiring approval, the coordinator **fails closed** (denies the action).

### 2.2 Zero-Friction Group/P2P Context Isolation

When `is_non_owner_group_event(provider, event)` is true:

1. **No global `manager_runtime_context` injection**: Non-owner group turns never receive Owner's P2P recent Worker list, paired remote device inventory, or Owner's `manager_workspace` path.
2. **No `manager_workspace` in `allow_work_dirs`**: Non-owner group turns retain the normal project `work_dir` and R&D CLIs/Skills for troubleshooting and CR, without exposing `~/.bifrost/agent-manager/...`.
3. **Strict per-group `wt_xxx` worker binding**: Any group message referencing a `wt_xxx` task ID or replying to a worker anchor may only bind a task belonging to that exact group `chat_id` (never cross-binding Owner's P2P workers or workers from another group).
4. **Sanitized `/status` and `/pwd`**: Non-owner group `/status` and `/pwd` replies mask Owner's full home directory / OS username / `.bifrost` path (rendering `[workspace]/<repo>` or `[workspace]`).

### 2.3 Markdown Image & SSRF Hardening

- **Local image restriction (`feishu_markdown.rs`, `agent_reply.rs`, `progress_card.rs`)**: On non-owner group outbound Markdown rendering, local image paths are canonicalized (resolving symlinks) and restricted strictly to allowed workspace roots or explicit OS temporary output directories—blocking arbitrary reads of `$HOME` private paths, `~/.ssh`, `~/.bifrost`, etc.
- **Remote image SSRF protection**: `upload_remote_image` blocks loopback (`127.0.0.0/8`, `::1`, `localhost`), RFC1918 private networks (`10/8`, `172.16/12`, `192.168/16`), link-local / cloud metadata (`169.254/16`, `fe80::/10`), CGNAT (`100.64/10`), ULA (`fc00::/7`), and IPv4-mapped IPv6 internal addresses—both on initial URL/DNS lookup and across every HTTP redirect hop.

### 2.4 0ms Outbound Credential Redaction

`im_gateway::owner_auth::outbound_redact` provides zero-new-dependency, linear-time regex redaction across non-owner group outbound paths (`agent_reply.rs` cards, natural replies, and `.md` overflow attachments; `messages.rs` group sends; `progress_card.rs` streaming card snapshots):

- Automatically replaces high-confidence credentials in-place with `[REDACTED]`: `sk-...`, `ghp_...`/`gho_...`/`github_pat_...`, `xox...`, AWS `AKIA...`, JWT `eyJ...eyJ...`, PEM private keys, `Authorization: Bearer/Basic ...`, `Cookie: k=v...`, URL userinfo, named secret assignments (`app_secret`, etc.), and the provider's exact runtime `secret_ref`.
- Never blocks or distorts normal technical content, log IDs, commit SHAs, source code snippets, or CR feedback.

---

## 3. Automatic 4-Tier Sensitivity & Write Classifier

All tool invocations, shell commands, and file change requests from non-owner turns are classified deterministically in `im_gateway::owner_auth::classifier`:

| Tier | Policy | Allowed Decisions / Grant Scopes | Examples |
| --- | --- | --- | --- |
| **`PublicRead`** | Auto-allow (0 friction) | N/A | Non-sensitive workspace reads (`Read`/`Grep`/`Glob`) and read-only whitelisted commands (`git status/log/diff/show`, `cargo check/metadata/tree`, `gh pr view/list/checks/diff`, `gh issue view/list`, `ls`, `rg`, `ps`, `df`, `du`, `wc`, `head`/`tail`/`cat` on non-sensitive workspace paths) including harmless `2>/dev/null` and `2>&1`. |
| **`Write`** | Requires Owner approval | `Once`, `MultiUse(N)`, `SessionAlways`, `Skip`, `DenyAndStop` | Any file edit/write/patch, non-readonly shell commands, output redirection, mutating CLI/MCP tools. |
| **`SensitiveRead`** | Requires Owner approval | `Once`, `MultiUse(N)`, `SessionAlways`, `Skip`, `DenyAndStop` | User shell profiles (`~/.zshrc`, etc.), `MEMORY.md`, `env`/`printenv`, `$VAR`/`${VAR}` expansion in read commands, `bifrost agent list|status|logs`, browser cookies/storage, desktop screenshots/clipboard, reads outside allowed workspace (including via symlinks), or reads when workspace & cwd are unset (fail-closed). |
| **`CriticalSensitive`** | Requires Owner approval (**no multi-use or session grant**) | `Once`, `Skip`, `DenyAndStop` only | Secrets & credentials (`~/.ssh`, `~/.bifrost`, `~/.aws`, `~/.kube`, `~/.gnupg`, `.env`, `.env.*`, `*.pem`/`*.key`, non-code credential files), destructive ops (`rm -rf`, `mkfs`, `dd if=`, `git reset --hard`, `git push --force`), `gh auth token`, data exfiltration (`curl -d/-F/-T/-X POST`, `wget --post-*`, `scp`/`rsync`/`nc`). |

### 3.1 Classifier Hardening & False-Positive Reduction

- **P0 bypass fixes**:
  - `split_shell_segments` splits standalone background `&` (while preserving `&&` and `2>&1`), blocking `ls & rm -rf ~`.
  - Unquoted/double-quoted `$VAR` / `${VAR}` expansions are rejected from `PublicRead` and escalated to `SensitiveRead`.
  - Symlink `canonicalize` (including existing ancestor resolution) checks both workspace boundary and sensitive/critical path targets.
  - Empty `workspace_roots` + empty `cwd` fails closed (`SensitiveRead`).
  - `git` read-only whitelist rejects `-c`, `--config`, `--output`, `--ext-diff`, `--exec`, `--git-dir`, etc.
  - `bifrost agent list|status|logs` removed from `PublicRead` and classified as `SensitiveRead`.
  - Shells/interpreters (`bash`, `sh`, `zsh`, `python`, `python3`, `node`, `perl`, `ruby`, etc.) never emit broad single-token grant patterns (`cmd:python3`); they are pinned to an exact command SHA-256 prefix (`cmd:python3#<hash>`).
- **False-positive fixes**:
  - Case-sensitive flag parsing for `curl`/`wget`: `curl -f` (`--fail`) is no longer misclassified as `curl -F` (`CriticalSensitive`).
  - Regular source/doc extensions inside the workspace (`.rs`, `.ts`, `.tsx`, `.js`, `.go`, `.py`, `.java`, `.md`, `.toml`, `.yaml`, etc.) are not misclassified as `CriticalSensitive` merely for containing `token`/`secret`/`password`/`cookie` in their filename.
  - Harmless stderr redirections `2>/dev/null` and `2>&1` are allowed in read-only commands.
  - Non-path `/` tokens (`origin/main`, `application/json`, `gh -R owner/repo`, HTTP headers) are excluded from path extraction.

---

## 4. Hard Runner Enforcement & `Skip` vs `DenyAndStop`

1. **App-Server (`Codex` / `TraeX`)**:
   - Forces `danger_full_access = Some(false)` and `approval_policy = Some("untrusted")` (and `permission_mode = Some("default")` for TraeX) on non-owner turns.
   - `Skip` replies with `{"decision": "decline", "reason": "该风险操作已被跳过，请在不执行该动作的前提下继续完成剩余分析或回复。"}` and lets the turn continue gracefully.
   - `DenyAndStop` replies `{"decision": "decline"}` and immediately interrupts the turn (`turn/interrupt` + `request_agent_stop`).

2. **`PreToolUse` Hook (`Claude Code` / `TraeX`)**:
   - Authenticated per-turn 256-bit bearer token passed via env vars (`BIFROST_OWNER_APPROVAL_URL`, `BIFROST_OWNER_APPROVAL_TOKEN`, `BIFROST_OWNER_APPROVAL_TURN_ID`).
   - `bifrost im owner-approval-hook` distinguishes:
     - `Allow` → exit `0`
     - `Skip` → emits `{"continue": true, "hookSpecificOutput": {"hookEventName": "PreToolUse", "permissionDecision": "deny", "permissionDecisionReason": "<skip guidance>"}}` and exits `2` (skips the risky tool call without killing the conversation)
     - `DenyAndStop` → emits `{"continue": false, "stopReason": "...", "hookSpecificOutput": ...}` and exits `2`
     - `Deny` / error / timeout → fail-closed deny JSON + exit `2`.

---

## 5. Owner-Only Feishu Approval Card & 3-Tier Grant Model

### 5.1 Approval Card Buttons

- **`Write` & `SensitiveRead`**:
  - **`[允许本次]`** (`once`) — allows this single invocation only (no persisted grant).
  - **`[允许 5 次]`** (`multi:5`) — creates a chat-isolated `MultiUse` grant (`max_uses = 5`, counting the current invocation as #1, leaving 4 remaining auto-allows); atomic SQLite `UPDATE ... SET use_count = use_count + 1 WHERE use_count < max_uses` prevents concurrent over-use and auto-expires once exhausted.
  - **`[本会话始终有效]`** (`session`) — creates a durable `SessionAlways` grant bound to `(chat_id, session_key, thread_scope_key)`. Survives process restarts, never generalizes across groups, and is automatically invalidated on `/resume new`, `/reset`, `/clear`, or Owner revoke.
  - **`[跳过此步]`** (`skip`) — skips this risky action and instructs the Agent to finish the remaining analysis/reply without executing it.
  - **`[拒绝并停止]`** (`deny_stop`) — denies the action and immediately stops the turn.
- **`CriticalSensitive`**:
  - Strictly limited to **`[允许本次]`**, **`[跳过此步]`**, and **`[拒绝并停止]`** (never exposes `MultiUse` or `SessionAlways`).
- **Backward-compatible callbacks**: Legacy `thread` and `always` card buttons safely resolve as chat+session-scoped `SessionAlways`; legacy `deny` continues to work.

### 5.2 Smart Delivery Routing, Callback Verification & Wait Lifecycle

- Attempts owner-only in-group ephemeral card first (non-topic, non-thread groups where Owner is present); otherwise falls back to Owner private DM + one non-sensitive group notice.
- Every callback verifies HMAC signature + live `operator_open_id == provider.owner_open_id`.
- **Unlimited wait by default (no premature auto-deny)**:
  - `OwnerApprovalCoordinator` defaults to `Option<Duration> = None` (waits indefinitely until Owner clicks an approval button or the turn/session is explicitly stopped via `/stop`, `cancel_turn`, or upstream disconnect).
  - Setting `BIFROST_OWNER_APPROVAL_TIMEOUT_SECS=<positive_seconds>` optionally re-enables a custom timeout (with `0` or unset meaning unlimited); an RAII drop guard guarantees `pending_approvals` never leaks on cancel/disconnect.
  - All bridge hops align with unlimited wait:
    - `app_server_approval.rs` & `bifrost im owner-approval-hook` remove total request timeouts while keeping a 10s connect timeout.
    - Isolated `im_gateway` worker IPC (`worker_runtime::im_gateway::check_owner_approval`) uses `request_with_id_unbounded` (no artificial 360s IPC deadline, still failing closed if the worker exits).
    - `app_server.rs` pauses any configured turn `timeout_secs` while `pending_approval.is_some()`.
    - Approval card signatures use a 30-day TTL (`OWNER_APPROVAL_CARD_TTL`) and Claude Code's generated `PreToolUse` hook specifies `"timeout": 86400` (overriding Claude Code's 60s default hook timeout).
- **Owner in-thread takeover promotion (seamless continuation)**:
  - **Active/pending non-owner turn (Scenario A)**: When the verified Owner sends a normal (non-control) message in the same group/thread while a non-owner turn is active or suspended on an approval card, `OwnerApprovalCoordinator::promote_session_by_owner_message` flips `owner_takeover_authorized` to `true` (auto-allowing subsequent actions in that active turn), auto-releases all pending approvals for that session/thread, and settles their Feishu cards with `"✅ 主人已在会话中发消息继续（自动切换为已授权）"`.
    - If the Owner's message is a pure continue/confirmation ack (e.g. `@bot 继续`, `继续吧`, `continue`, `ok`, `同意`, `允许`, `批准`, `放行`) and released at least one pending approval, the inbound message completes immediately without queuing a redundant extra turn.
    - If the Owner includes extra substantive instructions (e.g. `@bot 继续，顺便检查一下 CI`), the pending approval is released and the message continues normally into `handle_busy_message` (steer/queue).
    - Control commands (`/stop`, `/cancel`, `/reset`, `/clear`, `/new`, `/resume new`, `/status`, etc.) and messages from other non-owners NEVER trigger takeover promotion.
  - **Subsequent Owner turn & thread reuse (Scenario B)**: After a non-owner turn ends (whether denied, skipped, or completed), any direct or queued (`event_for_queue_item`) Owner message executes as `CallerRole::Owner` with zero residual `OWNER_APPROVAL_*` env vars, hook settings, or `approval_handler`; if a resumed Codex/TraeX app-server thread still emits a residual `requestApproval` frame on a full-access Owner turn, `app_server.rs` auto-accepts it immediately.

---

## 6. SQLite WAL Storage, Admin API, CLI & WebUI

### 6.1 SQLite WAL Store (`<data_dir>/admin/im_owner_auth.db`)

- Uses `rusqlite` in `WAL` mode (`synchronous = NORMAL`, `busy_timeout = 5000ms`), safe for concurrent access between the main Bifrost daemon and the isolated `im_gateway` auxiliary worker.
- On startup, idempotently migrates legacy `<data_dir>/admin/im_gateway_owner_grants.json` into SQLite and archives the JSON file as `im_gateway_owner_grants.json.migrated.<ts>`.
- Every grant is isolated by `chat_id` so approvals granted in group A can never be reused in group B.

### 6.2 Admin API Endpoints

| Method & Path | Description |
| --- | --- |
| `GET /_bifrost/api/im-gateway/providers/{id}/owner-grants` | List active grants for a provider. Backward-compatible response with incremental fields: `chat_id`, `session_key`, `max_uses`, `use_count`. |
| `DELETE /_bifrost/api/im-gateway/providers/{id}/owner-grants/{grant_id}` | Immediately revoke a single grant. |
| `DELETE /_bifrost/api/im-gateway/providers/{id}/owner-grants` | Clear all grants for a provider. |
| `POST /_bifrost/api/im-gateway/internal/owner-approval/check` | Authenticated internal approval check endpoint (`Authorization: Bearer <turn_token>`), returning `allowed`, `skipped`, `stopTurn`, `decision`, `riskTier`, `actionPattern`, `reason`. |

### 6.3 CLI & WebUI

- `bifrost im owner-grants list|revoke|clear --provider <ID> [--json]` displays `GRANT_ID`, `CHAT_ID`, `REQUESTER`, `SCOPE` (including `multi_use(used/max)`), `RISK`, `PATTERN`.
- WebUI `OwnerGrantsSection` displays Chat ID, Requester, Scope badge (`Multi-use (used/max)` / `This Session` / legacy scopes), Risk Tier, Action Pattern, Created timestamp, Revoke, and Clear All.
