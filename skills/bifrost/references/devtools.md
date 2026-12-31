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


## 适用场景（非 CDP 浏览器 / WebView / 远端环境）与防幻觉契约

- **定位与全控模型**：`devtools://` 仿照 CDP 协议实现全量控制（DOM、样式、Console、Network、Storage、JS 求值与刷新），不局限于移动端——只要目标环境不方便挂原生 CDP 或浏览器扩展（如桌面 Safari/Firefox、内嵌 WebView/Electron、远端测试机/虚拟机、iOS Safari/WKWebView、Android WebView），均可直接通过代理开启。不设只读锁死边界，保证页面加载后随时可控可刷新。
- **桥接通道与降级**：HTTPS 页面通过同源 `wss://<location.host>/_bifrost/api/devtools/bridge/<page_id>/ws` 通信，HTTP 页面依次尝试 `ws://bifrost.local` 与同源 `ws://<location.host>`；若 WebSocket 被环境阻断，自动降级为同源 HTTP POST `/poll` 与上报，并支持 `pageshow` BFCache 恢复和鼠标/触屏元素拾取。
- **采集窗口（`capture_window`）**：`diagnose` 与 `snapshot` 均返回 `recording_since_ms`、`dom_version`、`console_evicted_count`、`network_evicted_count` 与 `bridge_transport`，先核对采集窗口再判断是否存在报错。
- **跨域 Traffic 关联置信度**：同源带 `client_req_id` 的请求返回 `match_confidence: "exact"`；跨域请求无法注入自定义头时，`network get --with-traffic` 会查询 `/_bifrost/api/devtools/network/traffic-candidates` 并返回 `match_confidence: "candidate"` 与 `traffic_candidates` 候选列表，需二次核对后再下结论。
- **与 `automation_repl` 联动**：在 MCP `automation_repl` 中也可直接调用 `devtools.pages()`、`devtools.diagnose(pageId)`、`devtools.console(pageId)`、`devtools.network(pageId)`、`devtools.inspectStyle(pageId, { selector })` 及 `traffic.list()` / `traffic.get(id)` / `traffic.matchCandidates({ url, method })`（未启动代理时返回 `PROXY_NOT_RUNNING`）。
