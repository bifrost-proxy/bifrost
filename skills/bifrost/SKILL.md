---
name: "bifrost"
description: "用 Bifrost CLI 管理本机代理、TLS、规则脚本、VPN 监听与路由策略、抓包重放、飞书/微信 IM Gateway、Agent，通过 Client 直连远端 Admin API，以及经 Relay 远程操作设备（Shell/文件/大文件传输/桌面 Computer Use/浏览器 Browser Use/持久化 JS REPL/MCP）。"
---

# Bifrost

## 执行前核对

- 本机服务先运行 `bifrost status --format json` 核对实例、端口与数据目录；用 `bifrost --version` 与 `<子命令> --help` 确认当前版本语法。
- 先选对模式：本机直调 `bifrost <命令>`；已知 IP/域名管理远端 Admin API 用 `bifrost client`；经 Relay 远程操作设备用 `bifrost remote`（Client 与 Remote Invoke 不共享目标或凭据，失败不得自动互切）。
- 优先使用 CLI，不直接修改数据目录文件；分享结果前移除凭据、Cookie 与令牌，绝不回显私钥。
- 按当前任务只读取下表对应的参考文档，不要一次加载无关模块。

## 按需路由表

| 参考文档 | 适用场景 |
| --- | --- |
| [references/proxy-and-rules.md](references/proxy-and-rules.md) | 本机代理启动、Client 直连 Admin API、TLS/CA/VPN、规则/组规则/变量/脚本、`port bind`、`policy` 路由策略、白名单、同步与升级 |
| [references/traffic-and-replay.md](references/traffic-and-replay.md) | `traffic list/get/export/replay/auth-status`、`search`、`capture wait`、超高性能模式与脱敏 |
| [references/devtools.md](references/devtools.md) | 代理页面调试 `bifrost devtools`（`dt`）：`pages`/`doctor`/`diagnose`/`rules`、`dom tree/query/styles/inspect`、`console`/`eval`/`audit`、`network --with-traffic`/`replay`、`storage`（默认明文，可选 `--redact`）、`wait`/`watch`/`cdp` |
| [references/debugging-and-ops.md](references/debugging-and-ops.md) | Agent 优先全套调试与运维 CLI：`breakpoint`（`bp`）、`replay`（`rp`）、`traffic frames`、`rule validate/test/share-env`、`script run --traffic-id`、`workers`、`notify`、`diagnostics`、`ca trust-probe/mobile-devices`、`agent skills`、统一 `--device` 与 `--json` |
| [references/im-agent.md](references/im-agent.md) | 飞书/微信 IM Gateway（`im provider/scopes/target/route/send/recall/edit/reaction/read/history/pin/chat/media/forward/schedule`）、`agent run/guide` |
| [references/remote-invoke.md](references/remote-invoke.md) | 经 Relay 远端配对连接（`remote conn`）、`--device` 路由、`remote exec`/`run`/`job`、`remote file`（读写/编辑/补丁/暂存目录/上传下载）、MCP `remote_file`/`remote_exec`/`remote_job`、`remote traffic`/`search`、`remote keep-awake` |
| [references/remote-automation.md](references/remote-automation.md) | 本机优先与远端桌面/浏览器自动化：顶层直连 `bifrost browser`/`computer`/`repl`/`mcp`/`install-mcp`（默认精简 8 工具 MCP、统一 `--device` 路由、零代理/零 Relay 依赖，另有专用技能 `bifrost-browser-use` / `bifrost-computer-use`），以及 `remote doctor`/`setup`、`remote repl`、`remote mcp`、`remote computer`（CUA）与 `remote browser`（BUA） |
