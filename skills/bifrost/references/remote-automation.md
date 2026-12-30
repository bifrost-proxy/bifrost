# 远端与本机桌面/浏览器自动化（CUA / BUA / REPL / MCP）

## 权限边界与目标选择

- **本机优先直连（零代理守护进程、零 Relay 依赖）**：
  - 直接运行顶层子命令 `bifrost browser ...`、`bifrost computer ...`、`bifrost repl ...`、`bifrost mcp ...` 默认操作本机，无需 `--local`，也无需启动 `bifrost start` 或配对 Relay；需要操作远端时可加 `--device <设备名或前缀>`（别名 `--target` / `--client-id`）或 `--remote`。
  - 使用 `bifrost install-mcp`（或 `bifrost install-skill --with-mcp`、`bifrost remote setup --install-agents`）可一键探测并幂等注册本机 Codex / TraeX / TRAE IDE / Claude Code / Cursor / OpenCode 的 `bifrost` MCP 服务。
  - 聚焦浏览器或桌面任务时，可直接参考随包附带的专用高召回技能 `bifrost-browser-use` 与 `bifrost-computer-use`。
- `computer_use` 与 `browser_use` 各自独立授权为 `none | observe | control`，与 `query`、`file`、`shell` 正交：
  - `observe`：只读状态、AX 树、截图、网页内容提取、控制台与浏览历史。
  - `control`：点击、输入、按键、拖拽、导航、剪贴板写入、窗口管理与批量操作。
  - 仅需观察时只申请 `observe`，不要顺手申请 `shell` 或更高权限。
- 远端操作可在 `bifrost remote` 后显式带 `--device <唯一前缀>`（别名 `--client-id` / `--target`），或顶层命令带 `--device <前缀>`（别名 `--target` / `--client-id`）；兼容旧写法 `bifrost remote computer/browser/repl/mcp --local`。

## 环境诊断与初始化（`remote doctor` / `remote setup`）

在目标机首次启用或权限异常时先运行诊断：

```bash
bifrost remote doctor --json
```

- 检查项包括：OS 权限（macOS 辅助功能 Accessibility、屏幕录制 Screen Recording）、独立签名的 macOS 载体 `Bifrost Computer Use.app`（用于稳定承载 TCC 权限与屏幕覆盖提示）、浏览器扩展桥接与原生 CDP 可达性。
- 一键初始化按需组合以下参数：

```bash
bifrost remote setup --install-helper --launch-helper --install-extension
```

- 常用选项：
  - `--install-helper` / `--launch-helper`：安装、签名并启动独立载体 `Bifrost Computer Use.app`。
  - `--install-extension`：释放内置 MV3 浏览器扩展到 `~/.bifrost/browser-extension` 并注册 Native Messaging Host。
  - `--enable-codex-compat` / `--restore-codex-host`：开启或恢复与 Codex Chrome/Edge 扩展协议的透明兼容桥接（浏览器未连接且检测到已安装 ChatGPT/Codex 扩展时，`browser status` / `browser_*` 也会默认静默自动启用 `codex_compat` 并带冷却保护；显式 `--restore-codex-host` 会持久化关闭自动启用；仍未连接时返回结构化 `recommended_actions` 与 `next_steps` 双插件引导及 CDP 兜底方案）。
  - `--open`：自动打开缺失权限对应的 macOS 系统设置面板；`--launch-browser`：复用用户已打开浏览器或以用户默认 profile 启动浏览器；`--dismiss` / `--reset-onboarding` 控制启动引导提示；`--json` 输出结构化结果。

## 多步交互首选：持久化 QuickJS REPL（`bifrost repl` / `remote repl`）

多步桌面或浏览器任务优先使用 `bifrost repl`（远端加 `--device <id>`，兼容 `bifrost remote repl`），跨轮保留 JS 上下文与变量，在一次调用中合并观察、条件等待与控制，显著减少 Relay 往返与 token 消耗。

```bash
bifrost repl --docs all
bifrost repl --session demo --code 'const s = browser.state({ interactive_only: true }); emitImage(browser.screenshot()); s.snapshot_id'
bifrost repl --device <id> --session remote-demo --code 'computer.waitForElement({ app: "Notes", query: "Save", timeout_ms: 3000 })'
```

- 内置全局对象与函数：同步 `computer.*` / `browser.*` / `sleep(ms)`，异步并发 `computer.async.*` / `browser.async.*` / `asyncSleep(ms)`（`sleep.async(ms)`）/ `parallel(tasks)`（支持顶层 `await` 与多标签 `Promise.all`），以及 `emitImage(...)`。内置 `computer.waitForElement(...)` / `browser.waitForElement(...)`（含 `.async` 镜像）替代手写轮询；参数错误时 `Error` 携带 `e.code`、`e.retryable` 与方法签名提示 `e.hint`。
- 常用参数：
  - `--code '<js>'` / `--file <path>`（两者互斥，均省略时从 stdin 读取）
  - `--session <id>`（默认 `default`，多任务隔离）、`--reset`（重置 VM）、`--close`（释放会话）
  - `--timeout-ms <ms>`（默认 `30000`）、`--docs all|computer|browser|examples`（按需查阅完整 JS API）
  - `--local`（直连本机）、`--endpoint <http://127.0.0.1:9222>`（覆盖 CDP 地址）

## MCP Stdio 服务（`bifrost mcp` / `remote mcp`）

为 AI 客户端直接暴露自动化 MCP 工具时使用 `bifrost mcp`（兼容 `bifrost remote mcp`）：

```bash
# 一键自动探测并注册到本机 Coding Agents（Codex/TraeX/TRAE IDE/Claude Code/Cursor/OpenCode）
bifrost install-mcp

# 默认精简 8 工具模式（list_devices / automation_repl / automation_docs / computer_status / browser_status / remote_file / remote_exec / remote_job），兼顾低上下文与远端文件/命令/自动化闭环
bifrost mcp
bifrost mcp --mode repl --device <client-id前缀或设备名>

# 全量模式：额外暴露全部原子 computer_* 与 browser_* 工具
bifrost mcp --mode full --device <client-id前缀或设备名>
```

- 目标路由与权限可见性：默认本机直连；传 `--device <id>`（别名 `--target` / `--client-id`）或 `--remote` 设默认远端目标。`list_devices` 直接返回本机与各配对远端设备的 `scopes` 权限矩阵（`grant_scope`、`file_access`、`computer_use`、`browser_use`）。所有工具在 Schema 中统一使用规范字段 `device`（服务端静默兼容旧 `target` 别名）；`automation_repl` 按 `session_id` 自动记忆已绑定的 `device`，多轮操作远端时无需重复传参，`close: true` 时自动释放绑定。
- 典型 MCP 调用示例：
  - 查看本机与远端设备及权限：`list_devices({})`
  - 远端会话绑定 REPL（第 1 轮传 `device`，后续同 `session_id` 可省略 `device`，传 `device: "local"` 切回本机或 `close: true` 释放）：
    `automation_repl({ "session_id": "work", "device": "<id>", "code": "const h = browser.waitForElement({ query: 'Submit', timeout_ms: 3000 }); browser.click({ element_index: h.element.index, snapshot_id: h.snapshot_id })" })`
  - 截图像素直点（自动换算）：`automation_repl({ "session_id": "work", "code": "const s = browser.screenshot({ max_width: 1280 }); browser.click({ x: 320, y: 240, coordinate_space: 'image', screenshot_id: s.screenshot_id })" })`
  - 同入口远端文件/命令/任务：`remote_file({ "device": "<id>", "action": "read|write|list|scratch-dir|...", "path": "..." })`、`remote_exec({ "device": "<id>", "program": "git", "args": ["status"], "detach": false })`、`remote_job({ "device": "<id>", "action": "list|status|logs|watch", "call_id": "..." })`

## 单步桌面自动化（`remote computer`）

- **观察（`observe`）**：`status`、`apps [--include-installed]`、`windows [--app]`、`state [--app --pid --window-id --query --interactive-only --max-depth --max-nodes --include-screenshot --include-document-text --disable-diff]`（返回 `snapshot_id`，`--interactive-only` 过滤非交互节点并保留原始 1-based 索引）、`screenshot [--app --window-id --display-index 1 --all-displays --max-width 1920 --region x,y,width,height --format jpeg|png --output]`（按全局逻辑坐标裁剪后再应用输出尺寸上限）、`clipboard-get`。
- **控制（`control`）**：
  - 应用与窗口：`activate <app>`、`launch-app <app>`、`window-manage [--window-id --app --focus --x --y --width --height --action minimize|fullscreen|close]`。
  - 元素与指针：优先通过 `state` 的 `--element-index`（可带 `--snapshot-id` 防过期误点，失配时返回可重试 `STALE_SNAPSHOT`），再考虑屏幕坐标（支持 `--coordinate-space logical|image`）：`click [--element-index --snapshot-id|--x --y --button --click-count --prefer-ax true|false|--no-ax-press --modifiers --duration-ms]`、`set-value`、`perform-action`、`perform-secondary-action`、`select-text`、`mouse-move`、`scroll [--app --coordinate-space]`、`drag`（REPL/JSON 支持结构化 `{ from, to }` 定位）、`drag-start`/`drag-move`/`drag-end`。
  - 文本与剪贴板：`type-text`、`press-key`、`key-down`/`key-up`、`clipboard-set`、`paste`（粘贴同时保留原剪贴板）。
  - 批量：`batch --steps '<json数组>' [--stop-on-error|--continue-on-error]`。
- **治理与急停**：`approve-app <app> --mode session|always`、`deny-app <app>`、`clear-app-approval <app>`、`abort [--reset] [--reason <说明>]`。

## 单步浏览器自动化（`remote browser`）

支持 `--endpoint <cdp-url>` 显式指定 CDP 地址，大多数子命令支持 `--tab-id <id>`。

- **观察（`observe`）**：`status`、`tabs [--claimed-only]`、`profiles`、`state [--query --interactive-only --max-depth --max-nodes --include-screenshot --disable-diff]`（返回 `snapshot_id`）、`extract-content [--selector --max-chars --full-page]`、`screenshot [--full-page --max-width 1920 --region x,y,width,height --output]`（返回 `screenshot_id` 与坐标映射元数据，配合 `--coordinate-space image` 由引擎自动完成截图坐标逆变换）、`history --scope tab|browser|all [--query --limit]`、`console [--level --clear]`、`downloads`。
- **标签管理**：`launch [--url] [--profile-directory <name>] [--isolated-profile] [--profile-dir <path>]`（默认复用用户已打开浏览器或用户默认 profile；仅显式传 `--isolated-profile` / `--profile-dir` 时启动独立干净 profile）、`open-tab [url]`、`activate-tab <id>`、`close-tab <id>`、`claim-tab <id>`、`release-tab <id>`、`finalize-tabs`。
- **交互与高级能力（`control`）**：
  - 导航：`navigate <url> [--wait-until load|domcontentloaded|none --timeout-ms]`、`back`、`forward`、`reload [--ignore-cache]`。
  - 元素交互：支持 `--element-index`（可带 `--snapshot-id` 防过期误点）、`--selector` 或坐标（`click`/`hover`/`drag`/`scroll` 支持 `--coordinate-space viewport|document|image` 与 `--screenshot-id`，REPL/JSON 支持结构化 `{ target }` 与 `{ from, to }`；必要时 `--force` 跳过遮挡检测）：`click`、`hover`、`type-text [--dispatch-key-events]`、`set-value`、`select-option`、`drag`、`upload-file --files ...`、`press-key`、`scroll`。
  - 等待与调试：`wait-for [--selector --text --network-idle --timeout-ms]`、`wait-for-response --url-pattern <串> [--status --include-body]`、`handle-dialog [--accept true|false|--dismiss --prompt-text]`、`set-viewport`、`print-pdf [--output]`、`cookies`、`storage`、`eval <js>`、`batch --steps '<json数组>'`、`cdp <method> --params '<json>'`。
