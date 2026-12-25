# Agent Manager 定时唤醒任务（Manager Scheduled Tasks）真实场景测试

## 功能模块说明

验证 Bifrost Agent Manager 模式的定时任务创建、预览、周期/一次性唤醒、双会话上下文模式（`manager_session` / `isolated_manager`）、静默降噪协议（`NO_ACTION`）、飞书原生 `post` 气泡交付、Misfire 防风暴策略、连续失败自动熔断（Circuit Breaker）、最小间隔与配额护栏、后台 Worker 防越权边界、CLI (`bifrost agent schedule`) 与 WebUI 亮暗双主题总控体验。

---

## 前置条件

1. 使用独立端口（禁止 `9900`）与临时数据目录启动本地编译产物，携带强制双护栏：
   ```bash
   export BIFROST_DISABLE_TRAY=1
   export BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT=1
   export BIFROST_E2E_ALLOW_FEISHU_LOOPBACK_BASE_URL=1
   BIFROST_DATA_DIR=./.bifrost-sched-human ./target/debug/bifrost start \
     --host 127.0.0.1 -p <PORT> --unsafe-ssl --skip-cert-check --no-system-proxy --no-tray
   ```
2. 启动本地 loopback 假飞书 OpenAPI 服务并配置一个 `mode = manager` 的 Feishu Provider 与 Mock External Runner。

---

## 测试用例列表

### TC-MS-01：CLI 预览与幂等创建 Cron 管家定时任务
- **操作步骤**：
  1. 执行 `./target/debug/bifrost -H 127.0.0.1 -p <PORT> agent schedule preview "Morning Digest" --provider feishu-human --cron "0 9 * * 1-5" --timezone "Asia/Shanghai" --prompt "Summarize morning status" --session-mode manager_session --delivery auto --effort low --max-failures 2 --idempotency-key "human-cron-1" --json`。
  2. 使用完全相同参数执行 `agent schedule add`，再重复执行一次相同 `add`，最后修改名称但复用同一 `--idempotency-key` 再执行一次。
- **预期结果**：
  - `preview` 返回 `task_type = "manager"` 且 `upcoming_run_times` 包含 3 个递增的未来时间戳。
  - 首次 `add` 创建成功；第二次相同 `add` 返回 `idempotentReplay: true` 且 `id` 相同；第三次参数冲突返回 HTTP 409。

### TC-MS-02：管家立即唤醒与飞书原生 `post` 气泡交付
- **操作步骤**：
  1. 执行 `./target/debug/bifrost -H 127.0.0.1 -p <PORT> agent schedule run <SCHED_ID> --json`。
  2. 检查假飞书服务端收到的请求日志。
- **预期结果**：
  - 返回 `run.status = "success"` 且 `run.delivery_status = "delivered"`。
  - 假飞书收到 `msg_type = "post"` 的原生富文本 Markdown 气泡，不包含旧版 `**Schedule ... executed**` 机械模板。

### TC-MS-03：一次性任务（`Once`）+ 隔离工作区 + `NO_ACTION` 静默协议与自动停用
- **操作步骤**：
  1. 执行 `./target/debug/bifrost -H 127.0.0.1 -p <PORT> agent schedule add "One-shot Probe" --provider feishu-human --in 30m --prompt "SILENT_PROBE" --session-mode isolated_manager --delivery auto --json`。
  2. 记录假飞书请求数后执行 `agent schedule run <ONCE_ID> --json`，随后执行 `agent schedule get <ONCE_ID> --json`。
- **预期结果**：
  - `run.delivery_status = "silent_no_action"`，假飞书请求数零增长（静默不打扰）。
  - `get` 显示该一次性任务自动置为 `enabled = false`、`next_run_at = null`、`run_count = 1`。

### TC-MS-04：后台 Worker 防越权安全护栏（HTTP 403）
- **操作步骤**：
  1. 携带 Header `X-Bifrost-Session-Key: mgr-worker:feishu-human:wt_rogue` 向 `POST /_bifrost/api/im-gateway/manager/schedules` 发起创建请求。
- **预期结果**：
  - 返回 HTTP `403 Forbidden`，错误信息明确指出后台 Worker 禁止创建或修改 Manager 定时任务。

### TC-MS-05：最小间隔护栏与连续失败自动熔断（Circuit Breaker）及一键恢复
- **操作步骤**：
  1. 尝试通过 `agent schedule preview` 创建一个 `--every 5s` 的 Manager 定时任务。
  2. 将 TC-MS-01 任务更新为失败指令（`FORCE_FAIL`），连续执行 2 次 `agent schedule run <SCHED_ID>`。
  3. 执行 `agent schedule get <SCHED_ID> --json`，随后执行 `agent schedule resume <SCHED_ID> --json`。
- **预期结果**：
  - `--every 5s` 返回 HTTP 400 并提示低于最小间隔（`60000ms`）。
  - 连续失败 2 次后任务自动熔断停用（`enabled = false`、`auto_paused_reason` 非空）并向假飞书发送一次性熔断告警。
  - 执行 `resume` 后 `enabled = true`、`consecutive_failures = 0`、`auto_paused_reason = null`。

### TC-MS-06：WebUI Agent Manager 总控面板定时任务视图与亮暗双主题校验
- **操作步骤**：
  1. 访问 `http://127.0.0.1:<PORT>/_bifrost/` 确认前端资源正常加载，校验 `/_bifrost/api/im-gateway/manager/schedules` 返回结构与前端契约一致。
  2. 验证 `ManagerSchedulesSection` 在亮色与暗色 Ant Design 主题算法下均无硬编码色值且正确渲染定时任务列表、熔断徽标、新建弹窗与运行历史抽屉。
- **预期结果**：
  - 静态资源与 API 响应 200 OK；组件在亮暗双主题下渲染完整、无报错。

### TC-MS-07：暂停、历史日志查询与删除清理
- **操作步骤**：
  1. 依次执行 `agent schedule pause <SCHED_ID>`、`agent schedule logs <SCHED_ID> --json`、`agent schedule list --provider feishu-human --json` 与 `agent schedule delete <SCHED_ID>`。
- **预期结果**：
  - 暂停后 `enabled = false`；`logs` 返回完整运行审计列表；`delete` 后任务从列表移除。

---

## 清理步骤

1. 停止本次测试派生的临时 Bifrost 与假飞书进程（仅按记录的 PID 终止，禁止全局 `pkill`）。
2. 删除临时目录 `./.bifrost-sched-human`。
