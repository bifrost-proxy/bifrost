# 代理页面调试（`bifrost devtools` / `dt`）

`bifrost devtools` 通过代理层显式 `devtools://` 规则注入 `page_bridge`，适合排查经由 Bifrost 代理访问的任意 HTML 页面（包括 Safari、iOS/Android WebView、桌面内嵌页与隐私模式），并可直接关联 Bifrost Traffic DB 获取完整请求/响应体与重放能力。

## 标准排障流程

1. 发现在线页面：`bifrost devtools pages --format json`
2. 无在线页面时先自检：`bifrost devtools doctor --target-url https://example.com --format json`
3. 一键综合体检：`bifrost devtools diagnose --fresh --format json`
4. 按需钻取 DOM、Console、Network+Traffic、Storage 或执行 JS

## 页面寻址与公共选项

- 无需手工管理 `session_id`。仅 1 个在线页面时自动选中；多页时传入 `--page <id或前缀>`、`--tab <tab_id>`、`--url <子串>`、`--origin <host>`，或设置环境变量 `BIFROST_DEVTOOLS_PAGE` / `BIFROST_DEVTOOLS_TAB`。
- 页面刷新后可用 `--tab <tab_id>` 或旧 `--page`（服务端短期迁移表自动解析到新实例）。
- 所有命令支持 `--format text|json|json-pretty|ndjson`、`--fresh`（同步等待页面回传最新快照）与 `--timeout <时长>`（超时退出码 `124`）。
- 统一设备与远端直连：支持 `--device <设备或Client目标>`（本机默认或 `--device local`）以及 `bifrost client devtools ...`。

## 常用命令

- **状态与规则**：
  - `bifrost devtools status --format json`
  - `bifrost devtools rules list` / `rules check <url>` / `rules enable <pattern> [--rule devtools-cli] [--mode read|control] [--allowlist <regex>]` / `rules disable <pattern>`
- **DOM 与样式**（内置只读命令，不依赖 JS `eval`）：
  - `bifrost devtools dom tree [--selector #app] [--max-depth 4] [--max-nodes 120] [--include-text]`
  - `bifrost devtools dom query "<css>" [--text <串>] [--include-rect] [--limit 20]`
  - `bifrost devtools dom get <node_id|css> [--outer-html] [--max-chars 4000]`
  - `bifrost devtools dom html [--selector <css>] [--output page.html]`
  - `bifrost devtools dom styles <node_id|css> [--props color,display] [--all]`
  - `bifrost devtools dom highlight <node_id|css>` / `dom hide-highlight` / `dom inspect --wait`
- **Console 与 Runtime**：
  - `bifrost devtools console list [--level error,warn] [--since 5m] [--contains <串>] [--limit 50]`
  - `bifrost devtools console errors --since 5m --format json`
  - `bifrost devtools console tail --duration 30s`
  - `bifrost devtools eval "<js>" [--file script.js|--stdin] [--json] [--timeout 10s]`（支持 Promise，记入 `devtools audit`）
- **Network 与 Traffic 联查**：
  - `bifrost devtools network list [--status 4xx|5xx|failed] [--type fetch,xhr] [--only-mapped]`
  - `bifrost devtools network get <client_req_id|序号> --with-traffic --include-req-body --include-res-body --format json`
  - `bifrost devtools network tail [--status 5xx] [--with-traffic]`
  - `bifrost devtools network replay <client_req_id|序号> [--header Name:Value]`
- **Storage**（默认直接输出明文以方便 Agent 排障，需要脱敏时传 `--redact`，`--show-values` 保持兼容）：
  - `bifrost devtools storage list [--area all|cookies|local|session] [--redact]`
  - `bifrost devtools storage get --area local <key> [--redact]`
  - `bifrost devtools storage set --area local <key> <value>` / `storage delete --area local <key>`
- **等待、监听与 CDP**：
  - `bifrost devtools wait page|console|network|dom ... --timeout 30s --format json`（超时返回 `124`）
  - `bifrost devtools watch --events console,network,node_selected --duration 60s --format ndjson`
  - `bifrost devtools cdp list` / `cdp call <Method> --params '<json>'`
