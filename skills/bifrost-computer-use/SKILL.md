---
name: "bifrost-computer-use"
description: "用 Bifrost 直接操控本机桌面应用与 GUI（macOS 原生 Accessibility 无障碍树 + ScreenCaptureKit 截图 + 键鼠/窗口/剪贴板，也支持已配对的远端设备）：列出应用与窗口、读取 AX 树与文档正文、多屏截图、激活/启动应用、点击、设值、快捷键、滚动、分段拖拽、保留原剪贴板的粘贴与批处理。无需启动 Bifrost 代理守护进程或 Relay，本机开箱即用。当用户要操作本机桌面软件、窗口布局、系统对话框、原生 App GUI 或远程电脑桌面时优先使用。"
---

# Bifrost Computer Use（本机优先 + 远端统一）

Bifrost Computer Use 直接操控 **本机桌面应用与 GUI**（macOS 原生 `AXUIElement` / `CGEvent` / ScreenCapture），**无需启动 `bifrost start` 代理守护进程，也无需 Relay / 远端配对**；若已通过 Remote Invoke 配对其他设备，同一套 CLI 与 MCP 工具也可无缝控制远端桌面。

> 网页操作优先使用 `bifrost-browser-use`（CDP 精度更高、不抢焦点）；原生桌面软件、系统文件选择器、权限弹窗或跨应用桌面编排使用本技能。

## 快速开始与权限自愈

```bash
# 1. 检查系统权限（辅助功能 Accessibility、屏幕录制 Screen Recording）与运行载体
bifrost computer status
bifrost remote doctor

# 2. 若权限缺失，安装独立签名 TCC 载体 Bifrost Computer Use.app 并打开系统隐私设置
bifrost remote setup --install-helper --launch-helper --open

# 3. 为本机 Coding Agent 一键注册 MCP（默认精简 repl 模式）
bifrost install-mcp
```

## 黄金最佳实践（必须遵守）

1. **先观察状态与窗口，再执行控制动作**
   - 先调用 `bifrost computer status`、`bifrost computer apps` 与 `bifrost computer windows` 确认权限就绪与目标应用/窗口 ID，再读取 `state` 或截图。
2. **多步桌面编排首选持久化 JS REPL（`bifrost repl` / MCP `automation_repl`）**
   - 多步 GUI 流程（激活应用 → `computer.waitForElement({ app, query })` 等待控件 → 带 `snapshot_id` 点击/设值 → `emitImage(computer.screenshot())` 校验）优先用 `bifrost repl --session <name> --code '...'` 或 MCP `automation_repl`，减少往返延迟并保留会话状态（`automation_repl` 还会按 `session_id` 自动记忆已绑定的远端 `device`）。
   - 随时按需查阅 API：`bifrost repl --docs computer` 或 MCP `automation_docs({ topic: "computer" })`。
3. **优先使用 AX `element_index` 与原生动作，其次才是坐标**
   - 优先通过 `state --app <App> --interactive-only --query "<词>"` 获取 `element_index` 与 `snapshot_id`（`--interactive-only` 过滤静态布局噪点并保留原始 1-based 索引），在 `click --element-index --snapshot-id`、`set-value`、`perform-action`、`select-text` 中携带 `snapshot_id` 防止界面重排后误点（若过期会返回可重试 `STALE_SNAPSHOT`）。
   - 若必须依据截图中的像素位置点击/拖拽，务必传 `--coordinate-space image`（或 `coordinate_space: "image"`），由引擎结合 `scale_x`/`scale_y` 与 `origin_x`/`origin_y` 自动换算为逻辑坐标。
   - 全屏预览看不清细节时，用 `--region x,y,width,height`（REPL/MCP 用 `region: { x, y, width, height }`）指定全局逻辑矩形。引擎从已遮盖敏感窗口的原图裁剪，再按输出限制缩放。点击时使用最新截图的比例和原点，缩略图与裁剪图的比例可能不同。
4. **破坏性或高影响操作必须先向用户确认**
   - 发送消息/邮件、删除文件、关闭未保存文档、执行付款/系统级设置变更前，必须先向用户确认。
   - 内置安全护栏：默认屏蔽敏感应用（Keychain Access / 1Password / Passwords，含分屏遮挡保护）、拦截高危快捷键（如 `Cmd+Q`）、支持物理 `Esc` 键随时急停；误触发急停后可用 `bifrost computer abort --reset` 恢复。
5. **需要用户粘贴富文本时优先用 `paste` 保护原剪贴板**
   - `bifrost computer paste "<text>" --app <App>` 会在粘贴后自动恢复用户原有剪贴板内容，避免污染工作流。

## 常用本机 CLI 命令

```bash
# 观察与诊断
bifrost computer status [--verbose]
bifrost computer apps [--include-installed]
bifrost computer windows [--app <App>]
bifrost computer state --app <App> [--interactive-only] [--query <text>] [--max-depth 6] [--include-screenshot] [--include-snapshot] [--include-document-text]
bifrost computer screenshot [--app <App> | --window-id <id> | --display-index 1 | --all-displays] [--max-width 1920] [--region x,y,width,height] [--format jpeg|png] [--output shot.jpg]
# 注：--display-index 为 1-based（主屏为 1，详见 `bifrost computer status`）；默认格式为 image/jpeg，传 `--output *.png` 或 `--format png` 输出 PNG；指定 `--output` 时自动写文件并省略 stdout 中的 raw `data_base64`。
bifrost computer clipboard-get

# 应用、窗口与元素交互
bifrost computer activate <App或BundleID>
bifrost computer launch-app <App或BundleID>
bifrost computer window-manage --app <App> --focus [--x 100 --y 100 --width 1200 --height 800] [--action minimize|fullscreen|close]
bifrost computer click --element-index 4 [--snapshot-id <id>] [--prefer-ax true|false] [--app <App>] [--modifiers Super]
bifrost computer click --x 320 --y 240 --coordinate-space image
bifrost computer set-value --element-index 5 --value "hello" --app <App>
bifrost computer perform-action --element-index 4 --action AXPress --app <App>
bifrost computer type-text "hello" [--app <App>]
bifrost computer press-key "Super+c" [--app <App>]
bifrost computer paste "hello" [--html "<b>hello</b>"] [--app <App>]
bifrost computer scroll --app <App> --direction down --unit page --pages 1 --coordinate-space logical
bifrost computer drag-start --x 200 --y 200 && bifrost computer drag-move --x 300 --y 240 && bifrost computer drag-end --x 400 --y 280

# 审批与急停治理
bifrost computer approve-app <App> --mode session|always
bifrost computer deny-app <App>
bifrost computer abort [--reset] [--reason "<说明>"]
```

## 跨设备与 MCP 使用

- **MCP 统一入口**：注册一次 `bifrost mcp`（默认精简 8 工具 `repl` 模式，含 `list_devices`/`automation_repl`/`automation_docs`/`computer_status`/`browser_status`/`remote_file`/`remote_exec`/`remote_job`）后，先调用 `list_devices` 查看本机与已配对远端设备的在线态及 `scopes` 权限矩阵；所有工具统一传入 `device: "<设备名或前缀>"` 切换远端（服务端静默兼容旧 `target` 别名），`automation_repl` 同一 `session_id` 会自动复用已绑定的 `device`，传入 `device: "local"` 切回本机。
- **REPL 高阶用法**：`computer.waitForElement({ app, query, timeout_ms: 3000 })`（及 `await computer.async.waitForElement(...)`）自动轮询并返回 `{ found, element, snapshot_id }`；`computer.drag({ from: { x: 200, y: 200 }, to: { x: 400, y: 280 }, coordinate_space: 'image' })` 支持结构化坐标；远端配合任务时可直接在同 MCP 会话内调用 `remote_file`（`read`/`write`/`list`/`scratch-dir`）、`remote_exec`（`program`+`args` 或 `shell_text` + `detach: true`）与 `remote_job`（`list`/`status`/`logs`/`watch`）。
- **CLI 切换远端**：顶层命令统一支持 `bifrost computer --device <设备名或前缀> windows`（别名 `--target` / `--client-id`），兼容 `bifrost remote --device <前缀> computer windows`。
