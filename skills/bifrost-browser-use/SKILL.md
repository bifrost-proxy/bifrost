---
name: "bifrost-browser-use"
description: "用 Bifrost 直接操控本机 Chrome/Edge 浏览器（也支持已配对的远端设备）：查看与复用已登录标签页、提取网页正文与无障碍树（AX Tree）、截图、点击、填表、下拉选择、文件上传、等待网络响应、读取控制台/Cookie/Storage、导出 PDF 或执行 JS/CDP。无需启动 Bifrost 代理守护进程或 Relay，本机开箱即用。当用户要操作浏览器、打开/抓取网页、自动化表单、排查页面状态或复用已有登录态执行 Web 任务时优先使用。"
---

# Bifrost Browser Use（本机优先 + 远端统一）

Bifrost Browser Use 通过原生 Rust CDP 与本地扩展桥接直接操控 **本机 Chrome / Edge**，**无需启动 `bifrost start` 代理守护进程，也无需 Relay / 远端配对**；若已通过 Remote Invoke 配对其他设备，同一套 CLI 与 MCP 工具也可无缝控制远端浏览器。

## 快速开始与自检

优先使用顶层本机命令（默认直连本机，零前置依赖）或已注册的 `bifrost` MCP 工具：

```bash
# 1. 检查浏览器连通性、连接模式与已打开标签页
bifrost browser status

# 2. 若未连接，优先复用已安装的 Codex 扩展桥接或安装 Bifrost 本地扩展，或拉起托管浏览器
bifrost remote setup --enable-codex-compat   # 已有 Codex 扩展时推荐（零新插件、与 Codex 共存）
bifrost remote setup --install-extension     # 提取内置 MV3 扩展并注册 Native Messaging Host
bifrost browser launch                       # 启动持久化托管浏览器（默认 CDP 端口 9222）

# 3. 为本机 Coding Agent 一键注册 MCP（默认精简 repl 模式）
bifrost install-mcp
```

## 黄金最佳实践（必须遵守）

1. **先查 `tabs` 并优先复用已有已登录标签页**
   - 执行任何浏览器任务前，先运行 `bifrost browser tabs`（或在 REPL 中调用 `browser.tabs()`）查看当前打开的页面。
   - 若目标站点已登录并打开，优先通过 `--tab-id` 直接复用或先 `claim-tab <tab_id>` 认领，避免盲目新开未登录浏览器或重复登录。
2. **多步交互与文件下载首选持久化 JS REPL（`bifrost repl` / MCP `automation_repl`）**
   - 需要连续执行“查标签 → 读状态 → 点击/输入 → 等待响应 → 截图”或“设置下载目录 → 点击下载链接 → 等待下载完成（`browser.downloads({ download_dir, wait_ms })`）”时，优先使用 `bifrost repl --session <name> --code '...'` 或 MCP `automation_repl`，在单个长连接 CDP 会话内完成编排与 `try/catch` 重试，避免跨 CLI 短连接进程切换时浏览器重置 CDP 下载行为或丢失下载进度事件。
   - 随时按需查阅 API：`bifrost repl --docs browser` 或 MCP `automation_docs({ topic: "browser" })`。
3. **优先用结构化 AX 树与正文提取，减少盲目坐标点击**
   - 用 `bifrost browser state --query "<关键词>"` 定位 `element_index`，或使用 `--selector "<css>"`（快路径穿透 Open Shadow DOM 与同源 iframe，未命中时自动通过 CDP 穿透 Closed Shadow DOM；AX 状态同时穿透跨进程 OOPIF iframe，自带可操作性与遮挡校验）。
   - 遇到只监听 `keydown`/`keyup` 的网页终端（如 xterm）、Canvas 编辑器或键盘触发自动补全控件时，在 `type-text` 传入 `--dispatch-key-events`（REPL/MCP 传 `dispatch_key_events: true`）逐字符派发真实键事件。
   - **高分屏微目标两阶段定位**：在 Retina/高分屏网页中需要视觉定位极小目标时，先用 `screenshot --max-width 1920`（REPL/MCP 传 `max_width: 1920`）粗定位并读取 `image_width`/`image_height`/`viewport_width`/`viewport_height`/`scale_x`/`scale_y`，再用 `--region x,y,width,height`（或 `region`/`clip`）做 1:1 精裁剪，按 `origin_x + ix / scale_x`、`origin_y + iy / scale_y` 换算回 CSS 视口坐标后点击。
   - 阅读文章/文档页优先用 `bifrost browser extract-content`（默认 Readability 正文提纯 + Markdown 表格），需要整页再加 `--full-page`。
4. **破坏性或不可逆操作必须先向用户确认**
   - 涉及提交支付/下单、删除数据、发布内容、发送消息/邮件、修改账号安全配置或清理 Cookie/Storage（`cookies --action clear`、`storage --action clear`）前，先说明目标页面与动作并征得用户确认。
   - `cookies --action clear` 必须传入 `--url`、`--domain` 或 `--name` 限定删除范围；仅当用户明确要求清空整个浏览器全部 Cookie 时才可传 `--all`（JSON: `"all": true`）。
5. **任务收尾及时释放标签页**
   - 认领过标签页（`claim-tab`）或临时新开标签页后，完成后调用 `bifrost browser release-tab <tab_id>`（或 `bifrost browser finalize-tabs`）归还控制权，不要误关用户日常标签页。

## 常用本机 CLI 命令

```bash
# 观察与只读诊断
bifrost browser status [--verbose]
bifrost browser tabs [--claimed-only]
bifrost browser state [--tab-id <id>] [--query <text>] [--include-screenshot] [--include-snapshot]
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
bifrost browser click --tab-id <tab_id> --element-index 12   # 或 --selector "#submit" [--force]
bifrost browser set-value --tab-id <tab_id> --selector "#q" --value "bifrost"
bifrost browser type-text "hello" --tab-id <tab_id> --selector "#q" [--dispatch-key-events]
bifrost browser select-option --tab-id <tab_id> --selector "#env" --value "prod"
bifrost browser upload-file --tab-id <tab_id> --selector "input[type=file]" --files ./demo.png
bifrost browser downloads --tab-id <tab_id> --download-dir ./downloads --wait-ms 5000  # 跨 CLI 进程会自动持久化并重放浏览器级下载目录；多步触发+监听下载完成推荐改用 `bifrost repl`
bifrost browser wait-for --tab-id <tab_id> --selector "#done" --timeout-ms 5000
bifrost browser wait-for-response --tab-id <tab_id> --url-pattern "/api/" --status 200 --include-body
bifrost browser handle-dialog --tab-id <tab_id> [--dismiss] [--prompt-text "ok"]
bifrost browser print-pdf --tab-id <tab_id> --output ./page.pdf
bifrost browser eval "document.title" --tab-id <tab_id>
```

## 跨设备与 MCP 使用

- **MCP 统一入口**：注册一次 `bifrost mcp --mode repl` 后，先调用 `list_devices` 查看本机浏览器就绪态与已配对的在线远端设备；所有工具默认操作本机，传入 `device: "<设备名或前缀>"`（或 `target`）即可无缝切换至远端设备，传入 `device: "local"` 强制切回本机。
- **CLI 切换远端**：顶层命令传 `bifrost browser --target <设备名或前缀> tabs` 或继续使用 `bifrost remote --client-id <前缀> browser tabs`。
- **指定自定义 CDP 端点**：`bifrost browser --endpoint http://127.0.0.1:9222 tabs` 或在 MCP/REPL 参数中传 `endpoint`。
