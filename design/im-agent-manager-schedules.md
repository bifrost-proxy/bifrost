# Agent Manager 定时任务与周期唤醒机制设计方案

## 背景与目标

Bifrost 已落地三阶段 **Agent Manager（管家）模式**（Provider 隔离工作区、异步 Worker 调度、飞书原生 `post` 气泡、Worker 进度卡话题锚点、事件防抖回流与跨设备协同），但当前定时任务系统（`ImSchedule`）仍停留在传统 Direct 模式语义，无法作为管家的原生调度能力：

1. **执行路径割裂**：现有 `task_type = agent` 定时任务默认使用孤立的 `schedule:<id>` 会话与普通 `work_dir`，不进入 Provider 隔离的 Manager Workspace，无法读取管家的 `AGENTS.md` / `MEMORY.md` / `USER.md`，也不注入 `[Bifrost IM Outbound Context]` 与 `[Agent Manager Mode]` 控制面，定时唤醒的 Agent 既看不到当前 Worker 和远端设备，也无法派发异步 Worker。
2. **缺少一次性定时/延迟提醒**：现有 `ScheduleTrigger` 仅支持 `cron` 与 `interval`，无法承接“15 分钟后检查 CI”、“今晚 18:00 提醒发版”等高频一次性任务。
3. **打扰性强、缺少静默协议**：每次定时执行都会强制向 IM 发送机械文本模板（`**Schedule <id> executed** ...`），即便是“巡检无异常”或管家已通过 `bifrost im send` / Worker 进度卡汇报，也会重复刷屏。
4. **缺少生产级稳定性与成本护栏**：缺少 Misfire（离线补发/防风暴）策略、连续失败自动熔断（Circuit Breaker）、生命周期上限（`max_runs` / `expires_at`）、最小间隔与配额保护、全局并发闸门、以及禁止后台 Worker 越权建定时任务的安全边界。

参考 **Codex Automations**、**Temporal / Quartz Misfire** 与 **Durable Alarm** 等顶级工程实践，本方案在复用现有统一调度引擎与持久化通道的基础上，将 **Manager Scheduled Tasks** 打造为 Agent Manager 的一等公民能力。

---

## 用户目标验证清单

### 必须实现

1. **统一调度内核增强（零双轨分裂）**
   - 在 `ScheduleTrigger` 新增 `Once { run_at }` 一次性定时触发器（支持 RFC3339 时间戳、Unix 毫秒及 CLI `--in 15m/2h/1d` 相对延迟语法），执行后自动停用并清空 `next_run_at`。
   - 在 `ScheduleTaskType` 新增一等公民 `Manager`（`task_type = "manager"`），并配套 `ScheduleManagerTask` 配置结构，与既有 `Script` / `Agent` 完全向后兼容。
   - 统一持久化至 `im_gateway_schedules.json` 与 `im_gateway_runs.json`，由 `im-gateway-worker` 内的单一 `ImScheduler` 驱动，彻底消除 Admin 与 Worker 进程间分裂状态。
2. **管家原生唤醒语义（Codex Automations 范式）**
   - **双会话模式（`session_mode`）**：
     - `manager_session`（默认）：唤醒该 Provider + 会话路由对应的真实管家会话，复用与 `ManagerCallbackDispatcher` 一致的礼貌会话锁与队列排水机制，绝不中断正在进行的真人对话，也不丢失执行期间新到达的用户消息。
     - `isolated_manager`：运行在隔离会话 `mgr-schedule:{provider_id}:{schedule_id}` 中，但**共享 Provider 隔离 Manager Workspace**（读取 `AGENTS.md`/`MEMORY.md`/`USER.md`）并注入完整 `[Agent Manager Mode]` 控制面，适合高频巡检以控制主会话上下文膨胀和 Token 成本（可选 `reset_session_each_run`，默认 `true`）。
   - **三类交付策略（`delivery_mode`）**：
     - `auto`（默认）：支持静默哨兵协议（响应为空或仅包含 `NO_ACTION` / `[NO_ACTION]` 时静默跳过 IM 发送，仅落盘 Run 审计记录并标记 `delivery_status = "silent_no_action"`）；有实质内容时以**飞书原生 `post` 富文本 Markdown 气泡**（其他渠道 `send_text`）自然交付，不再包裹机械代码框模板。
     - `always`：始终以原生气泡交付结果。
     - `silent`：仅静默执行并记录历史（适合纯后台整理或由管家按需显式调用 `bifrost im send` / `bifrost agent spawn`）。
   - 注入结构化 `[Bifrost Manager Scheduled Wakeup]` 上下文（包含 `schedule_id`、名称、计划时间 vs 实际触发时间、是否 misfire、运行计数/剩余次数、连续失败次数与静默协议说明）以及完整 `[Bifrost IM Outbound Context]` + `[Agent Manager Mode]`。
3. **安全性、稳定性、可靠性、性能与成本护栏**
   - **防 Worker 越权**：拒绝来自后台 Worker（`caller_session_key` 以 `mgr-worker:` 开头或位于活跃 Worker 表中）的创建/修改/删除/暂停/恢复/手动运行请求（HTTP 403）。
   - **工作区与路由锁定**：强制运行在 `ensure_manager_workspace` 隔离目录中；严格校验 `message_channel` 归属与目标有效性，绝不暴露任何 secret/token。
   - **Misfire 策略**：支持 `skip`（默认，离线重启后直接跳过过期窗口并推进至下一次未来触发，防止风暴）与 `coalesce_one`（宽限期内最多合并补发 1 次并标注 `misfired = true`；`Once` 任务默认允许合理宽限期内补发，超过宽限期跳过并停用）。
   - **自动熔断（Circuit Breaker）**：新增 `max_consecutive_failures`（`manager` 任务默认 `5`，`0` 表示关闭），达到阈值自动置 `enabled = false`、记录 `auto_paused_reason` 并发送一条清晰的一次性熔断通知；手动 `resume` 自动重置计数与熔断标记。
   - **生命周期与成本护栏**：支持 `max_runs`、`expires_at` 自动归档停用；对 `manager` / `agent` 任务施加最小触发间隔校验（默认 `60_000ms`，可通过 `BIFROST_SCHEDULE_MIN_INTERVAL_MS` 在测试环境覆盖）与单 Provider 活跃定时任务配额上限（默认 `30`，超限返回 HTTP 429）；支持任务级 `runner_id` / `model` / `reasoning_effort` / `timeout_ms` 覆写与全局并发信号量（默认并发上限 `2`）。
   - **零无效热重载**：`worker_runtime/im_gateway.rs` 的配置签名计算忽略运行态字段（`run_count`、`auto_paused_reason`、`last_run_id` 等），避免定时任务每次执行触发无关重载。
4. **控制面 API、CLI、提示词与 WebUI 闭环**
   - 控制面 API：`/api/im-gateway/manager/schedules*`（`GET/POST`、`POST /preview`、`GET/PATCH/DELETE /:id`、`POST /:id/{pause,resume,run}`），同时原有 `/api/im-gateway/schedules*` 无缝兼容 `manager` 与 `once`。
   - CLI：新增 `bifrost agent schedule <list|preview|add|get|update|pause|resume|run|logs|delete>`（支持 `--at` / `--in` / `--cron` / `--every`、全部策略参数与 `--json`），同步增强 `bifrost im schedule`。
   - 管家上下文：`render_manager_runtime_context` 注入当前 Provider 活跃及熔断定时任务摘要与可直接执行的 `bifrost agent schedule` 命令；更新 `DEFAULT_AGENTS_MD`、`agent_outbound_context.rs` 与 `skills/bifrost/references/im-agent-voice.md`。
   - WebUI：在 `AgentManagerPanel` 集成亮暗双主题 **Scheduled Tasks** 管理区（含 Preview 确认新建、编辑、一键触发、暂停/恢复、删除与运行历史抽屉），并确保 `ImGatewayTab` 兼容展示 `manager` 类型与 `once` 触发器。

### 必须不破坏

- 现有 Direct 模式 `script` 与 `agent` 定时任务、既有 `bifrost im schedule` 用法与单测、`test_im_gateway_prompt_passthrough.sh`、现有 Worker 派发与飞书进度卡锚点路由均保持 100% 兼容。
- 严格遵循安全与隔离边界：不触碰正式端口 `9900` 与 `~/.bifrost`，单文件不超过 1500 行，文档中不出现任何本地绝对路径。

---

## 核心架构与数据模型

### 1. 触发器与任务模型扩展

```rust
pub enum ScheduleTrigger {
    Cron { expr: String, timezone: String },
    Interval { every_ms: u64 },
    Once { run_at: u64 }, // Unix epoch millis
}

pub enum ScheduleTaskType {
    Script,
    Agent,
    Manager,
}

pub enum ManagerScheduleSessionMode {
    ManagerSession,  // 默认：唤醒对应通道的真实管家会话
    IsolatedManager, // 隔离会话但共享 Provider Manager Workspace
}

pub enum ManagerScheduleDeliveryMode {
    Auto,   // 默认：NO_ACTION 静默，有内容发原生 post 气泡
    Always, // 始终发送结果气泡
    Silent, // 仅记录运行历史，不主动发结果气泡
}

pub enum ScheduleMisfirePolicy {
    Skip,        // 默认：跳过离线错过的窗口，防止风暴
    CoalesceOne, // 宽限期内最多合并补发 1 次
}
```

`ScheduleManagerTask` 关键字段：
- `prompt: String` — 唤醒管家时下发的定时任务指令
- `parent_session_key: Option<String>` — 可选显式绑定的管家会话 key（省略时按 `provider_id` + `message_channel` 自动推导 canonical Manager session key）
- `session_mode: ManagerScheduleSessionMode` — `manager_session` / `isolated_manager`
- `reset_session_each_run: bool` — 仅 `isolated_manager` 生效，默认 `true`（避免高频巡检上下文无限膨胀）
- `delivery_mode: ManagerScheduleDeliveryMode` — `auto` / `always` / `silent`
- `runner_id: Option<String>` / `model: Option<String>` / `reasoning_effort: Option<String>` — 任务级成本/模型路由覆写
- `work_dir: Option<String>` — 默认目标项目目录提示（管家自身始终在 Provider 隔离工作区执行，此目录仅作为默认派发 Worker 目标）
- `preflight: Option<SchedulePreflightCheck>` — 可选零 Token 前置检查门控（`script_text` / `script_file` / `cwd` / `env` / `timeout_ms` / `max_output_bytes`，默认超时 60s）。在获取会话锁与唤醒任何外部 LLM Runner 之前直接由 OS 执行：
  - 退出码 `0` 且 `stdout.trim()` 为空或满足 `is_no_action_response` → 直接短路成功（`delivery_status = "preflight_no_change"`、`stdout_preview = "NO_ACTION (preflight skipped LLM)"`），0 Token、0 IM 消息、不增加 `consecutive_failures`；
  - 退出码 `0` 且输出非空非 `NO_ACTION` → 正常唤醒管家并将前置输出注入 `[Preflight Check Output]`；
  - 非 0 退出码或超时 → 不调用模型，记为失败/超时并计入 `consecutive_failures` 熔断计数。
- 纯 `Script` 定时任务与 `Manager` 定时任务同步支持 `delivery_mode` 的四种策略：`always`（`script` 默认向后兼容）、`auto`（`manager` 默认；空/`NO_ACTION` 静默且非空直发）、`on_failure_only`（成功时无论输出如何均静默，仅失败/超时告警）、`silent`（仅记录日志）。

`ImSchedule` 新增向后兼容字段（全部 `#[serde(default)]`）：
- `manager: Option<ScheduleManagerTask>`
- `misfire_policy: ScheduleMisfirePolicy`（`Once` 缺省按 `coalesce_one` + 24h 宽限期，其余默认 `skip`）
- `misfire_grace_ms: Option<u64>`（宽限窗口，默认 `3_600_000ms` = 1h，对 `Once` 默认 `86_400_000ms` = 24h）
- `max_runs: Option<u32>` / `expires_at: Option<u64>`
- `max_consecutive_failures: Option<u32>`（`manager` 任务默认 `5`，`0` 为禁用）
- `run_count: u64`、`last_run_id: Option<String>`、`auto_paused_reason: Option<String>`

### 2. 调度执行状态机与并发控制

```text
ImScheduler Loop (事件驱动 select: next_run_at / Notify)
  ├─ 扫描到期任务 (enabled && next_run_at <= now)
  ├─ 生命周期检查：若已超 expires_at 或 run_count >= max_runs -> 自动停用 (enabled=false, next_run_at=None)
  ├─ Misfire 判定：delta = now - scheduled_for_at
  │   ├─ delta <= grace_ms (或 <= 60s 常规抖动) -> 正常触发
  │   ├─ misfire_policy == Skip -> 推进 next_run_at 至未来，本次跳过（Once 则自动停用）
  │   └─ misfire_policy == CoalesceOne -> 宽限内合并补发 1 次 (misfired=true) 并推进 next_run_at
  ├─ 先持久化推进后的 next_run_at（Once 置 enabled=false, next_run_at=None），防止重启重复触发
  ├─ 单任务并发策略：SkipIfRunning / QueueOne / Forbid
  ├─ 全局定时任务并发信号量（默认 2，防止同一时刻多任务打爆 CPU/内存）
  └─ 执行：
      ├─ Script -> ImTaskExecutor
      ├─ Agent -> ExternalCliRuntime (保持既有逻辑不变)
      └─ Manager -> execute_manager_schedule_once:
           1) 确保 Provider 隔离工作区 ensure_manager_workspace
           2) 解析 session_key（manager_session 或 isolated_manager）
           3) 若 manager_session 正在服务真人对话 -> 礼貌等待至空闲（不中断真人轮次）
           4) 构造 [Bifrost IM Outbound Context] + [Agent Manager Mode] + [Bifrost Manager Scheduled Wakeup]
           5) 执行 ExternalCliRuntime（应用任务级 runner/model/effort/timeout 覆写）
           6) 持久化 session_state + 排空期间排队的新用户消息（若 manager_session）
           7) 评估 delivery_mode 与 NO_ACTION 哨兵 -> 发送原生飞书 post 气泡或静默记录
           8) 更新 run_count / consecutive_failures；若触发 max_runs 或自动熔断 -> 停用并发送一次性熔断告警
```

### 3. 安全与成本矩阵

| 维度 | 防护机制 | 默认阈值 / 策略 |
| --- | --- | --- |
| 防 Worker 越权 | 校验 `caller_session_key`（及 HTTP Header `X-Bifrost-Session-Key`）不得为 `mgr-worker:` 或活跃 Worker | HTTP 403 Forbidden |
| 防路由伪造 | 严格复用 `validate_schedule_destination` 校验 Provider 与 Target 归属 | 失败即拒绝 |
| 防工作区逃逸 | `manager` 任务固定在 `ensure_manager_workspace` 隔离目录中执行 | 忽略非法路径 |
| 防高频刷账单 | `manager`/`agent` 最小触发间隔护栏 + Cron 连续间隔校验 | `60_000ms`（1 分钟） |
| 防任务爆炸 | 每 Provider 活跃定时任务配额上限 | `30`（HTTP 429） |
| 防失败烧 Token | 连续失败自动熔断（Circuit Breaker）并发送一次性告警 | `5` 次自动暂停 |
| 防上下文膨胀 | 高频任务推荐 `isolated_manager` + `reset_session_each_run=true` + 轻量 `model`/`effort` | 可按任务覆写 |
| 防进程打爆 | 全局定时任务并发信号量 + 事件驱动唤醒（零忙等） | 默认并发上限 `2` |
| 防重复创建 | `idempotency_key` 幂等重放与冲突检测 | 409 Conflict / 幂等返回 |

---

## 模块布局

- `crates/bifrost-admin/src/im_gateway/types.rs`：扩展 `ScheduleTrigger::Once`、`ScheduleTaskType::Manager`、`ScheduleManagerTask`、`ScheduleMisfirePolicy` 与 `ImSchedule` / `ImTaskRun` 可选字段。
- `crates/bifrost-admin/src/im_gateway/scheduler.rs`：支持 `Once` 计算与预览、最小间隔校验、Misfire 判定与全局并发信号量。
- `crates/bifrost-admin/src/im_gateway/schedule_tools.rs`：规范化与安全护栏校验（最小间隔、配额、默认熔断值、`Once` 合法性）。
- `crates/bifrost-admin/src/handlers/im_gateway/manager/schedules.rs`（新模块）：
  - `/api/im-gateway/manager/schedules*` 全套 REST API 与防 Worker 越权校验；
  - `execute_manager_schedule_once`、`NO_ACTION` 静默哨兵解析、原生飞书 `post` 气泡交付与熔断告警发送；
  - `render_manager_schedules_context` 供 `render_manager_runtime_context` 注入活跃/熔断定时任务摘要。
- `crates/bifrost-admin/src/handlers/im_gateway/schedules.rs` & `service.rs` & `utils.rs`：接入 `ScheduleTaskType::Manager` 执行、Misfire/生命周期/自动熔断状态机与 `PATCH` 补丁字段。
- `crates/bifrost-admin/src/handlers/im_gateway/manager/mod.rs` & `manager_workspace.rs` & `agent_outbound_context.rs`：挂载 `/manager/schedules*` 路由、注入管家定时任务上下文与 `DEFAULT_AGENTS_MD` 指南。
- `crates/bifrost-admin/src/worker_runtime/im_gateway.rs`：配置签名忽略新增运行态字段。
- `crates/bifrost-cli/src/cli.rs` & `crates/bifrost-cli/src/commands/agent/schedule.rs`（新模块）& `crates/bifrost-cli/src/commands/im/schedule.rs`：新增 `bifrost agent schedule` 子命令群并增强 `bifrost im schedule`。
- `web/src/api/imGateway.ts`、`web/src/pages/Settings/tabs/imGateway/ManagerSchedulesSection.tsx`（新组件）、`AgentManagerPanel.tsx`、`ImGatewayTab.tsx`、`web/src/i18n/locales/{zh-CN,en}/imGateway.ts`：WebUI 定时任务总控与双主题支持。
- `skills/bifrost/references/im-agent-voice.md`：更新统一技能文档。

---

## 验证方案

1. **变更类型与路由**：Rust 后端/CLI 生产代码 + 前端 WebUI + Skill/文档混合变更。
2. **Rust 单元测试 + Coverage 90%**：覆盖 `Once`/`Cron`/`Interval` 触发与预览、Misfire (`skip`/`coalesce_one`)、自动熔断与恢复、`max_runs`/`expires_at`、最小间隔与配额护栏、Worker 越权拒绝、`NO_ACTION` 静默与 `post` 气泡交付、`manager_session` 与 `isolated_manager` 执行、`worker_runtime` 签名稳定性及 CLI 参数解析；通过 `make coverage-changed` 90% 门禁与 `cargo test --workspace --all-features`。
3. **前端验证**：`pnpm typecheck`、`pnpm lint`、Vitest（含 `ManagerSchedulesSection.test.tsx`）、`pnpm build`。
4. **E2E 测试**：`e2e-tests/tests/test_im_manager_schedules_e2e.sh`（带托盘与登录弹窗护栏，通过 `scripts/ci/check-e2e-launch-guard.sh`）覆盖完整 Manager Schedule API/CLI/定时触发/自动熔断/Worker 防越权闭环。
5. **真实场景测试（human_tests）**：编写 `human_tests/im-agent-manager-schedules.md` 并同步 `human_tests/readme.md`，立即在独立端口与独立数据目录逐条真实执行并核对亮暗双主题 WebUI。
6. **Review/Fix/Test 闭环**：至少两轮独立复核、修复与复测，推送创建 PR 并经 `.agents/skills/github-actions-pat/` fail-fast 看护远端 CI 至全绿。
