> [中文](../docs/agent-manager.md) | **English**

# IM Agent Manager Guide

Bifrost IM Gateway defaults to **Agent Manager mode**: each IM provider (such as Feishu or Weixin) runs with its own isolated manager workspace and context. Your locally installed External Runner (Codex, Traex, Claude Code, etc.) acts as the conversational **Manager**—handling quick answers, planning, and parallel coordination—while dispatching long-running coding, investigation, testing, and multi-repo tasks to asynchronous background **Workers**.

Each provider can independently toggle between `manager` (default) and `direct` (single-session passthrough).

---

## Key Capabilities

| Capability | Description |
| --- | --- |
| **Per-Provider Mode Switch** | Toggle `manager` (default) or `direct` independently per provider via CLI, WebUI, or in-chat `/mode` |
| **Isolated Manager Workspaces** | Each provider initializes `<data_dir>/agent-manager/<provider_id>/` with isolated `AGENTS.md`, `MEMORY.md`, `USER.md`, `tasks/`, and `worktrees/` |
| **Async Background Workers & Feishu Cards** | Spawn non-blocking workers via `bifrost agent spawn`; workers render adaptive-width Feishu Card 2.0 progress cards with collapsible thinking panels and live tool timelines |
| **Card-Thread Priority Worker Context** | Replying or starting a thread under a Worker's Feishu progress card automatically injects `[Priority Worker Context]` so the Manager routes your instructions to that Worker first |
| **Worker → Manager Callbacks** | When a Worker completes, fails, stops, or enters `needs_input`, debounced callbacks wake the Manager to summarize and report back to the originating chat |
| **Git Worktree Isolation** | Use `--worktree [--branch <name>]` to isolate parallel coding tasks and `--cleanup-worktree` on archive to remove managed worktrees safely |
| **Interactive Choice Cards** | Workers can ask structured questions via Feishu Choice Cards; clicking an option routes `/manager_choice` back to resume that Worker |
| **Local CLI Session Adoption** | Discover existing local `codex`, `traex`, or `claude-code` CLI sessions and adopt them into managed tasks |
| **Cross-Device Dispatch** | List sanitized paired `bifrost remote` devices and dispatch workers onto remote machines over existing E2E-encrypted Remote Invoke grants |
| **Isolated Concurrency Pools** | Interactive Manager/Direct turns and background `mgr-worker:*` workers use separate semaphores (default 16 worker slots) so parallel workers never starve interactive chat |

---

## Quick Start

### 1. Create or Configure a Provider in Manager Mode

Newly created providers **default to `manager` mode**:

```bash
# Interactive Feishu setup (defaults to manager mode)
bifrost im provider add feishu-main --type feishu --runner traex

# Customize workspace, concurrency, and worker progress cards
bifrost im provider update feishu-main \
  --mode manager \
  --manager-workspace /path/to/my-manager-workspace \
  --manager-max-concurrency 8 \
  --show-worker-progress-card true

# Switch a provider back to single-session direct mode if desired
bifrost im provider update feishu-main --mode direct
```

You can also toggle modes per provider in WebUI **Settings → IM Gateway** and monitor workspaces, workers, logs, local CLI sessions, and paired devices in the **AI → Agent Manager** console.

Inside any IM chat:

- `/mode` — Show the current provider mode and isolated workspace path
- `/mode manager` — Switch to Agent Manager mode
- `/mode direct` — Switch to Direct mode

---

## Feishu & IM Interaction Behavior

- **Manager replies use native Feishu `post` rich-text bubbles**: Manager responses render as native Feishu `post` (`tag: "md"`) bubbles with adaptive width and rich Markdown (bold, inline code, lists, links). For multi-topic or multi-step bursts, the Manager can send multiple concise updates via `--post` without creating heavy interactive cards or `(edited)` badges.
- **Thinking indicator**: While processing a Manager turn on Feishu, Bifrost adds a native `Typing` emoji reaction on the triggering message and deletes it as soon as the reply is delivered.
- **Quiet busy handling**: In Manager mode, consecutive messages sent while the Manager is busy are steered or queued silently without noisy robotic `"queued / forwarded to runner"` system replies.
- **Workers render rich progress cards**: Background Workers use adaptive-width (`width_mode: "default"`) Feishu Card 2.0 progress cards. Thinking blocks use `collapsible_panel` (`header.width: "auto_when_fold"`), staying expanded while actively thinking and auto-collapsing once output starts or the task finishes.
- **Explicit on-demand file & media delivery**: Bifrost does **not** scan reply text for file paths to auto-upload or auto-send files. Agents and users explicitly invoke `bifrost im send` whenever delivering files, images, videos, rich `post` bubbles, or cards:

```bash
# Send a native Feishu post Markdown bubble
bifrost im send feishu-main --chat-id oc_xxx --post "**Update**: `cargo test` passed"

# Explicitly deliver files, images, or interactive cards
bifrost im send feishu-main --chat-id oc_xxx --file ./report.pdf --image ./chart.png
bifrost im send feishu-main --chat-id oc_xxx --markdown "**Structured card update**"
```

---

## `bifrost agent` Control Plane Commands

Available both inside Manager turns (which automatically receive the running daemon binary path, `BIFROST_DATA_DIR`, and port) and from your terminal:

```bash
# Spawn a local background worker (supports --cwd, --runner, --model, and --effort across Codex, Claude Code, and Traex)
bifrost agent spawn "Investigate login retry timeout and add unit tests" \
  --name "fix-login-timeout" \
  --provider feishu-main \
  --cwd /path/to/repo \
  --runner codex \
  --model gpt-5.4 \
  --effort high \
  --json

# Run in an isolated Git worktree
bifrost agent spawn "Refactor traffic filter pipeline" \
  --name "refactor-filter" \
  --provider feishu-main \
  --cwd /path/to/repo \
  --worktree --branch feat/filter-refactor \
  --json

# Dispatch to a paired remote Bifrost device
bifrost agent devices --json
bifrost agent spawn "Inspect remote build logs and summarize root cause" \
  --name "remote-build-audit" \
  --provider feishu-main \
  --device sg-server \
  --cwd /srv/app \
  --json

# List, inspect, and tail workers
bifrost agent list --provider feishu-main --json                           # Compact view by default
bifrost agent list --provider feishu-main --status active --status-only --json
bifrost agent list --provider feishu-main --runner codex --search feat --limit 10 --offset 0 --json
bifrost agent list --provider feishu-main --full --json                    # Explicit full view with prompt/summary
bifrost agent status <task_id> --json
bifrost agent logs <task_id> --json
# Read one turn using worker and resultId from a Codex Manager callback
bifrost agent result <worker> --run <resultId>

# Steer (default when running), queue follow-ups (--mode queue), stop, retry, archive, delete, or wait
bifrost agent guide "Preserve existing HTTP signatures" --task <task_id> --json
bifrost agent send <task_id> "Focus on regression tests first" --json                  # default: live Steer when running
bifrost agent send <task_id> "Run unit tests after this turn" --mode queue --json      # enqueue for automatic next turn
bifrost agent stop <task_id>
bifrost agent retry <task_id> [--prompt "Continue from failure"]
bifrost agent archive <task_id> --cleanup-worktree
bifrost agent archive --all-finished --provider feishu-main
bifrost agent delete <task_id> [--force] [--cleanup-worktree]
bifrost agent wait <task_id> --timeout-secs 300

# Discover and adopt existing local CLI sessions
bifrost agent sessions --json
bifrost agent adopt <session_id> --adapter codex --provider feishu-main --json
```

For completed or failed Worker turns, the Codex app-server Manager receives a `preview` of up to 600 Unicode characters. When `truncated` is `true` and more detail is needed, use `worker` and `resultId` from the callback to read the whole turn. Add `--offset 600 --limit 2000 --json` to continue after the preview. Use `nextOffset` for the next page until it is `null`. The command requires `--run` and never falls back to another turn. Archiving keeps results. Deleting the task removes them. Owner authorization treats this command as a sensitive read.

---

## Feishu Cloud Doc & Base (Bitable) Comment `@Bot` Integration

Bifrost supports receiving `@bot` comment mentions inside Feishu Docs (`docx`/`doc`), Sheets, Slides, and Base (`bitable`), maintaining a dedicated session per comment thread and posting replies directly back into that comment thread:

1. **Automatic subscription**: On Feishu WebSocket connect, Bifrost automatically calls `POST /open-apis/drive/v1/user/subscription` with `{"event_type": "drive.notice.comment_add_v1"}` as the bot identity.
2. **Feishu Developer Console setup**: Enable the `drive.notice.comment_add_v1` event (long-connection mode), grant `docs:document.comment:read` and `docs:document.comment:write_only` (or `docs:document.comment:create`), publish an app version, and add the bot as a collaborator/app on the target document or Base.
3. **Thread-aware in-place reply**: Bifrost fetches the highlighted `quote` and full comment reply history, guards against bot self-loops, follows up on subsequent replies in threads where the bot was mentioned, and posts directly to the comment thread (automatically falling back to creating a whole-doc comment on error `1069302`).

---

## Configuration & Environment Variables

| Setting / Env Var | Default | Description |
| --- | --- | --- |
| `agent_config.mode` | `manager` | Per-provider mode: `manager` or `direct` |
| `agent_config.manager_workspace` | `<data_dir>/agent-manager/<provider_id>` | Custom isolated workspace absolute path |
| `agent_config.manager_max_concurrency` | `8` | Max active (`queued + running`) workers per provider |
| `agent_config.manager_show_worker_progress_card` | `true` | Render Feishu progress cards for background workers |
| `BIFROST_EXTERNAL_CLI_MAX_CONCURRENCY` | `4` | Interactive Manager/Direct External CLI semaphore slots (max 16) |
| `BIFROST_EXTERNAL_CLI_WORKER_MAX_CONCURRENCY` | `16` | Dedicated background `mgr-worker:*` worker semaphore slots (max 32) |
| `BIFROST_EXTERNAL_CLI_QUEUE_TIMEOUT_SECS` | `30` | External CLI semaphore wait timeout in seconds (max 600) |

---

## Security & Isolation Boundaries

1. **No recursive spawning**: Worker depth is capped at `depth = 1`; background workers attempting to spawn nested workers are rejected with HTTP 400.
2. **Per-provider concurrency limit**: Exceeding `manager_max_concurrency` returns HTTP 429 instead of spawning unbounded subprocesses.
3. **Path & worktree confinement**: `provider_id`, `task_id`, `manager_workspace`, and `--cwd` are validated against traversal; `--cleanup-worktree` only removes directories inside the managed `worktrees/` root.
4. **Startup reconciliation**: On daemon restart, leftover `queued`/`running` worker records are reconciled into an interrupted terminal state instead of remaining stuck as ghost tasks.
5. **Sanitized cross-device inventory**: `/api/im-gateway/manager/devices` exposes only non-sensitive metadata (device ID, name, platform, relay, expiry) and reuses existing E2E-encrypted `bifrost remote` grants for execution.
