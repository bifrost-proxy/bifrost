# Bifrost CLI Phase 2 — Relay 同构路由、`im`/`agent` 远程化与 PR #736 评审缺陷收口

## 背景

PR #736 交付了面向 Agent 的全套本机 CLI（`breakpoint`、`replay`、`traffic frames`、`rule validate/test/share-env`、`script run --traffic-id/--input-file`、`workers`、`notify`、`diagnostics`、`ca trust-probe/mobile-devices`、`agent skills`）以及统一 `--device` 入口与存量高频命令 `--json` 输出。

二期目标把本机与直连 Client 能力扩展到经由 Relay 的远端配对设备，完成 `im` 与 `agent` 全量命令向统一远程路由的迁移，并一并修复 PR #736 合入后留下的 7 条代码审查问题，以及补齐 `group`、`port`、`ca info` 的 `--json` 输出。

## 架构设计

### 1. Relay 同构转发通道（`admin.http` + 调用端本地 Loopback 桥）

- **接收端（`bifrost-admin`）**
  - 在 `remote_invoke::types::ALLOWED_COMMANDS` 中加入 `"admin.http"`，复用已有 `CommandKind::QueryReadonly` 通道与既有 E2E 加密帧协议，不要求 Relay 服务端变更或升级。
  - 新增 `remote_invoke/admin_http_proxy.rs`，定义 `AdminHttpProxyRequest` / `AdminHttpProxyResponse`，仅接受 `/_bifrost/api/...` 路径并拒绝控制字符与路径穿越，转发至目标机本机 `http://{admin_host}:{admin_port}{path}`。
  - 对普通响应执行有界字节读取（上限 8 MiB），对 `text/event-stream` SSE 响应执行有界流式采样（上限 1 MiB 或超时截断），避免长连接卡死调用方。
- **调用端（`bifrost-cli`）**
  - 新增 `commands/relay_admin_bridge.rs` 与 `remote::RelayAdminSession`，在 `--device <已配对设备>` 命中本地已保存的 Remote Invoke 配对连接时，启动一次性本地环回 HTTP 桥（`127.0.0.1:0`），复用单个已验证的 Relay grant 会话，把全部 CLI 发往 `/_bifrost/api/...` 的请求透明转换成加密 `admin.http` 远端调用。
  - 若命令尝试发起 WebSocket 升级（如 `devtools watch` / `cdp call`），桥直接返回 HTTP `501` 与明确 JSON 提示，引导改用轮询类 HTTP 子命令。
  - 统一 `--device` 优先级顺序为：`""` / `"local"`（本机） -> 已保存 Client 目标 -> 已配对 Remote Invoke 设备（走 Relay Loopback 桥） -> 显式 URL（复用 `select_target` 传输策略校验并透传 `BIFROST_ADMIN_TOKEN`）。

### 2. `im` 与 `agent` 统一远程路由迁移

- 在 `commands/client.rs` 提供 `api_url_with_host(host, port, path)`，将 `im.rs`、`im/message_ops.rs`、`agent.rs`、`agent_manager.rs`、`agent_schedule.rs` 全部迁移至 `api_url_with_host` 与 `client::authenticated_request`。
- 在 `validate_client_command` 中放行 `Commands::Im` 与 `Commands::Agent`（内部 stdio worker `AgentCommands::ExternalRunnerWorker` 保持本地独占）。

### 3. PR #736 评审缺陷收口与长尾 `--json` 补齐

- 非本机 `--device` 调用在分发前先执行 `validate_client_command`，确保 `stop`/`start`/`restart`/`system-proxy`/`vpn` 等仅限本机的命令 fail-closed。
- `--device` 显式 URL 严格透传 `select_target` 的明文 HTTP 策略结果，避免静默绕过既有传输校验。
- `agent skills test --input` 正确包裹 `{"inputs": ...}` 以匹配服务端 `TestSkillRequest`。
- `rule test` 完整拉取启用与禁用规则、构建引用目录并展开 `@ref` 后再做路由模拟。
- `traffic frames --frame-id` 与列表模式对 `full_payload`、`raw_full_payload` 与嵌套 `frame` 预览字段统一实施 `--max-bytes` 截断。
- `replay exec` / `replay request run` 支持 `text/event-stream` SSE 有界消费，以及 `x-www-form-urlencoded` / `form-data` 保存请求体的准确序列化。
- 修正 `human_tests/full-cli-suite.md` 中的绝对临时目录示例，改为 `<TMP_DIR>` 占位符。
- 补齐 `group list|show`、`group rule list|show`、`port list|show|active`、`ca info` 的 `--json` 输出。

## 用户目标验证清单

- **必须实现** Relay `admin.http` 接收端转发 + 调用端本地环回桥 + 统一 `--device` 解析、`im`/`agent` 远程化、PR #736 全部 7 条评审问题修复、`group`/`port`/`ca info` `--json` 输出。
- **必须不破坏** 既有自动化 `--device` 路由、`bifrost client` 全部 E2E、既有 `remote` 命令与全部单元测试。
- **必须真实验证** `bifrost-admin` 与 `bifrost-cli` 单元测试及 wiremock 覆盖、`make coverage-changed` 90% 门禁、`preflight_checks.py`、`cargo fmt`、`cargo clippy -D warnings`、`human_tests/cli-phase2-relay-and-hardening.md` 真实代理执行与远端 GitHub Actions CI 全绿。
