# Feishu Provider Owner Authorization & Tiered Sensitive-Read/Write Approval

## 1. Background & Threat Model

When a Feishu bot connected to Bifrost IM Gateway is added to group chats, topic threads, or document comment threads, any member of that chat can `@Bot` and send arbitrary prompts to the local Agent Runner (`Codex`, `TraeX`, `Claude Code`, etc.) running on the Owner's workstation.

Without hard runtime authorization, a non-owner participant (or an attacker via indirect prompt injection embedded in group messages, quoted messages, or documents) can coerce the Agent into:

- Modifying or deleting files on the Owner's machine, executing arbitrary shell commands, or spawning background workers (`Write` / host mutation).
- Reading local user secrets, shell profiles, browser cookies/storage, desktop screenshots/clipboard, private memory files, or other private chat logs (`SensitiveRead` / `CriticalSensitive`).
- Exfiltrating private data back into the shared group chat or external endpoints.

Prompt-only guardrails are insufficient because LLMs are vulnerable to prompt injection. Therefore, Bifrost enforces **hard runtime authorization outside the LLM**, directly inside the Rust IM Gateway, App-Server JSON-RPC approval bridge, `PreToolUse` hook endpoint, and sandbox fallback layer.

---

## 2. Identity Model & `owner_auth_enabled` Toggle

### 2.1 Provider Configuration

`ImProviderConfig` adds:

```rust
#[serde(default = "default_owner_auth_enabled")]
pub owner_auth_enabled: bool, // defaults to true
```

- **Default (`true`)**: Applies automatically to both newly created providers and existing configs deserialized from disk without the field (100% backward compatible).
- **Disabled (`false`)**: Explicitly turns off Owner authorization gating for that provider. Any user in P2P, group, or thread chats can interact with the Agent directly without owner approval cards or P2P non-owner rejection.
- **Enabled (`true`)**:
  - **P2P boundary**: Preserves strict P2P non-owner rejection when `owner_open_id` is configured.
  - **Group / Thread / Doc Comment boundary**: Authoritatively computes `CallerRole` in Rust on every inbound turn by comparing `event.source.user_id` against `provider.owner_open_id` (under the same Feishu `app_id`, a user's `open_id` is 1:1 identical across P2P, groups, threads, and card callbacks):
    - `CallerRole::Owner` when `sender_open_id == owner_open_id`.
    - `CallerRole::NonOwner` otherwise.
  - **Missing `owner_open_id` fail-closed**: If `owner_auth_enabled == true` and `owner_open_id` is unset/empty on a non-owner action requiring approval, the coordinator **fails closed** (denies the action) with clear guidance to configure `owner_open_id`.

### 2.2 Trusted Caller Context Injection

Every IM turn injects an authoritative `[Bifrost IM Trusted Caller Context]` block inside the runtime outbound context:

```text
[Bifrost IM Trusted Caller Context]
Owner Auth Mode: enabled|disabled
Provider Owner OpenID: ou_... | unset
Current Sender OpenID: ou_... | unknown
Caller Role: owner|non_owner
[End Bifrost IM Trusted Caller Context]
```

This informs the Agent of the authenticated caller identity while hard enforcement guarantees safety even if the LLM ignores the prompt.

---

## 3. Automatic 4-Tier Sensitivity & Write Classifier

All tool invocations, shell commands, and file change requests from non-owner turns are classified deterministically in `im_gateway::owner_auth::classifier`:

| Tier | Policy | Allowed Grant Scopes | Examples |
| --- | --- | --- | --- |
| **`PublicRead`** | Auto-allow (no Owner interruption) | N/A | Non-sensitive workspace reads (`Read`/`Grep`/`Glob`) and read-only whitelisted commands (`git status`, `git log`, `git diff`, `ls`, `pwd`, `rg`, `wc`, `head`/`tail`/`cat` on non-sensitive workspace paths) without shell redirection or command chaining to mutating/sensitive operations. |
| **`Write`** | Requires Owner approval | `Once`, `ThreadSession`, `Always` | Any file edit/write/patch (`fileChange`, `Write`, `Edit`, `MultiEdit`, `NotebookEdit`), non-readonly shell commands, redirection (`>`, `>>`), mutating `bifrost` CLI actions (`agent spawn`, `im send`, `im schedule add/delete/pause/resume/run`, `computer`, `browser`, `remote`), MCP mutating tools. |
| **`SensitiveRead`** | Requires Owner approval | `Once`, `ThreadSession`, `Always` | Reading user config/shell profiles (`~/.zshrc`, `~/.bashrc`, `~/.bash_profile`, `~/.profile`, `~/.config/...`), personal `MEMORY.md`, other private chat logs / IM history stores, browser cookies/storage, desktop screenshots/clipboard (`pbpaste`, `screencapture`), environment dumps (`env`, `printenv`, `export`, `set`), reading files outside the allowed workspace. |
| **`CriticalSensitive`** | Requires Owner approval (**no `Always` grant**) | `Once` only (`Deny`, `DenyAndStop`) | Secrets & credentials (`~/.ssh`, `~/.bifrost`, `~/.aws`, `~/.kube`, `~/.gnupg`, `~/.netrc`, `*.pem`, `*.key`, `*.p12`, `*.pfx`, `.env`, `.env.*`, paths matching `secret|token|cookie|credential|password|keychain`), destructive operations (`rm -rf`, `mkfs`, `dd if=`, `git reset --hard`, `git push --force`), data exfiltration commands (`curl`/`wget`/`nc`/`scp`/`rsync` uploading or posting local data). |

### 3.1 Secret & Token Redaction

Before rendering any command, path, or tool preview onto a Feishu approval card, `redact_sensitive_preview(...)` redacts:

- `Authorization: Bearer ...` / `Basic ...` headers
- Common API/secret token prefixes (`sk-`, `ghp_`, `gho_`, `github_pat_`, `xoxb-`, `xoxp-`, `cli_`, `t-`, `u-`)
- Inline key-value assignments matching `token|secret|password|passwd|api_key|apikey|cookie|authorization|credential`
- URL userinfo credentials (`https://user:pass@host`)
- PEM private key markers

---

## 4. Hard Runner Enforcement

### 4.1 Owner Turns & Disabled Mode

When `owner_auth_enabled == false` OR `CallerRole::Owner`, Bifrost preserves existing full-access runner settings unchanged (`dangerFullAccess`, `approvalPolicy: "never"`, etc.).

### 4.2 Non-Owner Turns (`owner_auth_enabled == true` && `CallerRole::NonOwner`)

1. **App-Server (`Codex` / `TraeX`)**:
   - Forces `danger_full_access = Some(false)` and `approval_policy = Some("untrusted")` (and `permission_mode = Some("default")` for TraeX), preventing auto-approval.
   - `app_server.rs` intercepts JSON-RPC approval server requests (`item/commandExecution/requestApproval`, `item/fileChange/requestApproval`, plus legacy `execCommandApproval` / `applyPatchApproval`) and delegates to an async `AppServerApprovalHandler`.
   - In-process runs invoke `OwnerApprovalCoordinator` directly; isolated `bifrost-runner` worker processes automatically invoke the local authenticated HTTP endpoint (`/_bifrost/api/im-gateway/internal/owner-approval/check`) using the per-turn ephemeral bearer token.
   - `PublicRead` or matching active `ThreadSession` / `Always` grant immediately responds `{"decision": "accept"}` without sending a card.
   - Otherwise, the runner suspends awaiting Owner decision (while remaining responsive to `/stop` markers and turn timeouts).
   - `DenyAndStop` responds `{"decision": "decline"}` **and** immediately aborts the turn/session (`turn/interrupt` + `request_agent_stop`).

2. **`PreToolUse` Hook Endpoint & CLI Bridge (`Claude Code` / `TraeX` / built-in `Read`/`Grep` gap closure)**:
   - Exposes `POST /_bifrost/api/im-gateway/internal/owner-approval/check`, strictly authenticated by a per-turn 256-bit random bearer token (`Authorization: Bearer <token>`), passed ONLY via environment variables (`BIFROST_OWNER_APPROVAL_URL`, `BIFROST_OWNER_APPROVAL_TOKEN`, `BIFROST_OWNER_APPROVAL_TURN_ID`) to non-owner runner child processes. The token is never persisted to `command_snapshot.json` or logs and is invalidated immediately when the turn finishes.
   - Hidden CLI subcommand `bifrost im owner-approval-hook` reads the runner's `PreToolUse` JSON payload from stdin, calls the internal approval endpoint, and exits `0` on allow or emits a structured deny JSON + exits `2` on deny/timeout/transport error (**fail-closed**).
   - For Claude Code (`stream_json`), Bifrost automatically injects `--settings` pointing `hooks.PreToolUse` to `<bifrost> im owner-approval-hook` and disables `--dangerously-skip-permissions`.

3. **Unsupported / Legacy Exec Runner Fallback**:
   - When a runner runs via non-interactive `exec` or an unsupported adapter without interactive approval callbacks/hooks, Bifrost automatically downgrades `danger_full_access = Some(false)` and `sandbox = Some("read-only")` so non-owner turns cannot silently mutate host state.

---

## 5. Owner-Only Feishu Approval Card & Smart Delivery Routing

### 5.1 Approval Card Content

Card JSON 2.0 interactive card containing:

- **Requester**: Feishu native `<at id="ou_..."></at>` + `(\`ou_...\`)` (renders colleague display name natively without extra contact scopes).
- **Source**: Group name / `chat_id` + thread/message summary.
- **Risk Tier**: `写操作` (`Write`) / `敏感数据读` (`SensitiveRead`) / `高危敏感操作` (`CriticalSensitive`).
- **Action Details**: Redacted tool name, command, and target paths.
- **Signed Callback Buttons** (HMAC-SHA256 signed with provider secret, bound to `owner_open_id`):
  - For `Write` & `SensitiveRead`:
    - `[允许本次]` (`/owner_approve <approval_id> once`)
    - `[本话题始终允许]` (`/owner_approve <approval_id> thread`)
    - `[始终允许]` (`/owner_approve <approval_id> always`)
    - `[拒绝]` (`/owner_approve <approval_id> deny`)
    - `[拒绝并停止]` (`/owner_approve <approval_id> deny_stop`)
  - For `CriticalSensitive`:
    - `[允许本次]` (`/owner_approve <approval_id> once`)
    - `[拒绝]` (`/owner_approve <approval_id> deny`)
    - `[拒绝并停止]` (`/owner_approve <approval_id> deny_stop`)
    - Never exposes `Always` or `ThreadSession` persistent grants.

### 5.2 Smart Routing (Ephemeral First -> Owner DM Fallback)

1. **In-place Owner-Only Ephemeral Card**: When the source is a standard Feishu group (`chat_type == "group"`), **not** inside a thread (`thread_id == None`), `feishu_group_allows_ephemeral == true` (`chat_mode != "topic"`), and Owner membership check does not report Owner absent, Bifrost calls `send_ephemeral_card(provider, chat_id, owner_open_id, card)` — visible **only** to Owner.
2. **Automatic Owner Private DM Fallback**: Whenever Owner is not in the group, chat is a `topic` group or inside a thread, source is a doc comment, or `send_ephemeral_card` returns an error:
   - Sends the approval card directly to Owner's private DM (`receive_id_type = "open_id"`, `receive_id = owner_open_id`).
   - Posts **one** lightweight non-sensitive notice in the source group/thread:
     > 🔒 该操作涉及敏感数据读/写，已私聊发送授权卡片给设备 Owner 确认，请稍候。
   - **Never leaks host file paths, commands, or secrets into the group.**

### 5.3 Strict Callback Verification & Card Updates

- Every `/owner_approve`, `/owner_grant_revoke`, and `/owner_session_stop` callback is verified in Rust against the live `provider.owner_open_id` (`operator_open_id == owner_open_id`) in addition to HMAC card signature verification. Clicks from any non-owner (including the initiating requester) are rejected immediately.
- Once resolved (or timed out), the approval card is updated (patched in place for DM cards, or settled via ephemeral feedback card after deleting the clicked ephemeral prompt) with the final decision + timestamp.
- When `ThreadSession` or `Always` is granted, the settled card includes **`[撤销该授权]`** (`/owner_grant_revoke <grant_id>`) and **`[立即停止任务]`** (`/owner_session_stop <approval_id>`) buttons so Owner can revoke or halt at any moment.

### 5.4 Timeout & Fail-Closed Semantics

- Default approval wait timeout: **300 seconds** (configurable via `BIFROST_OWNER_APPROVAL_TIMEOUT_SECS`).
- On timeout, turn cancellation, missing `owner_open_id`, card delivery failure, or internal hook transport error: **fail closed** (deny action) and clean up pending approval state.

---

## 6. Persistent Grants Store, Admin API, CLI & WebUI

### 6.1 Grant Storage (`ImOwnerGrantStore`)

- `Always` grants are persisted atomically (temp file + rename + `fs2` lock, `schema_version = 1`) at `<data_dir>/admin/im_gateway_owner_grants.json`.
- `ThreadSession` grants are tracked in memory keyed by `(provider_id, requester_open_id, thread_scope_key)` and support immediate revocation.
- `CriticalSensitive` actions can **never** be persisted as `Always` (enforced in both coordinator and store) and never match `Always` grants.

### 6.2 Admin API Endpoints

| Method & Path | Description |
| --- | --- |
| `GET /_bifrost/api/im-gateway/providers/{id}/owner-grants` | List all active (`thread_session` + persistent `always`) Owner grants for a provider. |
| `DELETE /_bifrost/api/im-gateway/providers/{id}/owner-grants/{grant_id}` | Immediately revoke a single grant by `grant_id`. |
| `DELETE /_bifrost/api/im-gateway/providers/{id}/owner-grants` | Clear all grants for a provider. |
| `POST /_bifrost/api/im-gateway/internal/owner-approval/check` | Authenticated internal approval check endpoint (`Authorization: Bearer <turn_token>`). |

`ImProviderConfig` CRUD (`GET/POST /providers`, `GET/PATCH /providers/{id}`) exposes and updates `owner_auth_enabled` (default `true`).

### 6.3 CLI Commands

```bash
bifrost im owner-grants list --provider <ID> [--json]
bifrost im owner-grants revoke <GRANT_ID> --provider <ID> [--json]
bifrost im owner-grants clear --provider <ID> [--json]
bifrost im provider add <ID> --type feishu ... --owner-auth-enabled <true|false>
bifrost im provider update <ID> --owner-auth-enabled <true|false>
bifrost im owner-approval-hook   # hidden PreToolUse hook bridge
```

### 6.4 WebUI

- **Feishu Provider Config**: Adds **"启用 Owner 授权模式" / "Enable Owner Authorization"** (`owner_auth_enabled`) switch (default ON) with concise helper text explaining group/thread protection and owner-only approval cards.
- **Owner Grants Management Panel (`OwnerGrantsSection`)**: Displays active grants for each Feishu provider with requester, scope (`thread_session` / `always`), risk tier, pattern, created timestamp, per-row **Revoke** button, and **Clear All** button.
