# 远端与本机桌面/浏览器自动化（CUA / BUA / REPL / MCP）

## 权限边界与目标选择

- `computer_use` 与 `browser_use` 各自独立授权为 `none | observe | control`，与 `query`、`file`、`shell` 正交：
  - `observe`：只读状态、AX 树、截图、网页内容提取、控制台与浏览历史。
  - `control`：点击、输入、按键、拖拽、导航、剪贴板写入、窗口管理与批量操作。
  - 仅需观察时只申请 `observe`，不要顺手申请 `shell` 或更高权限。
- 远端操作在 `bifrost remote` 后显式带 `--client-id <唯一前缀>`；本机调试对 `repl` / `computer` / `browser` / `mcp` 加 `--local`。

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
  - `--enable-codex-compat` / `--restore-codex-host`：开启或恢复与 Codex Chrome/Edge 扩展协议的透明兼容桥接。
  - `--open`：自动打开缺失权限对应的 macOS 系统设置面板；`--launch-browser`：启动或校验 Bifrost 托管 CDP 浏览器；`--dismiss` / `--reset-onboarding` 控制启动引导提示；`--json` 输出结构化结果。

## 多步交互首选：持久化 QuickJS REPL（`remote repl`）

多步桌面或浏览器任务优先使用 `bifrost remote repl`，跨轮保留 JS 上下文与变量，在一次调用中合并观察、条件等待与控制，显著减少 Relay 往返与 token 消耗。

```bash
bifrost remote repl --docs all
bifrost remote repl --session demo --code 'const s = browser.state(); emitImage(browser.screenshot()); s.url'
```

- 内置全局对象与函数：`computer.*`、`browser.*`、`sleep(ms)`、`emitImage(...)`。
- 常用参数：
  - `--code '<js>'` / `--file <path>`（两者互斥，均省略时从 stdin 读取）
  - `--session <id>`（默认 `default`，多任务隔离）、`--reset`（重置 VM）、`--close`（释放会话）
  - `--timeout-ms <ms>`（默认 `30000`）、`--docs all|computer|browser|examples`（按需查阅完整 JS API）
  - `--local`（直连本机）、`--endpoint <http://127.0.0.1:9222>`（覆盖 CDP 地址）

## MCP Stdio 服务（`remote mcp`）

为 AI 客户端直接暴露自动化 MCP 工具时使用 `bifrost remote mcp`：

```bash
# 推荐：精简 4 工具模式（repl_eval / repl_docs / computer_status / browser_status），大幅节省上下文
bifrost remote mcp --mode repl --target <client-id前缀或设备名>

# 全量模式：暴露全部 computer_*、browser_* 与 REPL 工具
bifrost remote mcp --mode full --target <client-id前缀或设备名>
```

- 目标路由：传 `--target <id>` 或 `--remote` 经 Relay 转发；省略或传 `--local` 直连本机；支持 `--endpoint <cdp-url>`。

## 单步桌面自动化（`remote computer`）

- **观察（`observe`）**：`status`、`apps [--include-installed]`、`windows [--app]`、`state [--app --pid --window-id --query --max-depth --max-nodes --include-screenshot --include-document-text --disable-diff]`、`screenshot [--app --window-id --display-index --all-displays --output]`、`clipboard-get`。
- **控制（`control`）**：
  - 应用与窗口：`activate <app>`、`launch-app <app>`、`window-manage [--window-id --app --focus --x --y --width --height --action minimize|fullscreen|close]`。
  - 元素与指针：优先通过 `state` 的 `--element-index` 操作，再考虑屏幕坐标（支持 `--coordinate-space logical|image`）：`click [--element-index|--x --y --button --click-count --no-ax-press --modifiers --duration-ms]`、`set-value`、`perform-action`、`perform-secondary-action`、`select-text`、`mouse-move`、`scroll`、`drag`、`drag-start`/`drag-move`/`drag-end`。
  - 文本与剪贴板：`type-text`、`press-key`、`key-down`/`key-up`、`clipboard-set`、`paste`（粘贴同时保留原剪贴板）。
  - 批量：`batch --steps '<json数组>' [--stop-on-error|--continue-on-error]`。
- **治理与急停**：`approve-app <app> --mode session|always`、`deny-app <app>`、`clear-app-approval <app>`、`abort [--reset] [--reason <说明>]`。

## 单步浏览器自动化（`remote browser`）

支持 `--endpoint <cdp-url>` 显式指定 CDP 地址，大多数子命令支持 `--tab-id <id>`。

- **观察（`observe`）**：`status`、`tabs [--claimed-only]`、`profiles`、`state [--query --max-depth --max-nodes --include-screenshot --disable-diff]`、`extract-content [--selector --max-chars --full-page]`、`screenshot [--full-page --output]`、`history --scope tab|browser|all [--query --limit]`、`console [--level --clear]`、`downloads`。
- **标签管理**：`launch [--url]`、`open-tab [url]`、`activate-tab <id>`、`close-tab <id>`、`claim-tab <id>`、`release-tab <id>`、`finalize-tabs`。
- **交互与高级能力（`control`）**：
  - 导航：`navigate <url> [--wait-until load|domcontentloaded|none --timeout-ms]`、`back`、`forward`、`reload [--ignore-cache]`。
  - 元素交互：支持 `--element-index` 或 `--selector`（必要时 `--force` 跳过遮挡检测）：`click`、`hover`、`type-text`、`set-value`、`select-option`、`drag`、`upload-file --files ...`、`press-key`、`scroll`。
  - 等待与调试：`wait-for [--selector --text --network-idle --timeout-ms]`、`wait-for-response --url-pattern <串> [--status --include-body]`、`handle-dialog [--dismiss --prompt-text]`、`set-viewport`、`print-pdf [--output]`、`cookies`、`storage`、`eval <js>`、`batch --steps '<json数组>'`、`cdp <method> --params '<json>'`。
