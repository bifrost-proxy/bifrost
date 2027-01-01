# Workspace Mailbox 设计方案（Manager 互信通信与 Worker 主动上报）

## 背景与目标

在 Bifrost Agent Manager 支持同一 `manager_workspace` 下多独立 Manager Session（跨入口、跨 Provider 并发）以及后台受管 Worker 执行后，存在两类刚需通信场景：

1. **Manager ↔ Manager 跨会话协同**：同 Workspace 的不同 Manager Session（例如飞书私聊 Manager 与微信私聊 Manager、或不同话题 Manager）需要低成本交接上下文、同步提醒或告警，而不是每次都靠用户手动复制粘贴或反复重读完整历史。
2. **Worker → Parent Manager 主动进展上报**：长耗时后台 Worker 在执行途中达成关键里程碑、发现阻断性风险/意外根因、或产出重要中间产物时，需要有克制地主动通知父 Manager，让 Manager 及时同步给用户或调整调度，而无需等到 Worker 终态回调。

**Workspace Mailbox** 基于既有 `im_manager.db`（SQLite WAL + `BEGIN IMMEDIATE`）、`PeerTrustLevel` 信任边界与 `ManagerCallbackDispatcher` 防抖回调机制，提供统一、幂等、低噪声、防死循环且安全隔离的异步信箱基础设施。

---

## 数据模型与存储（`im_manager.db`）

在 `crates/bifrost-admin/src/im_gateway/manager_store.rs` 初始化 `im_manager_mailbox` 表，并在 `crates/bifrost-admin/src/im_gateway/manager_mailbox.rs` 中以 `BEGIN IMMEDIATE` 事务提供原子读写：

| 字段 | 类型 | 说明 |
| --- | --- | --- |
| `mail_id` | `TEXT PRIMARY KEY` | 唯一标识，格式 `mail_<12-hex>` |
| `workspace_dir` | `TEXT NOT NULL` | 经 `normalize_workspace_dir` 规范化的共享工作区路径 |
| `provider_id` | `TEXT NOT NULL` | 目标会话归属的 IM Provider ID |
| `to_session_key` | `TEXT NOT NULL` | 收件 Manager `session_key` |
| `from_kind` | `TEXT NOT NULL` | `manager` \| `worker` |
| `from_id` | `TEXT NOT NULL` | 发件 Manager `session_key` 或 Worker `task_id` |
| `from_label` | `TEXT` | 可选发件人展示名（Worker 默认自动填入 `task.name`） |
| `kind` | `TEXT NOT NULL` | `progress` \| `alert` \| `handoff` \| `note` |
| `topic` | `TEXT` | 可选短标题（单行截断 ≤ 160 字符） |
| `body` | `TEXT NOT NULL` | 正文，上限 `16 KiB`（`16_384` 字节） |
| `delivery_mode` | `TEXT NOT NULL` | 实际生效模式：`inbox` \| `notify` |
| `dedupe_key` | `TEXT` | 可选幂等/去重键（≤ 128 字符） |
| `hop_count` | `INTEGER NOT NULL DEFAULT 0` | 唤醒跳数，用于防乒乓环路 |
| `status` | `TEXT NOT NULL` | `unread` \| `read` \| `acked` |
| `created_at` | `INTEGER NOT NULL` | 创建时间戳（epoch ms） |
| `read_at` | `INTEGER` | 首次读取/消费时间戳 |
| `acked_at` | `INTEGER` | 显式确认时间戳 |
| `expires_at` | `INTEGER NOT NULL` | 默认 TTL 7 天。读取按时戳过滤，过期清理由定时任务及写入事务分批完成 |

### 索引

- `idx_im_manager_mailbox_to_status(to_session_key, status, created_at)`
- `idx_im_manager_mailbox_workspace(workspace_dir, created_at)`
- `idx_im_manager_mailbox_from(from_kind, from_id, created_at)`
- `idx_im_manager_mailbox_dedupe(to_session_key, dedupe_key)`

### 幂等与去重

同一目标会话、发送者角色与身份、Provider、工作区实体和会话代次内，未过期的相同 `dedupe_key` 与相同业务请求返回原记录，不重复唤醒。正文、主题、类型、请求投递模式或 TTL 不同返回 409，响应不含旧正文。不同发件人可独立使用同一个键。

---

## 投递模式、权限边界与三条硬护栏

### 默认策略

- **Manager ↔ Manager**：默认 `delivery_mode = inbox`（静默入箱，零额外唤醒 Token）；仅当显式指定 `--mode notify` / `--notify` 时才唤醒目标 Manager。
- **Worker → Parent Manager（`bifrost agent report`）**：默认 `delivery_mode = notify`（触发防抖唤醒以便 Manager 及时同步给用户）；显式传入 `--silent` 时降级为 `inbox`。

### 硬护栏 1：防乒乓死循环（`hop_count`）

- Manager → Manager 的 `notify` 强制 `max_hops = 1`（`MAX_MAILBOX_NOTIFY_HOPS = 1`）。
- 当某轮 Manager 由 mailbox `notify` 唤醒执行时：
  1. `ManagerCallbackDispatcher` 向该轮 Runner 注入 `BIFROST_MAILBOX_HOP=<incoming_hop + 1>`；CLI 调用 `mailbox send` 时自动读取并透传 `hopCount`；
  2. 同时在进程内通过 RAII 守卫 `active_mailbox_hops` 登记该 `session_key` 当前活跃唤醒跳数（覆盖常驻 `app-server` 复用进程场景）。
- 服务端取 `effective_hop = max(request.hopCount, active_hop)`；当 `from_kind == manager && delivery_mode == notify && effective_hop >= 1` 时，自动降级为 `inbox` 并返回 `downgradedToInbox: true, woke: false`，彻底阻断 A↔B 互发 `notify` 死循环。

### 硬护栏 2：Worker 防刷屏限流

- 同一 Worker（`from_kind = worker, from_id = task_id`）触发 `notify` 受双重约束（在 `BEGIN IMMEDIATE` 事务内原子统计）：
  - **冷却窗口**：默认 `30` 秒（可通过 `BIFROST_MAILBOX_WORKER_NOTIFY_COOLDOWN_SECS` 配置，便于测试与调优）；
  - **每任务上限**：默认 `20` 次 `notify`（可通过 `BIFROST_MAILBOX_WORKER_NOTIFY_MAX_PER_TASK` 配置）。
- 超过冷却窗口或次数上限的上报仍安全落库为 `inbox`（不丢失记录），返回值显式标注 `woke: false, rateLimited: true`。

### 硬护栏 3：权限与信任隔离

- **Worker 严格绑定父会话**：Worker 发信必须通过已登记的 `task_id`；`to_session_key` 缺省自动指向 `task.parent_session_key`，显式传入非 `parent_session_key` 或不匹配的 `provider_id` 直接返回 `403 Forbidden`。严禁 `mgr-worker:*` 冒充 `from_kind = manager`（`403 Forbidden`）。
- **同 Workspace 强校验**：Manager ↔ Manager 通信要求发件人与收件人经 `normalize_workspace_dir` 规范化后的 `workspace_dir` 完全一致，跨 Workspace 返回 `403 Forbidden`。
- **`PeerTrustLevel` 信任隔离与防探测**：发件 Manager 必须先通过 `is_session_trusted_owner_for_peer_access` 校验（非 Owner 低信任群聊、Webhook、非 Owner 私聊等均被拦截）；校验前置在目标会话查询之前，统一返回 `403 Forbidden`，既阻止低信任会话向 Owner 发 `notify`，也阻止未授权跨会话存在性探测。
- **收件箱访问隔离**。服务端以授权主体决定对象权限。Owner Manager 只能读写自己名下的邮箱，Worker 仅可向绑定的父会话回报。冲突身份直接拒绝。
- **低信任数据**。上下文使用结构化的邮件 ID、来源角色和固定类型。任意标签、主题、正文均保留在原始邮件中，授权操作可按 ID 查阅。

---

## 唤醒调度与 `[Context]` 自动注入

### `ManagerCallbackDispatcher` 防抖合并唤醒

- 一般通知复用 `ManagerCallbackDispatcher`，重要告警采用下文的独立持久投递。
  - 短时间内到达同一目标会话的多封 `notify` 邮件合并为一次紧凑唤醒通知；
  - 纯 Mailbox 唤醒使用 `ExternalCliQueuePriority::Background` 优先级，绝不抢占 Owner 实时私聊保底槽位；
  - 若 Manager 判断无需打扰用户，回复精确 `NO_ACTION` 即可静默跳过 IM 推送；
  - 唤醒轮次成功完成后，自动将本批已投递的 `notify` 邮件从 `unread` 标记为 `read`，避免后续轮次重复出现在 `Unread Mailbox` 中（仍可通过 `mailbox read` 查看全文或 `mailbox ack` 确认）。

### `[Context]` `Unread Mailbox` 区块

- 每轮展示最多五封当前身份有权查看的未读邮件，优先告警，同级最早到达者排在前面。
- 上下文提示通过授权的 `mailbox read` 和 `ack` 查阅与确认。
- 状态流转：`unread` → `read`（调用 `GET /mailbox/{mail_id}` 或完成 `notify` 唤醒投递）→ `acked`（调用 `POST /mailbox/ack`）。

---

## HTTP 控制面 API 与 CLI

### HTTP API（`/_bifrost/api/im-gateway/manager/mailbox*`）

- `POST /_bifrost/api/im-gateway/manager/mailbox/send`：统一处理 Manager 发信与 Worker 上报，返回 `{ success, message, woke, deduplicated, rateLimited, downgradedToInbox }`。
- `GET /_bifrost/api/im-gateway/manager/mailbox?session_key=<K>&status=unread|read|acked|all&limit=20`：列出指定会话邮件。
- `GET /_bifrost/api/im-gateway/manager/mailbox/{mail_id}?session_key=<K>&mark_read=true`：读取单封邮件全文并按需标 `read`。
- `POST /_bifrost/api/im-gateway/manager/mailbox/ack`：批量确认 `mailIds` 为 `acked`。

### CLI（`crates/bifrost-cli`）

- `bifrost agent mailbox send --to <SESSION_KEY> --kind <progress|alert|handoff|note> [--topic <TITLE>] [--mode inbox|notify] [--notify] [--dedupe-key <KEY>] [--from-session <KEY>] [--provider <P>] "<MESSAGE>" [--json]`
- `bifrost agent mailbox list [--session <KEY>] [--status unread|read|acked|all] [--limit 20] [--json]`
- `bifrost agent mailbox read <MAIL_ID> [--session <KEY>] [--no-mark-read] [--json]`
- `bifrost agent mailbox ack <MAIL_ID...> [--session <KEY>] [--json]`
- `bifrost agent report "<MESSAGE>" [--kind progress|alert] [--topic <TITLE>] [--silent] [--dedupe-key <KEY>] [--task <TASK_ID>] [--json]`（默认自动读取 Worker 环境变量 `BIFROST_MANAGER_TASK_ID` / `BIFROST_PARENT_SESSION` / `BIFROST_MANAGER_PROVIDER`）

### Worker 环境变量与运行时提示词

- 派发受管 Worker 时自动向进程环境注入 `BIFROST_MANAGER_TASK_ID`、`BIFROST_PARENT_SESSION`、`BIFROST_MANAGER_PROVIDER`；Manager 轮次注入 `BIFROST_MANAGER_SESSION`、`BIFROST_MANAGER_PROVIDER`（Mailbox 唤醒轮次额外注入 `BIFROST_MAILBOX_HOP`）。
- 在 `managed_instructions.rs` 与 `build_worker_runtime_instructions` 中加入克制指引：Worker 仅在**关键里程碑达成、发现阻断性风险/意外根因、或产出重要中间产物**时调用 `bifrost agent report "..."`，避免日常碎步刷屏；Manager 提示词补充简洁的 `mailbox` 用法提示。

---

## 验证方案

- **存储单测**（`manager_mailbox.rs`）：SQLite CRUD、TTL 过期清理、`dedupe_key` 幂等、`hop_count >= 1` 降级、Worker 30s 冷却与次数上限限流、正文 16 KiB 上限、`Unread Mailbox` 截断与密钥脱敏。
- **HTTP 与回调集成测试**（`mailbox_tests.rs`）：Manager ↔ Manager 默认 `inbox` 与 `--notify` 唤醒、`hop_count` 防乒乓环路、Worker `report` 默认 `notify`/`--silent`/冷却限流/越权目标拒绝、`PeerTrustLevel` 非 Owner/Webhook 拦截与防探测、跨 Workspace 拦截、`[Context]` 渲染与回调格式化。
- **CLI 单测**（`agent_mailbox.rs`）：`bifrost agent mailbox send|list|read|ack` 与 `bifrost agent report` 参数解析、环境变量自动继承与 HTTP 往返（使用 `run_with_large_stack` 兼容 Linux 2 MiB 线程栈）。
- **门禁**：`cargo fmt`、`cargo clippy -D warnings`、`make coverage-changed`（changed-lines ≥ 90%）与远端 GitHub Actions CI 全绿。

## 交付与绑定规则

- 微信 Worker 只在创建任务时登记一次绑定。提交邮件时使用与 Provider 更新相同的进程间锁，按原接收人、父会话和任务核对加密投递窗口。重新登录后，列表、读取、确认、上下文、延迟回调、实际发送分别校验。发送和恢复都不能补登记。相同绑定的重连保留有效邮件。
- 自动已读需要渠道成功回执、微信加密队列已持久接收，或模型明确返回 `NO_ACTION`。持久接收后由渠道重放，不能当作用户已经收到。回调失败、空回复和忙碌回退应包含批次中的邮件及 Worker 结果。其他主动发送不能代替本批回执。失败时邮件保留未读。回调期间的 hop 只覆盖模型执行，释放后再处理排队用户轮次。
- 同一 Provider、父会话和排序后的邮件 ID 集合确定通知标识。微信可用相同标识重放，飞书在重试时沿用同一 UUID。群话题必须解析到与目标会话相符的绑定及根消息。文本和附件回复失败均不得转发主群。
- SQLite 表 `im_manager_mailbox_quota` 按任务记录累计通知数和上次通知时间。与入箱共用立即事务，去重、降级或回滚不计数。升级在 TTL 清理前按仍存在的历史记录回填，已在旧版清理的记录无法还原。删除任务时释放相应计数。
- 远端调度只通过 `remote exec --env` 指定任务号、父会话和 Provider。远端 `agent run --json` 为每轮创建临时回环通道，运行器通过 `agent report` 传回结构化事件。父端检查派发任务、远端设备和目标身份，复用本地入箱流程。远端 `forwarded` 只表示交给远程流，最终入箱以父端记录为准。两端都需要支持该协议。
- 一般通知在提交和内存唤醒之间仍有中断窗口。重要告警使用持久队列恢复。

## 授权和会话代次

管理端启动时清理旧凭据，为本地 CLI 写入按端口分开的随机凭据（Unix 权限 0600）。管理路由也接受通过现有管理员 JWT 检查的请求。单凭回环地址、任务号、会话名或自报的角色均不能获得邮箱访问权。CLI 仅在目标为本机时附加邮箱凭据，受限的 Runner 不继承管理员请求头，远程 Worker 沿用配对执行流。管理员目录和运行器必须在受信任的操作系统权限边界内隔离。同一系统用户若可直接读取管理数据目录，也可直接读 SQLite 或本地凭据。

Manager 和本地 Worker 的随机凭据有效期为 15 分钟，数据库仅存摘要。每次签发对应一个会话或任务，保持 Provider、应用身份、账号、工作区和会话代次的绑定。切换账号或工作区使旧凭据失效，重新登录也不会恢复旧凭据。任务停止后禁止继续回报。本地 Worker 即使从未回报，首次使用时若已达到 15 分钟也会收到 403。使用凭据不会续期，需由服务端在新的已授权执行轮次重新签发。停止任务会使新凭据立即失效。配对远端回报走原任务执行流，不接收本机能力。清空会话、迁移工作区或改变信任等级时轮换代次。Unix 同时核对工作区的设备号和 inode，其他系统使用规范化路径。会话和 Provider 写入锁保护数据库操作，发送前再次核验。已经提交给第三方的请求不能撤回。

## 关键告警的持久投递

- 仅有效模式为 `notify` 且种类为 `alert` 的邮件进入可重放队列。SQLite 事务同时写入邮件及投递意图。普通进度默认尽力唤醒，静默邮件保留在 `stored`。
- 调度器启动扫描并每两秒检查，进程间以立即事务领取，租约 30 秒，每 10 秒续期。领取凭据必须在发送前和确认时仍有效。每封告警单独使用稳定投递 ID。发送前被抢占最多尝试四次，重试间隔为 2、4、8 秒。身份失效或超过预算转为 `failed`。
- `queued` 表示待领取，`leased` 表示有处理者，`sending` 表示进入发送边界。`model_handled` 表示明确静默消费，`provider_accepted` 表示微信持久队列接管，`delivered` 表示渠道接口返回成功，均不证明用户阅读。发送中崩溃或结果不确定可进入 `unknown`，保留未读并停止自动重发。渠道不能保证端到端恰好一次。手动读取和确认可终止尚未发送的唤醒。
- 授权的发送与读取响应包含 `deliveryState`。按邮件 ID、尝试次数和状态排查租约失效或失败。出站记录保留批次 ID，通知上下文和回退禁止夹带原始标签、主题、正文或渠道错误详情。
- 每个目标最多 2,048 条有效邮件，邮箱总量限制 32,768 条，超限返回 429。每次最多清理 128 条过期邮件，调度器每分钟清理，也在写入时清理。列表、预览和不改变状态的读取只读。普通通知最多 128 个活跃桶，每桶最多 16 条邮件，尾部防抖设三秒上限。溢出时保留未读箱并记录警告。

## 迁移和恢复

先停止该数据目录的所有写入者。在可信离线目录通过 SQLite 一致备份或 `VACUUM INTO` 创建快照，连同配套的账号绑定、会话元数据、配置和密钥材料一起保护并验证。不要只复制正在使用的数据库主文件。迁移使用增量表、索引与幂等回填，旧记录标记为 `legacy`，启动时一律不补发。仅当原微信加密窗口仍能证明任务、接收人、父会话和原工作区一致，并且会话没有重新分配时，才允许读取对应历史邮件。其他旧邮件保留在原表，隔离至 TTL 到期。需要恢复时，管理员应在可信离线快照中核实原属关系，禁止按当前账号批量重绑。

程序降级不会撤销数据库迁移。旧程序不能强制新权限或识别待投递状态。需要回退时先停止所有写入者，归档新版本数据和待核对的投递记录，在独立目录验证匹配版本的完整快照及 `PRAGMA integrity_check`，再恢复整套数据。旧快照不含升级后的新邮件，需核对渠道回执和 `unknown` 后再决定是否人工补发，禁止新旧进程同时写入。

## 用户通知与回执

- 每条通知先说任务名和事件，再给可核实的短结果。普通进度没有独立的公开摘要字段。回调只依据同一账号、父会话和接收目标授权的任务记录提供名称及状态，例如“「图表导出」有新进展，目前正在执行。”缺少安全名称时用“后台任务”。协作会话按消息种类提示提醒、交接或告警。
- Manager 的结构化输入使用 `publicEvent` 提供同一口径，保留内部消息 ID。回退和模型提示都不使用邮件标题、正文或自报标签补全事件。模型原样复制内部模板或私有字段时改用安全回退。批量逐项说明，混合批次同时保留独立任务结果。
- 阅读仅更新收件箱。明确确认（ACK）取消未发送意图。投递前须重新验证授权、有效期、未确认状态和待投递意图，告警还须校验租约。已投递、渠道已接收及明确静默的记录不再唤醒。迁移时保留旧版已结算状态。
- 单一任务的即时回执关联渠道消息 ID 与任务，引用时再核验账号、会话和接收人。混合多个任务时不猜测归属。消息日志仍只保留通知批次标识。微信排队尚无渠道消息 ID 时不能建立即时引用关联。
