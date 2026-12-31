---
name: "bifrost-browser-use"
description: "用 Bifrost 直接操控本机 Chrome/Edge 浏览器（也支持已配对的远端设备）：查看与复用已登录标签页、提取网页正文与无障碍树（AX Tree）、截图、点击、填表、下拉选择、文件上传、等待网络响应、读取控制台/Cookie/Storage、导出 PDF 或执行 JS/CDP。无需启动 Bifrost 代理守护进程或 Relay，本机开箱即用。当用户要操作浏览器、打开/抓取网页、自动化表单、排查页面状态或复用已有登录态执行 Web 任务时优先使用。"
---

# Bifrost Browser Use（本机优先 + 远端统一）

Bifrost Browser Use 通过原生 Rust CDP 与本地扩展桥接直接操控 **本机 Chrome / Edge**，**无需启动 `bifrost start` 代理守护进程，也无需 Relay / 远端配对**；若已通过 Remote Invoke 配对其他设备，同一套 CLI 与 MCP 工具也可无缝控制远端浏览器。

## 快速开始与自检

优先使用顶层本机命令（默认直连本机，零前置依赖）或已注册的 `bifrost` MCP 工具：

```bash
# 1. 检查浏览器连通性、连接模式与已打开标签页（若本机已装 ChatGPT/Codex 扩展且未连接，将自动静默启用 codex_compat 并尝试建立桥接，不打断用户当前浏览器）
bifrost browser status

# 2. 若仍未连接，优先按 status 或 BROWSER_NOT_CONNECTED 错误中的 recommended_actions / next_steps 引导用户二选一安装插件，复用用户默认已登录浏览器
bifrost remote setup --install-extension     # 推荐方案 A：提取内置 MV3 扩展并在 chrome://extensions 或 edge://extensions 加载已解压目录
bifrost remote setup --enable-codex-compat   # 推荐方案 B：安装 ChatGPT/Codex 官方扩展后自动/手动启用 codex_compat 透明接管（与 Codex 共存）
bifrost browser launch                       # 兜底方案：优先复用已打开的用户浏览器或默认 profile（或带 --remote-debugging-port=9222 启动 Chrome/Edge）
bifrost browser launch --isolated-profile    # 仅在用户明确要求干净独立 profile 时使用（可选 --profile-dir <path>）

# 3. 为本机 Coding Agent 一键注册 MCP（默认精简 repl 模式）
bifrost install-mcp
```

> **未连接自动自愈与双方案引导原则**：调用 `browser_status`、`bifrost browser ...` 或 `automation_repl` 时，Bifrost 会先自动检测本机是否已安装 ChatGPT/Codex 扩展并静默启用 `codex_compat`（含备份、幂等与冷却防循环）；若仍返回 `connected: false` 或 `BROWSER_NOT_CONNECTED` 错误，请直接读取其中的 `recommended_actions` / `next_steps` 向用户展示两种推荐插件安装方式（A. Bifrost 自带扩展；B. ChatGPT/Codex 官方扩展）以及 `bifrost browser launch` / `--remote-debugging-port=9222` 兜底方案，避免盲目启动空白新浏览器覆盖用户已登录会话。

## 黄金最佳实践（必须遵守）

1. **锁屏可用且在无界面/IM/Worker 任务中统一走 Bifrost BUA**
   - BUA 底层走浏览器扩展桥接或原生 CDP，**即使宿主机处于锁屏状态（`screen_locked: true`）仍可直接操控已打开的 Chrome/Edge 标签页**。
   - 在 Codex 无界面会话、IM Gateway 或后台 Worker 中，统一使用 `mcp__bifrost`（`browser_status`/`automation_docs`/`automation_repl`）或 `bifrost browser` CLI，切勿切到 Codex 桌面端 `cua_repl`（`mcp__cua_repl__js`），避免泄漏 `::browser-complete{...}` 标记导致回合提前结束。
   - 若 `browser_status` 显示 `codex_compat_enabled: true` 但 `bridge_connected: false`，说明兼容桥接已配置但扩展尚未重连，先重载 Chrome/Edge 中的 ChatGPT/Codex 扩展或重新执行 `bifrost remote setup --enable-codex-compat` 重启残留旧原生宿主进程；若 `codex_backup_exists: true` 且 `codex_compat_enabled: false`，说明清单被 Codex 覆盖漂移，重新执行 `bifrost remote setup --enable-codex-compat` 即可恢复。
2. **先查 `tabs` 并优先复用已有已登录标签页**
   - 执行任何浏览器任务前，先运行 `bifrost browser tabs`（或在 REPL 中调用 `browser.tabs().tabs`）查看当前打开的页面。
   - 若目标站点已登录并打开，优先通过 `--tab-id` 直接复用或先 `claim-tab <tab_id>` 认领，避免盲目新开未登录浏览器或重复登录。
3. **多步交互与文件下载首选持久化 JS REPL（`bifrost repl` / MCP `automation_repl`）**
   - 需要连续执行“查标签 → `browser.waitForElement({ query })` → 点击/输入 → 等待响应 → 截图”或“设置下载目录 → 点击下载链接 → 等待下载完成（`browser.downloads({ download_dir, wait_ms })`）”时，优先使用 `bifrost repl --session <name> --code '...'` 或 MCP `automation_repl`，在单个长连接 CDP 会话内完成编排与 `try/catch` 重试，避免跨 CLI 短连接进程切换时浏览器重置 CDP 下载行为或丢失下载进度事件（`automation_repl` 还会按 `session_id` 自动记忆已绑定的远端 `device`）。
   - **关键返回值与语法约定**：`browser.tabs()` 返回 `{ endpoint, tabs: [...] }`（数组在 `.tabs`）；`browser.state({ include_snapshot: true })` 返回 `{ snapshot_id, ax_text, element_count, snapshot: { elements } }`（数组在 `.snapshot.elements`）；打开新标签使用 `browser.openTab(url)`（兼容别名 `browser.newTab(url)`）；返回值用末尾表达式，禁止顶层 `return`。
   - **Codex 扩展单条 CDP 10 秒超时上限**：在 `codex_extension` 模式下单条 `browser.eval` / `fetch` 超过约 10 秒会返回 `CDP_TIMEOUT`（桥接本身仍在线），长耗时查询请拆分为多个短步骤。
   - 随时按需查阅 API：`bifrost repl --docs browser` 或 MCP `automation_docs({ topic: "browser" })`。
4. **优先用结构化 AX 树与正文提取，减少盲目坐标点击**
   - 用 `bifrost browser state --interactive-only --query "<关键词>"` 定位 `element_index` 与 `snapshot_id`（过滤静态布局节点并保留原始 1-based 索引，操作时传 `--snapshot-id` 防 DOM 重排误点），或使用 `--selector "<css>"`（快路径穿透 Open Shadow DOM 与同源 iframe，未命中时自动通过 CDP 穿透 Closed Shadow DOM；AX 状态同时穿透跨进程 OOPIF iframe，自带可操作性与遮挡校验）。
   - 普通文本沿用默认输入。控件依赖键盘事件时才传 `--dispatch-key-events`（REPL/MCP 用 `dispatch_key_events: true`）。ASCII 按美式键位发送，Unicode 字符不模拟输入法组合。收到 `status: partial` 和 `pending_dialog` 时先处理弹窗并检查输入框，避免重输。
   - 需要放大局部细节时，先按需用 `--max-width` 限制预览大小，再用 `--region x,y,width,height` 裁剪。截图会返回 `screenshot_id` 与坐标映射元数据，按像素点击/悬停/拖拽/滚动时直接传 `--coordinate-space image`（可选 `--screenshot-id`），由引擎自动完成 `origin + pixel / scale` 以及 `--full-page` 滚动偏移换算（文档坐标也可传 `--coordinate-space document`）。若目标在视口外或页面已滚动，滚动到目标后重新定位。
   - 阅读文章/文档页优先用 `bifrost browser extract-content`（默认 Readability 正文提纯 + Markdown 表格），需要整页再加 `--full-page`。
5. **破坏性或不可逆操作必须先向用户确认**
   - 涉及提交支付/下单、删除数据、发布内容、发送消息/邮件、修改账号安全配置或清理 Cookie/Storage（`cookies --action clear`、`storage --action clear`）前，先说明目标页面与动作并征得用户确认。
   - `cookies --action clear` 必须传入 `--url`、`--domain` 或 `--name` 限定删除范围；仅当用户明确要求清空整个浏览器全部 Cookie 时才可传 `--all`（JSON: `"all": true`）。
6. **任务收尾及时释放标签页**
   - 认领过标签页（`claim-tab`）或临时新开标签页后，完成后调用 `bifrost browser release-tab <tab_id>`（或 `bifrost browser finalize-tabs`）归还控制权，不要误关用户日常标签页。

## 常用本机 CLI 命令

```bash
# 观察与只读诊断
bifrost browser status [--verbose]
bifrost browser tabs [--claimed-only]
bifrost browser state [--tab-id <id>] [--interactive-only] [--query <text>] [--include-screenshot] [--include-snapshot]
bifrost browser extract-content [--tab-id <id>] [--selector <css>] [--max-chars 8000] [--full-page] [--format markdown|text|both]
bifrost browser screenshot [--tab-id <id>] [--full-page] [--max-width 1920] [--region x,y,width,height] [--output page.png]  # 输出 PNG + image/viewport/logical/scale/origin/region 元数据；传 --output 时写文件并省略 stdout 中的 raw data_base64
bifrost browser console [--tab-id <id>] [--level error] [--clear]
bifrost browser history --scope tab|browser|all [--query <text>] [--limit 20]

# 标签页生命周期与导航
bifrost browser open-tab https://example.com
bifrost browser claim-tab <tab_id>
bifrost browser activate-tab <tab_id>
bifrost browser navigate https://example.com --tab-id <tab_id> --wait-until domcontentloaded
bifrost browser back --tab-id <tab_id>
bifrost browser forward --tab-id <tab_id>
bifrost browser reload --tab-id <tab_id> --ignore-cache
bifrost browser release-tab <tab_id>

# 交互、等待与高级能力
bifrost browser click --tab-id <tab_id> --element-index 12 [--snapshot-id <id>]   # 或 --selector "#submit" / --x 320 --y 240 --coordinate-space image [--screenshot-id <id>]
bifrost browser set-value --tab-id <tab_id> --selector "#q" --value "bifrost"
bifrost browser type-text "hello" --tab-id <tab_id> --selector "#q" [--dispatch-key-events]
bifrost browser select-option --tab-id <tab_id> --selector "#env" --value "prod"
bifrost browser upload-file --tab-id <tab_id> --selector "input[type=file]" --files ./demo.png
bifrost browser downloads --tab-id <tab_id> --download-dir ./downloads --wait-ms 5000  # 跨 CLI 进程会自动持久化并重放浏览器级下载目录；多步触发+监听下载完成推荐改用 `bifrost repl`
bifrost browser wait-for --tab-id <tab_id> --selector "#done" --timeout-ms 5000
bifrost browser wait-for-response --tab-id <tab_id> --url-pattern "/api/" --status 200 --include-body
bifrost browser handle-dialog --tab-id <tab_id> [--accept true|false | --dismiss] [--prompt-text "ok"]
bifrost browser print-pdf --tab-id <tab_id> --output ./page.pdf
bifrost browser eval "document.title" --tab-id <tab_id>
```

## 跨设备与 MCP 使用

- **MCP 统一入口**：注册一次 `bifrost mcp`（默认精简 8 工具 `repl` 模式，含 `list_devices`/`automation_repl`/`automation_docs`/`computer_status`/`browser_status`/`remote_file`/`remote_exec`/`remote_job`）后，先调用 `list_devices` 查看本机与已配对远端设备的在线态及 `scopes` 权限矩阵；所有工具统一传入 `device: "<设备名或前缀>"` 切换远端（服务端静默兼容旧 `target` 别名），`automation_repl` 同一 `session_id` 会自动复用已绑定的 `device`，传入 `device: "local"` 切回本机。
- **REPL 高阶用法**：`browser.waitForElement({ tab_id, query, timeout_ms: 3000 })`（及 `await browser.async.waitForElement(...)`）返回 `{ found, element, snapshot_id }`；`browser.click({ target: { element_index, snapshot_id } })` 与 `browser.drag({ from: { selector: '#a' }, to: { selector: '#b' } })` 支持结构化定位；`browser.selectOption({ selector: '#s', value: ['a', 'b'] })` 支持单值与数组多态；同 MCP 会话内还可用 `remote_file`（`read`/`write`/`list`/`scratch-dir`）、`remote_exec`（含 `detach: true`）与 `remote_job`（`list`/`status`/`logs`/`watch`）操作远端机器。
- **CLI 切换远端**：顶层命令统一支持 `bifrost browser --device <设备名或前缀> tabs`（别名 `--target` / `--client-id`），兼容 `bifrost remote --device <前缀> browser tabs`。
- **指定自定义 CDP 端点**：`bifrost browser --endpoint http://127.0.0.1:9222 tabs` 或在 MCP/REPL 参数中传 `endpoint`。


## Web 开发反幻觉 DevTools 命令（本机 / 远端可控 Chrome & Edge）

针对可控 Chromium 浏览器，以下只读诊断与环境模拟命令均携带显式 `capture_window` / `body_available` / `active_emulation` 元数据，避免把晚挂载空缓冲或浏览器回收响应体误判为空结果：

```bash
# 一键事实型页面体检（URL、文档状态、视口、Console 报错堆栈、失败请求、导航耗时、capture_window）
bifrost browser diagnose [--tab-id <id>] [--limit 10]

# 网络请求列表与详情（复用已开启的 Network 域，显式区分失败/缓存回收/真实空响应）
bifrost browser network [--tab-id <id>] [--failed-only] [--status 4xx|5xx|error|500] [--url-pattern "/api/"] [--resource-type fetch] [--limit 50]
bifrost browser network-detail <request_id> [--tab-id <id>] [--include-body true] [--max-bytes 32768]

# Console 增强（含 stack_frames、source、关键词与游标分页、capture_window）
bifrost browser console [--tab-id <id>] [--level error] [--query "TypeError"] [--limit 50] [--cursor 0]

# 真实计算样式、盒模型、滚动溢出与中心点遮挡检测（穿透 Shadow DOM / iframe，支持 --snapshot-id 守卫）
bifrost browser inspect-style --selector "#submit" [--properties display,color,z-index] [--tab-id <id>]

# 浏览器原生性能指标（Navigation Timing、已观测 Web Vitals、最慢/最大资源 Top N、DOM 节点数与堆内存；未观测指标返回 null）
bifrost browser perf [--tab-id <id>] [--top-n 10]

# 可逆环境模拟（每次回显 active_emulation，结束传 --reset 恢复）
bifrost browser emulate --network slow_3g --cpu-throttle 4 [--media print] [--reduced-motion reduce] [--tab-id <id>]
bifrost browser emulate --reset [--tab-id <id>]
```

- 在 `automation_repl` 中对应 `browser.diagnose()`、`browser.network(opts)`、`browser.networkDetail(requestId, opts)`、`browser.inspectStyle(opts)`、`browser.perf(opts)`、`browser.emulate(opts)`，以及代理开启时可用的 `devtools.*` 与 `traffic.*`。
- 面对不方便挂原生 CDP 或扩展的浏览器、桌面内嵌 WebView/Electron、远端测试机或移动端页面（如 Safari、Firefox、iOS/Android WebView）时，切换到代理全控 `bifrost devtools`（详见 `bifrost` 技能的 `references/devtools.md`）。
