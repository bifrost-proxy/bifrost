# Bifrost Agent-First Full CLI Suite & Unified `--device`

## 背景

在完成 `bifrost devtools` CLI（PR #733）后，全系统盘点显示 Bifrost 仍有多个已有完整 Admin API 的工具缺少或仅部分具备面向 Agent 的 CLI 能力，包括实时断点（`breakpoint`）、独立请求重放工作台（`replay`）、WebSocket/SSE 帧查看（`traffic frames`）、规则校验与匹配测试（`rule validate`/`test`/`share-env`）、脚本真实流量验证（`script run --traffic-id`）、隔离 Worker 与后台任务运维（`workers`）、告警中心（`notify`）、系统诊断（`diagnostics`）、移动设备信任探测（`ca trust-probe`/`mobile-devices`）以及服务端 Agent Skills 管理（`agent skills`）。同时大量存量命令缺少机器可读的 `--json` 输出，且全局 `--device` 传递策略需要与自动化命令统一。

## 用户目标验证清单

### 必须实现

- 提供 `bifrost breakpoint`（别名 `bp`）：`status`、`enable`、`disable`、`config`、`pending`、`wait`（超时退出码 `124`）、`resume`。
- 提供 `bifrost replay`（别名 `rp`）：`exec`、`import-curl`、`group`、`request`、`history`、`stats`。
- 扩展 `bifrost traffic frames <id>`：支持读取与过滤 WebSocket 帧与 SSE 事件及单帧详情。
- 扩展 `bifrost rule`：`validate`、`test <url>`、`share-env status|exit`，并为 `list`/`active`/`show` 补齐 `--json`（连同已有 `add`/`update`/`verify` 的 `--json`）。
- 扩展 `bifrost script`：`run` 支持 `--traffic-id` 与 `--input-file`，并为 `list`/`show`/`run` 补齐 `--json`。
- 提供 `bifrost workers`（含 `modes`、`start`/`stop`/`restart`、`jobs list|get|cancel|events|artifacts|artifact`）、`bifrost notify`（别名 `notifications`：`list`/`unread`/`client-trust`/`read`/`read-all`）与 `bifrost diagnostics`（别名 `diag`）。
- 扩展 `bifrost ca`（`trust-probe`、`mobile-devices`）与 `bifrost agent skills`（`list`/`get`/`add`/`update`/`delete`/`validate`/`test`）。
- 为存量高频查询命令（`value list|show`、`script list|show|run`、`metrics summary|apps|hosts|history`、`config performance|websocket|connections|memory`、`whitelist list|status|pending`、`sync status`）补齐 `--json` 机器可读输出。
- 顶层与新工具子命令统一提供 `--device <DEVICE>` 参数：自动化命令继续走现有 Remote Invoke 路由，Admin API 命令支持传入已保存的 Client target 名或 `http(s)://` 地址（直连地址支持 `BIFROST_ADMIN_TOKEN`）；同时在 `bifrost client` 中放行所有已走统一 Admin 路由的新命令（`breakpoint`/`replay`/`workers`/`notify`/`diagnostics`/`ca trust-probe|mobile-devices`/`agent skills`），未迁移远程路由的 `im` 与旧 `agent` 子命令保持 fail-closed。（Relay 二期远端同构留待后续 PR。）
- 移除 `bifrost devtools storage` 中自发默认的掩码脱敏限制，默认直接返回明文键值以提升 Agent 调试效率（保留 `--show-values` 兼容与显式 `--redact` 可选开关）。
- 同步更新 Skill 参考文档与安装校验测试、设计文档与 `human_tests/full-cli-suite.md`。

### 必须不破坏

- 所有既有 CLI 参数、别名、输出默认值、`bifrost browser`/`computer`/`repl`/`mcp` 的 `--device`/`--target`/`--client-id` 与 `cli_commands`/`cli_help`/`install_skill` 测试保持完全兼容。

### 必须真实验证

- 单元测试与 wiremock 覆盖全部新增与升级模块，通过 `make coverage-changed` 90% 门禁、`cargo fmt`、`cargo clippy -D warnings` 与 `preflight_checks.py`。
- 编写并逐条真实执行 `human_tests/full-cli-suite.md` 对临时运行的 Bifrost 代理实例验证全部新工具与 `--json` / `--device` 路径。
