> **中文** | [English](../docs-en/agent-manager.md)

# IM Agent Manager 使用手册

Bifrost IM Gateway 默认启用 **Agent Manager（管家模式）**：每个 IM Provider（如飞书、微信）拥有独立隔离的管家工作区与上下文，主对话由你本机已安装的 External Runner（Codex、Traex、Claude Code 等）担任 **Manager**，负责轻量直答、任务拆解与并行调度，将耗时的代码修改、排查、测试与多仓库任务异步派发给后台 **Worker** 执行。

每个 Provider 都可以独立在 `manager`（默认）和 `direct`（直连单会话）之间切换。

---

## 核心能力一览

| 能力 | 说明 |
| --- | --- |
| **Provider 级模式开关** | 每个 Provider 独立选择 `manager`（默认）或 `direct`，可通过 CLI、WebUI 或聊天内 `/mode` 随时切换 |
| **独立隔离工作区** | 每个 Provider 自动初始化隔离目录 `<data_dir>/agent-manager/<provider_id>/`，内含独立的 `AGENTS.md`、`MEMORY.md`、`USER.md`、`tasks/` 与 `worktrees/` |
| **异步后台 Worker + 飞书进度卡** | Manager 通过 `bifrost agent spawn` 派发后台 Worker，不阻塞主对话；Worker 在飞书内渲染 Card 2.0 进度卡（自适应宽度、可折叠思考面板、实时摘要与工具时间线） |
| **卡片话题优先上下文** | 在某张 Worker 进度卡下直接回复或开话题聊天，Bifrost 自动识别该 Worker 并在上下文中注入 `[Priority Worker Context]`，管家优先把你的指令路由给该 Worker |
| **Worker 终态自动回流** | Worker 完成、失败、停止或进入等待确认状态时，防抖合并后自动唤醒 Manager 汇总并回复到原会话 |
| **Git Worktree 隔离** | 支持 `--worktree [--branch <name>]` 在隔离 worktree 中并行开发，归档时支持 `--cleanup-worktree` 安全清理 |
| **交互式决策卡（Choice Card）** | Worker 可发起结构化问题卡，用户在飞书点击选项即可通过 `/manager_choice` 恢复对应 Worker |
| **本地 CLI 会话接管** | 支持发现并接管本机已有的 `codex` / `traex` / `claude-code` 会话，纳入统一任务列表管理 |
| **跨设备派发** | 通过已配对的 `bifrost remote` 设备列表（脱敏）直接把 Worker 派发到远端机器执行 |
| **独立并发池** | Manager/交互主会话与后台 `mgr-worker:*` Worker 使用相互隔离的信号量池（Worker 默认并发上限 16），后台多任务不会堵死主对话 |

---

## 快速开始

### 1. 创建或切换 Provider 为 Manager 模式

新创建的 Provider **默认即为 `manager` 模式**：

```bash
# 交互式创建飞书 Provider（默认 manager 模式）
bifrost im provider add feishu-main --type feishu --runner traex

# 自定义工作区、并发数与进度卡开关
bifrost im provider update feishu-main \
  --mode manager \
  --manager-workspace /path/to/my-manager-workspace \
  --manager-max-concurrency 8 \
  --show-worker-progress-card true

# 如需切回单会话直连模式
bifrost im provider update feishu-main --mode direct
```

也可以在 WebUI **Settings → IM Gateway** 中针对每个 Provider 切换模式，并在 **AI** 页面的 **Agent Manager** 总控台查看隔离工作区、实时 Worker 列表、日志、本地会话与已配对设备。

在 IM 聊天窗口中也可直接发送：

- `/mode` — 查看当前 Provider 模式与隔离工作区路径
- `/mode manager` — 切换为管家模式
- `/mode direct` — 切换为直连模式

---

## 飞书交互体验约定

- **管家回复采用原生富文本气泡（`post`）**：飞书管家自身的消息使用飞书原生 `post`（`tag: "md"`），具备自适应气泡宽度与完整 Markdown 渲染（加粗、行内代码、列表、链接），并支持在多话题、多步骤任务中拆分发送多条简洁更新；不创建重型进度卡，也不产生 `(已编辑)` 标记。
- **思考状态提示**：管家处理期间自动给触发消息添加飞书原生 `Typing` 表情回应，回复送达后自动撤回该回应。
- **静默并发引导与排队**：Manager 模式下用户连续发送多条消息时，系统不再弹出“已发送到当前 Runner session / 消息已排队”等机械回执，而是静默引导或排队，由管家按话题逐条自然回复。
- **仅后台 Worker 渲染进度卡**：Worker 承载执行计划、工具调用与日志细节，默认使用自适应宽度（`width_mode: "default"`）的飞书 Card 2.0 进度卡；思考过程使用 `collapsible_panel`（`header.width: "auto_when_fold"`），思考阶段自动展开，进入正文输出或终态后自动折叠。
- **文件与图片按需显式发送**：Bifrost **不再**根据回复文本中的路径字符串自动扫描并向群里上传发送文件；需要发送文件、图片、视频、富文本气泡或卡片时，由 Agent 或用户显式调用 `bifrost im send`：

```bash
# 发送飞书原生 post 富文本 Markdown 气泡
bifrost im send feishu-main --chat-id oc_xxx --post "**阶段更新**：已完成 `cargo test`"

# 按需显式发送文件、图片或卡片
bifrost im send feishu-main --chat-id oc_xxx --file ./report.pdf --image ./chart.png
bifrost im send feishu-main --chat-id oc_xxx --markdown "**结构化卡片内容**"
```

---

## 常用 `bifrost agent` 控制面命令

在管家会话内（会自动注入当前 daemon 绝对路径、`BIFROST_DATA_DIR` 与端口）或本机终端均可使用：

```bash
# 派发本地后台 Worker（支持指定目录、Runner、模型与思考强度；Codex / Claude Code / Traex 全兼容）
bifrost agent spawn "排查并修复登录重试超时问题，补齐单测" \
  --name "fix-login-timeout" \
  --provider feishu-main \
  --cwd /path/to/repo \
  --runner codex \
  --model gpt-5.4 \
  --effort high \
  --json

# 使用独立 Git Worktree 并行开发
bifrost agent spawn "重构流量过滤模块" \
  --name "refactor-filter" \
  --provider feishu-main \
  --cwd /path/to/repo \
  --worktree --branch feat/filter-refactor \
  --json

# 派发到已配对的远端 Bifrost 设备
bifrost agent devices --json
bifrost agent spawn "拉取远端构建日志并分析失败原因" \
  --name "remote-build-audit" \
  --provider feishu-main \
  --device sg-server \
  --cwd /srv/app \
  --json

# 查看任务列表、状态与执行日志
bifrost agent list --provider feishu-main --json                           # 默认 compact 精简视图
bifrost agent list --provider feishu-main --status active --status-only --json
bifrost agent list --provider feishu-main --runner codex --search feat --limit 10 --offset 0 --json
bifrost agent list --provider feishu-main --full --json                    # 显式查看完整 prompt/summary
bifrost agent status <task_id> --json
bifrost agent logs <task_id> --json
# 按 Codex 管家回调中的 worker 和 resultId 读取该轮原文
bifrost agent result <worker> --run <resultId>

# 运行中引导（默认 steer）/ 排队续跑（--mode queue）/ 停止 / 重试 / 归档 / 删除 / 等待
bifrost agent guide "优先保留现有 HTTP 接口签名" --task <task_id> --json
bifrost agent send <task_id> "优先聚焦回归测试" --json                      # 运行中默认 Steer 引导
bifrost agent send <task_id> "当前轮结束后再补单测" --mode queue --json    # 运行中排队，结束后自动续跑
bifrost agent stop <task_id>
bifrost agent retry <task_id> [--prompt "从失败处继续"]
bifrost agent archive <task_id> --cleanup-worktree
bifrost agent archive --all-finished --provider feishu-main
bifrost agent delete <task_id> [--force] [--cleanup-worktree]
bifrost agent wait <task_id> --timeout-secs 300

# 发现并接管本机已有 CLI 会话
bifrost agent sessions --json
bifrost agent adopt <session_id> --adapter codex --provider feishu-main --json
```

Codex app-server 管家收到 Worker 完成或失败回调时，先看 `preview`（最多 600 个 Unicode 字符）。如果 `truncated` 为 `true` 且需要更多细节，可用回调中的 `worker` 和 `resultId` 读取该轮全文，或加 `--offset 600 --limit 2000 --json` 从预览后继续读取。`nextOffset` 为下一段起点，`null` 表示读完。`--run` 必填，查不到时不会返回其他轮次。归档保留结果，删除任务时一并清理。启用 Owner 授权时，读取结果属于敏感操作。

---

## 飞书云文档与多维表格（Base）评论 `@机器人管家`

Bifrost 支持直接接收飞书云文档（Docx/Doc/Sheet/Slides）与多维表格（Base/Bitable）评论中的 `@机器人` 通知，并按评论线程维护独立上下文，完成后自动原位回复到该评论下：

1. **自动订阅**：飞书 WebSocket 长连接建立时，Bifrost 会自动以机器人身份调用 `POST /open-apis/drive/v1/user/subscription` 订阅 `drive.notice.comment_add_v1`。
2. **飞书开放平台配置**：在应用后台开启长连接事件 `drive.notice.comment_add_v1`，开通权限 `docs:document.comment:read` 与 `docs:document.comment:write_only`（或 `docs:document.comment:create`），发布应用版本，并将机器人添加为目标文档/多维表格的协作者或云文档应用。
3. **线程感知与原位回复**：自动拉取划词引用（`quote`）与评论线程历史，支持同线程后续追问且内置防机器人自循环保护；回复直接写回对应评论（遇到全文评论 `1069302` 时自动降级为新增全文评论）。

---

## 配置项与环境变量

| 配置 / 环境变量 | 默认值 | 说明 |
| --- | --- | --- |
| `agent_config.mode` | `manager` | Provider 级运行模式：`manager` 或 `direct` |
| `agent_config.manager_workspace` | `<data_dir>/agent-manager/<provider_id>` | 自定义隔离工作区绝对路径 |
| `agent_config.manager_max_concurrency` | `8` | 单个 Provider 允许的并行 Worker 上限（排队 + 运行中） |
| `agent_config.manager_show_worker_progress_card` | `true` | 是否为后台 Worker 自动发送飞书进度卡 |
| `BIFROST_EXTERNAL_CLI_MAX_CONCURRENCY` | `4` | 交互主会话（Manager / Direct）的 External CLI 并发上限（最大 16） |
| `BIFROST_EXTERNAL_CLI_WORKER_MAX_CONCURRENCY` | `16` | 后台 `mgr-worker:*` Worker 独立并发池上限（最大 32） |
| `BIFROST_EXTERNAL_CLI_QUEUE_TIMEOUT_SECS` | `30` | External CLI 信号量排队等待超时秒数（最大 600） |

---

## 安全与隔离边界

1. **禁止递归派发**：Worker 深度限制为 `depth = 1`，后台 Worker 自身尝试再次调用 `bifrost agent spawn` 会被控制面拒绝（HTTP 400）。
2. **并发上限保护**：单个 Provider 活跃 Worker 超过 `manager_max_concurrency` 时返回 HTTP 429，不无限膨胀子进程。
3. **路径与 Worktree 边界**：`provider_id`、`task_id`、`manager_workspace` 与 `--cwd` 均校验边界；`--cleanup-worktree` 仅允许删除受管 `worktrees/` 根目录内的目录。
4. **重启对账**：服务重启时自动将残留 `queued` / `running` 状态的 Worker 标记为中断终态，避免“假运行”僵尸任务。
5. **跨设备最小暴露**：`/api/im-gateway/manager/devices` 仅返回脱敏设备信息，不暴露加密密钥、Token 或私钥；远端执行完全复用 `bifrost remote` 既有授权与端到端加密通道。
