# IM Gateway Agent Manager 模式设计方案

> 联网 Manager 的默认权限、迁移与命令限制见 [Manager 权限隔离](./manager-security.md)。本人管理授权按具体通道、绑定账号与私聊会话生效，使用[公共操作矩阵](./cli-operation-matrix.md)。旧的通用 Runner、调度与派发流程仅适用于独立可信运维场景。

## 背景

Bifrost 现有 IM Gateway 将每条 IM 会话 1:1 透传给单个 External Runner（Codex / Traex / Claude Code），并绑定到固定项目目录 `cwd`。在这种 Direct 模式下，IM 通道本质上是一个串行透传管道：

- 一旦当前 turn 在执行耗时编码或排查任务，后续消息只能 FIFO 排队或 `/g` 硬插话，无法自然并行推进多个项目、分支或设备任务。
- 业务上下文与个人长期记忆混在同一个项目目录会话里，切换仓库时容易串味或丢失上下文。
- 缺少“总控大脑”来统一调度多个后台 Worker Agent、接管本机已有 CLI 会话、以及经 Remote Invoke 跨设备控制远端节点。

本方案在同一 PR 内完整落地 **三阶段 Agent Manager 能力**：保留用户本地已安装的 External Runner 作为执行底座（不重新引入内置 LLM Runtime），在 Provider 级别引入可切换的工作模式开关（**默认 `manager`，可按 Provider 独立切换为 `direct`**），为每个 Provider 建立物理隔离的 Manager 独立工作区，并在飞书里原生展示 Worker 进度卡及“进度卡下开话题直指优先 Worker 上下文”的闭环交互。

---

## 用户目标验证清单

### 必须实现

1. **Provider 级独立工作模式开关（默认 `manager`）**
   - `ImProviderAgentConfig` 新增 `mode: manager | direct`（缺省默认 `manager`），每个 Provider 独立配置、独立切换，互不影响。
   - 支持 WebUI 开关（Provider 列表快捷切换 + 编辑弹窗）、CLI（`bifrost im provider add/update --mode manager|direct`）及 IM 内 `/mode [manager|direct]` 命令。
2. **多工作区、按 Provider 隔离的 Manager 工作区**
   - 每个开启 `manager` 模式的 Provider 自动初始化独立工作区（默认 `<data_dir>/agent-manager/<sanitized_provider_id>/`，支持 `manager_workspace` 显式覆盖）。
   - 自动引导工作区文件契约：`AGENTS.md`（Manager 调度宪法与控制面手册）、`MEMORY.md`、`USER.md`、`workspace.json`、`tasks/`，不覆盖用户已编辑内容。
   - Manager 模式与 Direct 模式使用相互隔离的 `session_key` 命名空间，切换模式不污染会话历史。
3. **Phase 1：异步 Worker 调度引擎、飞书进度卡与事件回流**
   - SQLite 持久化账本 `<data_dir>/admin/im_manager.db`（WAL 模式），管理 `im_manager_tasks`、`im_manager_worker_anchors`、`im_manager_task_events`。
   - 控制面 API `/_bifrost/api/im-gateway/manager/*` 与 CLI `bifrost agent spawn / list / status / logs / send / guide / stop / archive`。
   - 并发上限控制（Provider 级 `manager_max_concurrency`，默认 `4`）与防无限递归护栏（Worker `depth >= 1` 禁止再递归 `spawn`）。
   - Worker 派发时在飞书发送并实时更新独立进度卡（默认开启，支持 `--silent` 关闭），卡片 `message_id` 持久化为锚点。
   - **进度卡下开话题/回复优先上下文**：在飞书私聊或群聊中回复/开话题指向某 Worker 进度卡时，优先命中 Worker 锚点并向该 Provider 的 Manager 注入 `[Bifrost Priority Worker Context]`，群聊优先于普通群话题 fork 并保持 `reply_in_thread`。
   - **异步事件回流唤醒 Manager**：Worker 到达 `completed` / `failed` / `stopped` / `needs_input` 时经防抖合并回流触发 Manager 回调轮次，自主汇总汇报或继续调度。
4. **Phase 2：并行 worktree、阻塞决策 Choice Card 与本机 CLI 会话接管**
   - `bifrost agent spawn --worktree [--branch <name>]` 自动基于目标 Git 仓库创建隔离 `git worktree`，`bifrost agent archive --cleanup-worktree` 安全回收。
   - `bifrost agent ask <task_id> --question ... --option ...` 标记 Worker 为 `needs_input` 并向飞书发送交互式 Choice Card（`/manager_choice <task_id> <index>`），用户点击后自动把选择回传 Worker 并通知确认。
   - `bifrost agent sessions` 与 `bifrost agent adopt` 复用 `local_sessions.rs` 发现并纳管本机 Codex / Traex / Claude Code 已有会话。
5. **Phase 3：跨设备协同（Remote Agent Manager）**
   - `bifrost agent devices` 列出本机与已配对 Remote Invoke 远端设备（严格脱敏，不暴露密钥/token）。
   - `bifrost agent spawn --device <selector>` 解析唯一匹配的已配对远端设备，经 `bifrost remote --client-id <id> exec` 复用既有 E2E 加密与授权边界在远端执行并同步进度与终态回流。
   - Manager 运行时上下文自动包含工作区路径、活跃任务概览、可用 Runner 与已配对远端设备摘要。
6. **WebUI 体验**
   - Provider 设置页展示并可切换 `Agent Manager` / `Direct` 模式、自定义工作区、并发上限与 Worker 进度卡开关。
   - AI 页面提供 **Agent Manager** 总控面板：按 Provider 展示隔离工作区、实时 Worker 任务树、派发弹窗、日志时间线抽屉、发消息/引导、停止/归档、本机 CLI 会话接管与已配对设备视图。

### 必须不破坏

- Direct 模式行为、已有飞书/微信入站链路、已有群话题派生（非 Worker 卡片锚点）、已有 `bifrost agent run` / `bifrost agent guide --session`、Prompt 透传前缀顺序（`test_im_gateway_prompt_passthrough.sh`）以及 WebUI ↔ IM 跨通道进度同步均保持兼容。
- 严格遵循安全边界：禁止路径穿越、禁止 Worker 递归套娃、禁止在任何 API/上下文/日志中泄漏 secret/token/SSH 私钥、不触碰运行中的正式 9900 实例与 `~/.bifrost`。

### 必须真实验证与交付

- 单元测试覆盖所有新增后端模块与 CLI 参数解析，并通过 `make coverage-changed` 90% 门禁。
- 前端完成 typecheck / lint / Vitest 单元与组件测试 / build。
- 编写并执行三阶段 E2E 脚本 `e2e-tests/tests/test_im_agent_manager_e2e.sh`。
- 编写并立即逐条真实执行 `human_tests/im-agent-manager.md` 并更新 `human_tests/readme.md`。
- 完成两轮 Review/Fix/Test、项目校验、提交推送、创建 PR 并跟进远端 CI 到全绿。
- 使用编译好的 `bifrost` CLI 在独立端口与独立数据目录启动本地实例，供用户深度体验。

---

## 产品语义

### 1. 双工作模式与默认策略

| 维度 | `manager` 模式（默认） | `direct` 模式 |
| --- | --- | --- |
| 定位 | 总控调度中枢：轻量交互/直控设备直接答，重任务异步派发 Worker | 单通道直连：消息直接发给当前项目目录的单个 Runner |
| Session Key（私聊） | `{provider_id}:{user_id}` | `direct:{provider_id}:{user_id}` |
| Session Key（群聊） | `im:{provider_id}:group:{chat_id}` | `im:{provider_id}:direct:group:{chat_id}` |
| 工作目录 | Provider 隔离工作区 `<data_dir>/agent-manager/<provider_id>/`（可覆盖） | Provider `work_dir` 或全局 `work_dir` |
| `/cwd <path>` | 更新该 Provider 的默认目标项目目录（供派发 Worker 默认使用），Manager 工作区保持隔离 | 切换当前会话工作目录 |
| Worker 进度卡 | 默认在飞书展示并持久化卡片锚点 | 不适用 |

> 将默认 `manager` 模式保留在 canonical session key（`{provider_id}:{user_id}`、`im:{provider_id}:group:{chat_id}`）上，同时将 `direct` 模式隔离到 `direct:` 命名空间，既保证两模式切换零串味，又天然兼容既有的 WebUI↔IM 绑定、飞书群上下文账本与选择卡路由。

### 2. Provider 隔离工作区契约

每个 Provider 在首次进入 `manager` 模式（或通过工作区 API 查询）时自动初始化独立目录：

```text
<data_dir>/agent-manager/<sanitized_provider_id>/
├── AGENTS.md        # Manager 角色宪法、调度原语与优先上下文规则（仅首次创建，不覆盖用户修改）
├── MEMORY.md        # 长期跨任务记忆模板
├── USER.md          # 用户偏好与常用仓库/设备模板
├── workspace.json   # 元数据（provider_id、display_name、created_at、schema_version）
├── tasks/           # 任务摘要与归档产物目录
└── worktrees/       # Phase 2 自动创建的隔离 git worktree 目录
```

#### 提示词与前缀复用

- Codex app-server 新建的管家工作区只在 `AGENTS.md` 中保留记忆和偏好文件入口。保留已有文件，由 Codex 按实际工作目录加载项目规则。
- 管家对话、Worker 回调、定时唤醒及本地 Worker 在 `thread/start`、`thread/resume` 或 `thread/fork` 时保留 Codex 原生开发者指令。管家追加管理员配置的基础及开发者指令，然后追加固定角色与权限规则。Worker 只追加自己的固定规则。公开聊天请求不能通过参数设置内部角色和管理员指令。
- 管家 `turn/start` 用 `[Context]` 标明来源、调用者、会话、校验后的路由、发送状态和命中的 Worker。`[Message]` 后是消息正文。来源为 `user`、`worker_callback`、`scheduler` 或 `passive_observation`。内部事件无调用者，投递给 Owner 不代表 Owner 发起。飞书启用 Owner 授权时，内部唤醒使用只读沙箱和独立的单轮审批范围，不继承会话授权，也不会因收件人随后发言而自动放行。回调用 JSON 传递状态和结果预览，计划预检输出仅作为数据。
- 回调和计划期间的排队消息逐条恢复原发送者、路由及附件，重新判断管家访问权和审批。无权访问管家会话时使用独立请求，不读写管家历史。缺少发送者或目的地的记录告警并跳过。
- 用户偏好、Runner 说明、技能正文、CLI 路径及默认工作目录仅用于初始化。确认续接时管家只追加动态信息与消息，Worker 只追加新输入及附件。历史和压缩由 Codex 管理，Bifrost 不监听压缩、不维护重放状态、不补发前缀。
- 其他 Runner 和 Codex exec 保留每轮自包含的管家或 Worker 规则、命令及短摘要。Direct 模式与远端 `agent run` 保持原行为。
- 比较同一会话的出站区块长度及首次差异位置。公共前缀长度只反映可复用范围，实际命中以模型返回的缓存输入量为准。

### 3. 管家自然语言回复 vs Worker 飞书进度卡与话题优先上下文

1. **管家（Manager）走原生飞书 `post` 富文本 Markdown 气泡，卡片统一自适应默认宽度**：
   - 在 `manager` 模式下，管家自身的 IM 对话轮次与 Worker 事件回流汇报默认**不建笨重的飞书进度卡片**，而是通过飞书原生 `post` 富文本消息（`msg_type = "post"`，`{"zh_cn": {"content": [[{"tag": "md", "text": "..."}]]}}`）直接交付：兼具**自适应气泡宽度**（短消息不撑满整屏）与**原生 Markdown 富文本渲染**（加粗、行内代码、代码块、列表、链接）；单轮支持多段自然回复，且管家可在多步骤处理中按需主动发送多条消息。
   - **所有飞书交互卡片**（含自适应 Markdown 卡片、Worker 进度卡、Choice Card）统一使用 `"width_mode": "default"`，消除强制全宽通栏的割裂体验；**只有后台 Worker 才渲染带工具/计划时间线的进度卡片**，承接丰富的执行态信息并作为飞书话题锚点。
2. Manager 调用 `bifrost agent spawn` 时，若提供或继承了 IM 路由（`provider_id` + `receive_id_type` + `receive_id`，提示词模板已自动预填当前会话目标与实际端口）且 `show_progress_card = true`：
   - Bifrost 为该 Worker 创建专属 `ImAgentProgressRegistry` 快照，标题形如 `[Worker] <name> (<task_id> · <runner> · <branch|device>)`，展示实时工具调用流与底部提示“在此进度卡下回复或开话题，Manager 将优先把你的消息调度给此 Worker”。
   - 卡片首次发往飞书获得 `message_id` 后，立即写入 `im_manager_tasks.progress_card_message_id` 与 `im_manager_worker_anchors(provider_id, message_id -> task_id)`。
   - **Worker 进度卡冻结与滚动（Freeze & Rollover on New Input）**：当受管 Worker 收到新输入（包括闲置/已完成/失败/停止/等待决策状态下经 `bifrost agent send`、`retry`、`/answer` 或 Choice Card 续跑；运行中经 `bifrost agent send --mode steer` / `guide` 实时引导；以及 `mode=queue` 排队追问开始新一轮执行）时：
     - **冻结旧卡**：永不删除或撤回旧卡片；通过 `FeishuProgressCardSession::force_rollover_turn` 先将新卡发往会话/话题底部，再将旧卡以 `streaming_mode = false` 冻结并保留其历史输出与阶段状态（如 `Failed` 保持失败态、排队追问前保留上一轮终态摘要），并在状态栏标题、卡片正文末尾（`> 🔒 ...`）与会话摘要写入明确冻结提示，后续轮次不再修改旧卡。
     - **底部新卡与话题保持**：新进度卡沿用原 Worker 的线程/回复路由（`im_thread_id` 非空时保持 `reply_in_thread = true`），让用户在飞书聊天或话题底部直接看到最新活跃进度。
     - **双锚点与账本同步**：`im_manager_tasks.progress_card_message_id` 更新为新卡 `message_id`，`im_manager_worker_anchors` 追加新卡锚点并保留所有历史冻结卡锚点——用户在任意一张旧卡或新卡下回复/开话题均可命中同一 Worker 的 `[Priority Worker Context]`。
     - **优雅降级**：若旧卡冻结接口失败，仅记告警且不阻塞新卡发送、账本更新与 Worker 执行；若发新卡遇飞书瞬时错误，恢复原会话句柄并不丢弃 Worker 执行；若服务重启导致内存 `progress_registry` 冷启动，仍直接发出底部新卡并保留历史 SQLite 锚点。
3. 当用户在飞书里对这张卡片**回复或开启话题**（携带 `root_id` / `parent_id` / `reply_to.message_id`）：
   - 入站调度在普通群话题 fork **之前**优先查询 `im_manager_worker_anchors`。
   - 群聊仍执行显式 `@当前 Bot` 门禁，避免普通讨论误触发 Manager；私聊直接命中。
   - 命中后消息仍路由到当前 Provider 的 **Manager Session**（不创建孤立的 fork 会话），并附上优先任务信息。Codex app-server 只传任务 ID、名称和状态，其他 Runner 在出站上下文中追加 **`[Priority Worker Context]`** 区块，携带该 Worker 的 `task_id`、名称、状态、Runner、工作目录/分支/远端设备、最近输出摘要及近期事件。优先处理该任务，按需用 `bifrost agent guide/send/status/logs/stop` 查询或操作。
   - 若入站消息位于话题内，管家的自然语言回复自动通过 `reply_post_markdown(..., reply_in_thread = true)` 以飞书原生 `post` 富文本 Markdown 气泡保持在该话题中。
   - **管家思考态与交互精简**：飞书 OpenAPI 不提供独立于消息外的机器人“正在输入气泡”接口（编辑 `post` 会留下 `(已编辑)` 标记），因此管家处理期间仅给用户触发消息添加原生 `Typing` 表情回应并在回复后删除，不发中间占位消息、不创建重型进度卡，最终直接发送干净的原生 `post` 富文本 Markdown 气泡；并发连发消息在 Manager 模式下静默引导或排队，不发送“已发送到当前 Runner session / 消息已排队”等机械回执。
   - **Worker 卡片思考折叠与摘要**：Worker 进度卡的思考区块采用飞书 Card 2.0 `collapsible_panel`（`header.width: "auto_when_fold"`、旋转箭头、思考时自动展开、开始正文输出或终态后自动折叠），卡片 `config.summary.content` 按阶段动态展示 `[思考中...]` / `[执行工具]` / `[生成中]`。
   - **自主消息形态与显式文件发送**：`bifrost im send` 新增 `--post` / `--post-file`（飞书原生 `post` Markdown 气泡），Agent 可按需自主选择 `--text`、`--post`、`--markdown`/`--card-json`、`--image`、`--file`；彻底移除基于回复文本字符串匹配的自动上传/群发文件逻辑，避免误发文件。

### 4. 异步事件回流（Worker → Manager）

- Worker 终态（`completed` / `failed` / `stopped`）或进入 `needs_input` 时，向 `ManagerCallbackDispatcher` 提交回调事件。
- Dispatcher 按提供商、管家会话和投递路由做短窗口防抖（默认 800ms）。Codex 管家的结果按 `worker`、状态和 `resultId` 去重，同一 Worker 不同轮次可在同一条通知中出现。其他 Runner 保留原有按任务和状态合并的 `[Bifrost Manager Worker Event Notification]`。紧凑通道维持直接投递。
- Codex app-server 管家收到完成或失败回调时，`preview` 包含本轮输出的前 600 个 Unicode 字符，`truncated` 明确是否还有后文。决策问题单独保留 `question`。Worker 输出始终作为数据，不能更改管家的权限。
- 本地正常返回使用运行 ID，无运行 ID 的错误或远端完成事件生成独立 ID。仅开启通知、实际走 Codex 管家回调的结果写入 `im_manager_worker_results`，按 `(task_id, result_id)` 只插入一次。结果来自本次执行，不依赖可能被更新的任务摘要或最近 200 条事件。删除任务时事务内清理，归档保留。写入失败会记录告警，回调不提供无效引用。
- 预览足够时直接使用。需要核实失败、决策或交付细节时，执行 `bifrost agent result <worker> --run <resultId>`。默认输出该轮全文，`--offset 600 --limit 2000 --json` 从预览之后继续读取。`offset` 从零开始，按 Unicode 字符计数，`nextOffset` 为下一段起点，末尾为 `null`。启用 Owner 授权时按敏感读取判定。
- 管理 API 为 `GET /_bifrost/api/im-gateway/manager/tasks/{taskId}/result?run={resultId}&offset=0&limit=2000`。缺少轮次或非法范围返回 400，任务和结果不匹配或已删除返回 404。不会回退到 `status` 的最新回复。

### 5. 智能跟随推荐（Smart Follow-up Suggestions）

- **跨进程一致的待消费队列**：`im_manager.db` 新增 `im_manager_pending_followups(provider_id, session_key, suggestions_json, created_at, expires_at)` 表（SQLite WAL + `BEGIN IMMEDIATE` 原子 take），使主进程 `/_bifrost/api/im-gateway/manager/followups*` 控制面写入与 `im_gateway` auxiliary-worker 回复/回调消费完全一致、零状态分裂。
- **控制面与 CLI**：
  - `POST /_bifrost/api/im-gateway/manager/followups` / `bifrost agent followups set --provider <P> --session <S> "<Q1>" "<Q2>" "<Q3>" [--ttl-secs <SECS>] --json`：为本轮回复注册 1~3 条去重、截断、带 TTL（默认 300s）的一次性跟随问题。
  - `GET /_bifrost/api/im-gateway/manager/followups/recommend` / `bifrost agent followups recommend --provider <P> [--session <S>] [--limit <N>] --json`：返回最近任务摘要、活跃定时任务摘要及后端动态生成的 3 条候选推荐问题。
  - `bifrost im send ... --follow-up "<Q>"`：支持主动发送的独立飞书私聊气泡附带最多 3 条跟随问题（群聊/话题/非飞书安全忽略）。
- **防串轮与动态兜底**：
  - 每次 Manager 普通对话轮次与 Worker 回调轮次开始前清空当前 `(provider_id, session_key)` 的残留待消费推荐，避免旧轮次串轮。
  - 飞书私聊最终回复发出后优先原子消费 Manager 注册的推荐。Codex app-server 管家可以按需确认进度，只发送显式注册的推荐。其他 Runner 未注册或已过期时，按 `needs_input` → `running` → `failed` → `completed` → 活跃定时任务 → 自然中文默认推荐的优先级动态合成 3 条简洁（≤ 28 字符）可点击后续问题，全面替代静态三句模板；群聊、话题回复与云文档评论不触发 `push_follow_up`。

---

## 技术细节

### 模块布局

- `crates/bifrost-admin/src/im_gateway/types.rs`：新增 `ImProviderAgentMode` 与 `ImProviderAgentConfig` 扩展字段及辅助方法。
- `crates/bifrost-admin/src/im_gateway/manager_workspace.rs`：隔离工作区路径解析、防穿越清洗、幂等初始化与文件列表读取。
- `crates/bifrost-admin/src/im_gateway/manager_store.rs`：SQLite (`im_manager.db`) 存储 `ManagerTask`、`ManagerWorkerAnchor`、`ManagerTaskEvent`、`PendingWorkerQuestion` 与事务操作。
- `crates/bifrost-admin/src/im_gateway/progress_card/rollover.rs`：扩展 `FeishuProgressCardSession::force_rollover_turn` 与 `ImAgentProgressRegistry::force_rollover_existing` / `start_feishu_with_routing`，支持任意阶段卡片（`Running` / `Finished` / `Failed`）先发底部新卡再冻结旧卡、保留话题路由、重建空闲心跳与瞬时错误回滚降级。
- `crates/bifrost-admin/src/handlers/im_gateway/manager/progress_card.rs`：集中封装 Worker 飞书进度卡标题/终态渲染、线程路由解析、冻结滚动调度与 `im_manager_tasks.progress_card_message_id` / `im_manager_worker_anchors` 多锚点同步。
- `crates/bifrost-admin/src/handlers/im_gateway/manager/mod.rs`：
  - HTTP 路由 `/api/im-gateway/manager/*`：
    - `GET /manager/workspaces`、`GET /manager/workspaces/:provider_id`
    - `GET /manager/tasks`、`POST /manager/tasks/spawn`
    - `GET /manager/tasks/:task_id`、`GET /manager/tasks/:task_id/logs`
    - `POST /manager/tasks/:task_id/send`、`POST /manager/tasks/:task_id/guide`
    - `POST /manager/tasks/:task_id/stop`、`POST /manager/tasks/:task_id/archive`
    - `POST /manager/tasks/:task_id/ask`、`POST /manager/tasks/:task_id/answer`
    - `GET /manager/local-sessions`、`POST /manager/tasks/adopt`
    - `GET /manager/devices`
  - 后台 Worker 执行器（本地 External CLI Runner + 远端 Remote Invoke 执行器）、Git Worktree 生命周期管理、飞书进度卡桥接与防抖回调唤醒器。
- `crates/bifrost-admin/src/handlers/im_gateway/agent_outbound_context.rs`：扩展 Manager 模式运行上下文与 `[Priority Worker Context]` 渲染，按 Runner 区分线程指令与当轮信息。
- `crates/bifrost-admin/src/handlers/im_gateway/event_loop.rs` & `external_runner.rs` & `agent_chat.rs`：
  - 按 Provider 模式解析 session key 与 Manager 隔离工作区；
  - 入站优先检查 `im_manager_worker_anchors`；
  - 支持 `/mode` 与 `/manager_choice <task_id> <index>` 卡片动作处理。
- `crates/bifrost-admin/src/im_gateway/feishu_card_action.rs`：扩展 choice card 白名单允许严格校验的 `/manager_choice <task_id> <index>`。
- `crates/bifrost-cli/src/cli.rs` & `commands/agent.rs` & `commands/im.rs`：扩展 `bifrost agent` 全套 Manager 控制面子命令与 `bifrost im provider` 模式参数。
- `web/src/api/imGateway.ts`、`web/src/pages/Settings/tabs/ImGatewayTab.tsx`、`web/src/pages/Settings/tabs/imGateway/AgentManagerPanel.tsx`、`web/src/pages/AI/index.tsx`、`web/src/i18n/locales/{zh-CN,en}/`：WebUI 模式切换与总控面板。

### 安全与边界

1. **防递归**：Worker 的 `depth = parent_depth + 1`，当 `depth > 1` 或 `parent_session_key` 以 `mgr-worker:` 开头时直接拒绝 `spawn`（HTTP 400）。
2. **并发上限**：按 Provider 统计 `queued + running` 任务数，超过 `manager_max_concurrency` 返回 HTTP 429。
3. **路径安全**：`provider_id`、`task_id`、自定义 `manager_workspace` 与 `--cwd` 均校验边界，拒绝相对路径穿越；`git worktree` 仅在合法 Git 仓库中创建，清理前校验目录位于受管 `worktrees/` 根目录内。
4. **脱敏与授权**：`/manager/devices` 仅返回脱敏后的设备 ID、名称、relay URL、scope 与过期状态，绝不返回加密密钥、token 或 SSH 私钥；远端派发全程走 `bifrost remote` 既有 E2E 加密与授权校验。

---

## 验证方案

- **单元测试**：覆盖 `ImProviderAgentMode` 默认值与序列化、`manager_workspace` 隔离与防覆盖、`manager_store` SQLite CRUD/锚点/并发统计、防递归与并发限流、worktree 创建与安全清理、Choice Card `/manager_choice` 校验、Priority Worker Context 渲染、设备脱敏列表与 CLI 参数解析；通过 `make coverage-changed` 90% 门禁。
- **前端验证**：`pnpm typecheck`、`pnpm lint`、Vitest 单元/组件测试、`pnpm build`。
- **E2E 测试**：`e2e-tests/tests/test_im_agent_manager_e2e.sh` 使用 mock External Runner 与 fake Feishu OpenAPI 覆盖三阶段全部主链路与隔离边界。
- **真实场景验证**：`human_tests/im-agent-manager.md` 逐条在独立端口 Bifrost 实例上真实验证并记录结果。

---

## 演进与扩展

- **管家定时任务与周期唤醒（Manager Scheduled Tasks）**：详见 `design/im-agent-manager-schedules.md`（支持 `Once`/`Cron`/`Interval` 触发器、双会话模式、静默 `NO_ACTION` 协议、Misfire、自动熔断、最小间隔与配额护栏、`bifrost agent schedule` 控制面与 WebUI 总控集成）。

- **外部 Runner 分角色并发池与后台优先级队列**：
  - `ExternalCliRuntime` 将并发执行拆分为独立的 **Chat 交互池**（默认上限 `4`，受 Provider `agent_config.chat_max_concurrency` 或环境变量 `BIFROST_EXTERNAL_CLI_MAX_CONCURRENCY` 控制，范围 `1..=16`）与 **Worker 后台池**（`mgr-worker:*`，默认上限 `16`，受 `BIFROST_EXTERNAL_CLI_WORKER_MAX_CONCURRENCY` 控制，范围 `1..=32`），两池互不饿死且动态热更新。
  - Chat 交互池按优先级调度（`OwnerP2p > GroupInteractive > Background`），并在并发上限 `>= 2` 时默认为 Owner 私聊预留 `1` 个保底槽位（`BIFROST_EXTERNAL_CLI_OWNER_RESERVED_SLOTS`，`0` 可关闭），避免多群聊长任务占满槽位导致 Owner 私聊阻塞。
  - 超出并发上限的请求进入有界后台队列（默认容量 `64`，`BIFROST_EXTERNAL_CLI_MAX_QUEUE_SIZE`），默认不设 30 秒硬超时（仅当显式设置 `BIFROST_EXTERNAL_CLI_QUEUE_TIMEOUT_SECS > 0` 时生效），支持 `/stop` 与同会话替换即时取消且不泄漏槽位。
  - 交互会话排队超过阈值（默认 `6` 秒，`BIFROST_EXTERNAL_CLI_QUEUE_NOTICE_DELAY_SECS`）后发出单次轻量排队状态事件；排队期同会话连发消息直接识别 `queued` 状态并按 FIFO 有序入队，避免无活跃 Runner 时产生误导性引导失败。

- **跨 Provider 同目录多独立 Manager Session 与 Workspace Peer 相互感知**：
  - `ImProviderAgentConfig` 新增可选字段 `manager_session_scope`（`per_conversation` | `unified`，默认 `per_conversation`，旧配置未显式设置该字段时自动按 `per_conversation` 生效，保留 `unified` 作为可选单会话回退；Owner 主私聊直聊会话仍保持规范键 `{provider_id}:{owner_open_id}`，升级无缝兼容不丢失历史），同步覆盖 Admin API（`GET`/`PATCH /_bifrost/api/im-gateway/providers`）、CLI（`bifrost im provider add/update --manager-session-scope <per_conversation|unified>`）及 WebUI 设置页（含中英文 i18n）。
  - 通过平台无关的 `ConversationScope` 归一化所有入口：Feishu 区分 `direct` / `thread(chat_id, thread_id)`（含私聊话题、群话题与自动建话题根消息）/ `group(chat_id)` / `doc_comment(doc_token, comment_id)`；Weixin / WeChat 区分 `direct(user_id)` / `group(chat_id)`，严格维持按用户隔离的 `context_token` 绑定不跨会话泄露；Webhook 归入 `event(source, correlation_key)` 并在并发池以 `Background` 优先级运行，不阻塞人工聊天；WebUI / CLI 归入 `web(session_id)`。
  - 在 `per_conversation` 模式下，每个归一化 scope 分配独立 Manager `session_key` 与 Runner 线程，复用分角色优先级并发池（`OwnerP2p > GroupInteractive > Background`）真正并发执行；Worker 回调、`parent_session_key` 与回复路由精准回到发起它的会话与原入口，`owner_auth` 与 `is_non_owner_dm_group` 隔离红线保持不变。
  - **Workspace 级 Peer 注册表与轻量态势注入**：按规范化 `workspace_dir` 聚合挂载在同一 `manager_workspace` 下的跨入口、跨 Provider 活跃/近期 Manager Session（融合 `session_state.json` 与运行态）。仅当同目录存在其他 Peer 时，在 `[Context]` 中注入最多 5 条单行脱敏摘要（排除自身与 Worker）。非 Owner、自动建群的非 Owner 协作群、微信群以及 Webhook 等不受信任会话严禁看到 Owner 私有 Peer 摘要或读取历史；Owner 会话可单向感知同目录下的所有 Peer。
  - **按需跨 Session 读取**：提供 `GET /_bifrost/api/im-gateway/manager/peer-sessions` 与 `GET /_bifrost/api/im-gateway/manager/peer-sessions/{session_key}/read?tail=10` 及对应 CLI `bifrost agent sessions --workspace <PATH> --json` / `bifrost agent sessions read <SESSION_KEY> --tail 10 --json`（校验同 workspace 与 Owner 权限，默认脱敏密钥与微信 `context_token` 且有界截断；`owner_auth` 分类器将 `bifrost agent sessions` 纳入 `SensitiveRead` 管控）。

- **Workspace Mailbox（Manager 互信通信与 Worker 主动上报）**：详见 `design/im-agent-manager-mailbox.md`（基于 `im_manager_mailbox` SQLite WAL + `BEGIN IMMEDIATE` 原子表、Manager 默认 `inbox` / Worker `bifrost agent report` 默认 `notify`、`hop_count` 防乒乓死循环、Worker 30s 冷却与配额限流、`PeerTrustLevel` 信任与同 Workspace 隔离、`ManagerCallbackDispatcher` `Background` 优先级防抖合并唤醒、`[Context]` `Unread Mailbox` 非信任数据注入，以及 `/_bifrost/api/im-gateway/manager/mailbox*` HTTP API 与 `bifrost agent mailbox` / `bifrost agent report` CLI）。
