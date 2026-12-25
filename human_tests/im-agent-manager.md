# IM Gateway Agent Manager 模式真实场景测试用例

## 测试目标

验证 Bifrost IM Gateway **Agent Manager 三阶段完整能力** 在真实编译后的 `bifrost` 二进制、独立隔离端口与独立数据目录上的端到端行为，确保：

- 每个 Provider 可独立控制工作模式，且默认优先使用 `manager` 模式，支持随时切换回 `direct` 模式并保持会话上下文隔离。
- 多 Provider 各自拥有物理隔离的 Manager 工作区（含 `AGENTS.md` / `MEMORY.md` / `USER.md` / `workspace.json` / `tasks/` / `worktrees/`）。
- 异步派发 Worker 立即返回、在飞书发出并更新独立进度卡、在进度卡下开话题/回复时向 Manager 注入 `[Priority Worker Context]`，并在 Worker 终态/阻塞时经防抖回调唤醒 Manager。
- Phase 2（隔离 Git Worktree 创建与回收、Worker `needs_input` + 飞书 Choice Card 决策转发、本机 CLI 会话发现与接管）与 Phase 3（脱敏已配对设备查询与 `--device` 跨设备调度）均真实可用。
- WebUI（Provider 模式开关 + AI → Agent Manager 总控页面）打包嵌入二进制后可正常渲染并响应接口。

## 前置条件

- 使用独立端口与独立 `BIFROST_DATA_DIR` 启动新编译的 `bifrost` 二进制（严禁触碰正式端口 `9900` 与 `~/.bifrost`，不启用系统代理与托盘）。
- 本地具备 `python3` 与 `git` 用于搭建临时 Git 仓库、fake Feishu OpenAPI 与 mock Runner。

---

## 测试用例

### TC-IAM-01：Provider 默认 Manager 模式与多 Provider 隔离工作区
- **步骤**：
  1. 启动独立端口 `bifrost` 实例，创建两个飞书 Provider：`p-default`（不传 `mode`）与 `p-direct`（显式传 `mode: "direct"`）。
  2. 执行 `bifrost agent workspaces --json` 与 `bifrost im provider list`。
  3. 分别查询 `GET /_bifrost/api/im-gateway/manager/workspaces/p-default` 检查工作区初始化。
- **预期结果**：
  - `p-default` 有效模式为 `manager`，`p-direct` 为 `direct`。
  - 两个 Provider 的 `workspacePath` 相互隔离（`agent-manager/p-default` vs `agent-manager/p-direct`）。
  - `p-default` 工作区自动生成 `AGENTS.md`、`MEMORY.md`、`USER.md`、`workspace.json`、`tasks/`、`worktrees/`。
  - `bifrost im provider list` 展示 `MODE` 列且值准确。

### TC-IAM-02：异步派发 Worker、飞书进度卡发送与锚点持久化、防递归与并发上限
- **步骤**：
  1. 执行 `bifrost agent spawn` 在临时 Git 仓库派发带 `--worktree --branch feat/ht-worker` 的异步 Worker，并绑定飞书群目标。
  2. 立即检查返回的 `taskId`、`progressCardMessageId`、`worktreePath` 与 `worktreeBranch`。
  3. 以该 Worker 的 `workerSessionKey` 作为 `--parent-session` 再次调用 `bifrost agent spawn` 验证防递归护栏。
  4. 等待 Worker 完成，执行 `bifrost agent status <task_id>`、`bifrost agent logs <task_id>`、`bifrost agent list`。
- **预期结果**：
  - `spawn` 立即返回 `202` 与非空 `taskId`、`progressCardMessageId`，且隔离 worktree 目录真实存在。
  - Worker 递归 `spawn` 返回 400 并明确拒绝（`max dispatch depth is 1`）。
  - Worker 完成后状态变为 `completed`，`status` 与 `logs` 返回完整摘要与事件时间线；fake Feishu 收到进度卡创建与终态更新请求，并触发 Manager 异步回调。

### TC-IAM-03：飞书 Worker 进度卡下开话题回复 → Priority Worker Context 注入 Manager
- **步骤**：
  1. 通过 `/_bifrost/api/im-gateway/debug/mock-inbound` 模拟用户在 TC-IAM-02 的 Worker 进度卡（`rootId = progressCardMessageId`）下开话题回复（私聊与群聊 `@Bot` 两种场景）。
  2. 检查 mock Runner 捕获到的 Manager 执行目录 `cwd` 与完整 `prompt`。
- **预期结果**：
  - Manager 在 `agent-manager/p-default` 隔离工作区下执行（而非业务仓库目录）。
  - `prompt` 的 `[Bifrost IM Outbound Context]` 内包含 `[Priority Worker Context]`，精确标明该 Worker 的 `Priority Task ID`、`worktreeBranch`、状态及 `bifrost agent guide/send` 快捷指令，同时包含用户原始回复。

### TC-IAM-04：Worker 阻塞决策（Ask → 飞书 Choice Card → `/manager_choice` 转发）
- **步骤**：
  1. 执行 `bifrost agent ask <task_id> --question "是否继续发布？" --option "继续" --option "暂停" --json`。
  2. 检查任务状态转为 `needs_input` 且返回 `choiceCardMessageId`。
  3. 通过 `mock-inbound` 注入 `/manager_choice <task_id> 0`。
- **预期结果**：
  - fake Feishu 收到 Choice Card。
  - 注入 `/manager_choice <task_id> 0` 后决策「继续」自动转发给对应 Worker，pending question 被清空，Worker 执行新一轮并回到 `completed`。

### TC-IAM-05：Phase 2 Worktree 回收与本机 CLI 会话发现/接管
- **步骤**：
  1. 执行 `bifrost agent archive <task_id> --cleanup-worktree --json`。
  2. 检查原 `worktreePath` 目录是否已被安全移除。
  3. 执行 `bifrost agent sessions --json` 与 `bifrost agent adopt ext-ht-001 --adapter codex --provider p-default --name "HT Adopted" --json`。
- **预期结果**：
  - `archive` 返回 `worktreeRemoved: true`，任务状态为 `archived`，原 worktree 目录已删除。
  - `sessions` 正常返回 JSON 列表；`adopt` 返回 `role: "adopted"` 的受管任务且出现在 `bifrost agent list` 中。

### TC-IAM-06：Phase 3 脱敏设备清单与 `--device` 跨设备派发
- **步骤**：
  1. 在隔离 `BIFROST_DATA_DIR/remote-connections.json` 写入含敏感占位字段（`shared_secret_encrypted`、`grant_session_token`）的已配对远端设备 `sg-ht-node`。
  2. 执行 `bifrost agent devices --json`。
  3. 配置 `BIFROST_MANAGER_REMOTE_BIN` 指向受控脚本并执行 `bifrost agent spawn "check remote" --provider p-default --device sg-ht-node --silent --no-notify --json`。
- **预期结果**：
  - `devices` 返回本机与 `sg-ht-node`，且输出中绝不包含任何 secret/token 字段。
  - 远端 Worker 任务成功完成并在 `status` 摘要中回传远端执行输出。

### TC-IAM-07：CLI 与 IM `/mode` 双向切换模式与上下文隔离
- **步骤**：
  1. 执行 `bifrost im provider update p-direct --mode manager`，查询 `bifrost agent workspaces --provider p-direct --json`。
  2. 通过 `mock-inbound` 发送 `/mode direct` 与 `/mode manager` 验证 IM 内斜杠命令切换。
- **预期结果**：
  - CLI 与 IM 内 `/mode` 均可独立切换单个 Provider 模式，不影响其他 Provider。

### TC-IAM-08：WebUI 静态资源与 Agent Manager / Provider API 联调
- **步骤**：
  1. 访问独立实例的 `GET /_bifrost/` 与 `GET /_bifrost/ai/manager`（SPA 入口）及 `/_bifrost/api/im-gateway/manager/workspaces`、`/tasks`、`/devices`。
- **预期结果**：
  - WebUI 首页与 `/ai/manager` 路由返回 HTTP 200 且包含新版打包后的前端资源；所有 Manager API 返回 200 合法 JSON。

### TC-IAM-09：Worker 收到新输入时冻结旧飞书进度卡并滚动发送底部新卡（双锚点与话题路由回归）
- **步骤**：
  1. 使用新编译的 `./target/debug/bifrost` 二进制在独立临时端口与独立 `BIFROST_DATA_DIR`（显式设置 `BIFROST_DISABLE_TRAY=1`、`BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT=1`、`--no-system-proxy`、`BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL=1`）启动服务，并挂载本地 fake Feishu OpenAPI 与可控 mock External Runner。
  2. 通过 `bifrost agent spawn` 派发绑定飞书群话题（`--reply-to om_ht_root --thread-id omt_ht_1`）的 Worker，等待首轮完成，记录首张进度卡 `CARD_1`。
  3. 对已完成的 Worker 执行 `bifrost agent send <task_id> "HT_FOLLOW_UP"`，等待第 2 轮完成，记录新卡 `CARD_2`。
  4. 对该 Worker 执行 `bifrost agent retry <task_id> --prompt "HT_RETRY"`，等待第 3 轮完成，记录新卡 `CARD_3`。
  5. 通过 `/_bifrost/api/im-gateway/debug/mock-inbound` 分别在已冻结旧卡 `CARD_1` 与最新卡片 `CARD_3` 下模拟话题回复。
  6. 派发慢速 Worker 并携带 `--mode queue` 排队追问 `HT_QUEUED_TURN_2`，放行首轮后等待第 2 轮完成；验证排队入队时不提前建卡、第 2 轮启动时才冻结首轮卡（保留首轮输出）并滚动新卡。
  7. 按 PID 定向清理测试派生进程并删除临时目录（严禁触碰正式端口 `9900` 与 `~/.bifrost`）。
- **预期结果**：
  - `CARD_1`、`CARD_2`、`CARD_3` 为三条不同 `message_id`，fake Feishu 收到零次 `DELETE`/撤回调用。
  - `CARD_1` 与 `CARD_2` 均被 `PUT /cardkit/v1/cards/{card_id}` 与 `PUT .../settings` 冻结（`streaming_mode: false`），保留各自历史输出并附带明确冻结提示，且后续轮次输出绝不再写入已冻结旧卡。
  - 所有滚动新卡均保持 `/open-apis/im/v1/messages/om_ht_root/reply` 且 `reply_in_thread: true`。
  - `bifrost agent status <task_id> --json` 的 `progressCardMessageId` 更新为最新卡片 `CARD_3`。
  - 在已冻结旧卡 `CARD_1` 与最新卡片 `CARD_3` 下回复均成功向 Manager 注入针对同一 `task_id` 的 `[Priority Worker Context]`。
  - `mode=queue` 排队消息在首轮结束切入第 2 轮时冻结首轮卡（含首轮输出）并发送底部新卡完成第 2 轮。

---

## 执行记录

- **执行日期**：2026-12-24
- **执行环境**：macOS arm64，编译产物 `./target/debug/bifrost`（含最新 `web/dist` 静态资源），独立随机端口与临时 `BIFROST_DATA_DIR`（未触碰 `9900` 与 `~/.bifrost`，禁用系统代理与托盘）。
- **逐条结果**：
  - **TC-IAM-01**：PASS — `p-default` 默认生效为 `manager`，`p-direct` 为 `direct`；各自工作区路径物理隔离，`p-default` 自动初始化 `AGENTS.md`/`MEMORY.md`/`USER.md`/`workspace.json`/`tasks`/`worktrees`；`bifrost im provider list` 正确显示 `MODE` 列。
  - **TC-IAM-02**：PASS — `bifrost agent spawn --worktree --branch feat/ht-worker` 立即返回 `taskId`、`progressCardMessageId` 与隔离 `worktreePath`；Worker 以自身 `workerSessionKey` 递归 `spawn` 被服务端以 HTTP 400 拒绝（`max dispatch depth is 1`）；任务终态为 `completed`，`status`/`logs`/`list` 均正常返回。
  - **TC-IAM-03**：PASS — 实测过程中发现并发连续在 Worker 进度卡下发私聊 + 群聊 `@Bot` 回复时，并发事件路径 `agent_chat_concurrent.rs` 未先命中 Worker 卡片锚点导致群聊排队消息丢失优先上下文；修复 `agent_chat_concurrent.rs` 与 `external_runner.rs` 队列出队刷新逻辑后复测，私聊与群聊并发回复均在 `agent-manager/p-default` 工作区运行并准确注入 `[Priority Worker Context]`。
  - **TC-IAM-04**：PASS — `bifrost agent ask` 标记 `needs_input` 并发送 Choice Card；注入 `/manager_choice <task_id> 0` 后决策自动转发并驱动 Worker 完成新一轮执行。
  - **TC-IAM-05**：PASS — `bifrost agent archive --cleanup-worktree` 返回 `worktreeRemoved: true` 且原 worktree 目录已移除；`bifrost agent sessions` 正常返回 JSON，`bifrost agent adopt` 成功创建 `role: "adopted"` 任务并出现在列表。
  - **TC-IAM-06**：PASS — `bifrost agent devices --json` 返回本机与 `sg-ht-node` 且不含任何 secret/token；`bifrost agent spawn --device sg-ht-node` 成功经受控远端派发完成并回传输出。
  - **TC-IAM-07**：PASS — `bifrost im provider update --mode manager` 及 IM 内 `/mode direct`、`/mode manager` 均准确切换单 Provider 模式。
  - **TC-IAM-08**：PASS — 携带 `Accept-Encoding: gzip` 访问 `/_bifrost/` 与 `/_bifrost/ai/manager` 返回 HTTP 200 HTML SPA，`/manager/workspaces`、`/manager/tasks`、`/manager/devices` 均返回 200 合法 JSON。
  - **TC-IAM-09**（2026-12-25）：PASS — 新编译 `./target/debug/bifrost` 在独立临时端口与独立 `BIFROST_DATA_DIR`（禁用系统代理/托盘/Sync 自动登录弹窗）实测通过：`spawn`→`send`→`retry` 依次生成 3 张不同底部卡片（`om_ht_1` / `om_ht_2` / `om_ht_3`），全部保持 `/im/v1/messages/om_ht_root/reply` 与 `reply_in_thread: true`；fake Feishu 零次 `DELETE`/撤回调用，`card_ht_1` 与 `card_ht_2` 均以 `streaming_mode: false` 冻结并保留各自历史输出与明确冻结提示、不再被后续轮次覆写；`status` 更新为 `om_ht_3`；在旧卡 `om_ht_1` 与新卡 `om_ht_3` 下回复均成功注入同一 Worker 的 `[Priority Worker Context]`；`--mode queue` 排队追问入队时不提前发卡，首轮完成切入第 2 轮时冻结首轮卡（含 `HT_Q1_DONE`）并滚动至底部新卡完成 `HT_Q2_DONE`。同期复跑 `e2e-tests/tests/test_im_agent_manager_e2e.sh` 全部 3 阶段通过。
