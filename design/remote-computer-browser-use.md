# Remote Computer Use & Browser Use 设计方案

> 状态：已实现 | 更新时间：2026-12-26

## 1. 背景与目标

Bifrost Remote Invoke 当前已支持只读诊断（`query.readonly`）、受控 Shell（`shell.exec`）、受控文件（`file`）、防休眠（`power.mgmt`）和 IM Gateway（`im.gateway`），但缺少面向桌面应用与浏览器的专用 **Computer Use** 与 **Browser Use** 能力。导致远程接入的 Agent 或操作端无法安全、结构化地查看屏幕/无障碍树、操作桌面 GUI 或复用本机浏览器会话。

借鉴 Codex 现有的 `unified-computer-use` / `@oai/sky` / `browser` 架构经验，本方案在 Bifrost 中原生集成 **Computer Use** 与 **Browser Use**，并提供**启动权限体检与一键引导**，实现“本机一次授权、远端随时受控操作”。

### 用户目标验证清单

- **必须实现**
  1. **权限体检与启动引导**：检测 macOS TCC 系统权限（Accessibility 辅助功能、Screen Recording 屏幕录制、Automation 自动化）、统一由 `Bifrost Computer Use.app` 请求和报告权限、检测已安装浏览器与 CDP 连接状态，提供一键打开系统隐私设置、启动向导弹窗/CLI 提示与 `bifrost remote setup` / `bifrost remote doctor`。
  2. **专用 Computer Use 引擎（`crates/bifrost-automation`）**：一期完整实现 macOS 原生能力（`AXUIElement` 窗口/元素无障碍树 + Diff、屏幕/窗口截图、`CGEvent` 点击/输入/快捷键/滚动/拖拽/粘贴 + App 黑白名单策略 + 紧急中止标记），Windows / Linux 提供完整 trait 骨架与明确平台提示。
  3. **专用 Browser Use 引擎（`crates/bifrost-automation`）**：一期基于原生 Rust WebSocket CDP 实现，支持接管已开启远程调试端口的 Chrome/Edge 以及拉起/复用 `~/.bifrost/browser-profile/` 持久化受管浏览器（可选继承 Bifrost 代理），支持 Tab 管理、导航、`Accessibility.getFullAXTree` 索引化与 Diff、截图、点击/输入/设值/按键/滚动、JS 执行与原始 CDP 发送。
  4. **Remote Invoke 正交权限与 E2E 执行链路**：在 `crates/bifrost-admin` 中扩展正交权限 `ComputerUseScope` / `BrowserUseScope`（`none | observe | control`）与 `CommandKind::ComputerUse` / `CommandKind::BrowserUse`，支持 Target 本地策略持久化、观测/控制分级鉴权、审计日志与 Admin API。
  5. **Caller 侧 CLI + MCP 双入口**：提供 `bifrost remote computer ...`、`bifrost remote browser ...`、`bifrost remote setup`、`bifrost remote doctor` 以及标准 stdio JSON-RPC 2.0 MCP Server（`bifrost remote mcp`），直接返回文本与 `ImageContent` 截图供 Codex / Claude Code / TraeX 调用。
  6. **WebUI 设置页与启动引导（双主题）**：在 `工具箱 → 桌面与浏览器自动化` 管理本机系统权限、应用策略与浏览器连接，在配对审批/Grant 编辑支持配置 `computer_use` 与 `browser_use` 权限；首次启动且未完成引导时展示非阻塞引导弹窗（支持亮/暗主题与不再提示）。
- **必须不破坏**
  - 现有 `query.readonly`、`shell.exec`、`file`、`power.mgmt`、`im.gateway` 远程调用与 Relay 协议完全向后兼容。
  - 现有代理主流程、系统代理、托盘与自动化测试护栏不受阻塞（支持 `BIFROST_DISABLE_AUTOMATION_PROMPT=1` 禁用启动提示）。
  - 所有新建/修改文件严格遵守单文件 `<= 1500` 行约束。
- **必须真实验证**
  - 本机真实执行权限体检、系统设置深链构建、Browser Use 真实连接本地 Chrome/Edge（或 headless Chromium）完成导航 + AX 树 + 截图 + 点击/输入。
  - 真实执行 `bifrost remote setup` / `bifrost remote doctor` / `bifrost remote mcp` 工具列表与本地调用。
  - 真实验证 Admin API 与 WebUI 亮暗双主题渲染。
- **必须交付**
  - 设计文档 `design/remote-computer-browser-use.md`
  - `human_tests/remote-computer-browser-use.md` 及 `human_tests/readme.md` 索引同步与逐条真实执行
  - Rust `make coverage-changed` >= 90%、`cargo fmt`、`cargo clippy -D warnings`、`cargo test --workspace --all-features`、前端 lint/typecheck/build
  - 提交推送独立分支、创建 PR 并看护远端 CI 全绿

---

## 2. 架构与模块划分

### 2.1 新增 Crate：`crates/bifrost-automation`

REPL 通过 [QuickJS 沙箱](quickjs-sandbox.md) 的异步入口创建会话，默认每个活跃会话独占一个子进程，自动化模块负责宿主绑定、授权与取消。

职责单一、跨平台可测、零外部 Node 运行时依赖，拆分为以下子模块：

```text
crates/bifrost-automation/src/
├── lib.rs                 # 统一导出、AutomationManager、配置与状态聚合（含 local_agents MCP 状态）
├── agent_mcp.rs           # 本机 Coding Agent 自动探测（Codex/TraeX/TRAE IDE/TRAE CN/Claude Code/Cursor/OpenCode）与 TOML(toml_edit)/JSON 幂等 MCP 注册/卸载引擎
├── config.rs              # ~/.bifrost/automation.json 持久化（开关、App 黑白名单、Browser Profile、引导 dismissed）
├── permissions.rs         # 系统权限体检、运行载体识别、系统设置深链、浏览器就绪探测
├── ax.rs                  # 统一 AX 节点模型、扁平索引化、紧凑文本渲染与增量 Diff 算法
├── keymap.rs              # X11/Codex 风格快捷键解析（Return、Super+c、Ctrl+Shift+p 等）与键码映射
├── policy.rs              # App 黑白名单评估、observe vs control 动作分级校验、紧急中止标志（AbortSwitch）
├── computer/
│   ├── mod.rs             # ComputerBackend trait、ComputerService（策略+Diff+紧急停止+分发）
│   ├── macos.rs           # macOS 原生实现（AXIsProcessTrusted、CGPreflightScreenCaptureAccess、CGEvent、AXUIElement、screencapture）
│   ├── helper_protocol.rs # Bifrost Computer Use.app 安装/签名/启动/探测与本机受保护 JSON-RPC 桥接协议
│   ├── macos_helper_app.rs# macOS Bifrost Computer Use.app 载体主循环（独立 TCC 身份 + 目标窗口或全屏发光边框与虚拟光标）
│   └── stub.rs            # Windows/Linux trait 骨架与明确平台提示
├── browser/
│   ├── mod.rs             # BrowserService（受管浏览器启动/发现、Tab 会话、AX Diff 缓存、Origin 白名单）
│   ├── cdp.rs             # 原生 Rust tokio-tungstenite CDP WebSocket 客户端（含 DevToolsActivePort 浏览器级 WebSocket + Extension Bridge 传输抽象）
│   ├── discovery.rs       # Chrome/Edge 可执行文件探测、DevToolsActivePort 自动发现、CDP `/json/version` & `/json/list` 探测、启动参数构建
│   └── extension.rs       # 内置 MV3 本地解压扩展一键释放、com.bifrost.browserhost 与 Codex com.openai.codexextension 透明多路复用兼容桥接宿主
└── repl/
    ├── mod.rs             # 基于 QuickJS (rquickjs) 的持久化多会话 JS REPL 引擎（computer.* / browser.* / sleep / emitImage / 超时与 Abort 中断）
    └── docs.rs            # 按需加载的 REPL API 精简参考文档（all / computer / browser / examples）
```

### 2.2 Remote Invoke 协议与权限模型（`crates/bifrost-admin`）

1. **正交权限（对齐 `FileAccessScope` 模式）**：
   - `ComputerUseScope`: `none` | `observe` | `control`
   - `BrowserUseScope`: `none` | `observe` | `control`
   - 均以 `#[serde(default)]` 和 `#[serde(skip_serializing_if = "Option::is_none")]` 扩展到 `GrantInfo`、`StoredGrantPolicy`、`GrantDecisionRequest`、`UpdateGrantRequest`，不破坏旧 Relay 与旧客户端。
   - **分级鉴权**：
     - `observe` 仅放行只读操作：Computer（`status` / `apps` / `windows` / `state` / `screenshot`）、Browser（`status` / `tabs` / `profiles` / `state` / `screenshot` / `console` / `extract_content` / `history` / `print_pdf` / `wait_for_response`）。
     - `control` 放行完整操作：Computer（`activate` / `launch_app` / `mouse_move` / `window_manage` / `click` / `set_value` / `perform_action` / `perform_secondary_action` / `select_text` / `type_text` / `press_key` / `key_down` / `key_up` / `scroll` / `drag` / `drag_start` / `drag_move` / `drag_end` / `clipboard_get` / `clipboard_set` / `paste` / `batch` / `approve_app` / `deny_app` / `clear_app_approval` / `abort`）、Browser（`launch` / `open_tab` / `close_tab` / `activate_tab` / `claim_tab` / `release_tab` / `finalize_tabs` / `navigate` / `back` / `forward` / `reload` / `set_viewport` / `click` / `type_text` / `select_text` / `set_value` / `hover` / `drag` / `select_option` / `upload_file` / `handle_dialog` / `wait_for` / `downloads` / `cookies` / `storage` / `press_key` / `scroll` / `eval` / `batch` / `cdp`）。
2. **新增 `CommandKind` 与持久化 JS REPL 透传**：
   - `CommandKind::ComputerUse`（`"computer.use"`）
   - `CommandKind::BrowserUse`（`"browser.use"`）
   - 两者在 Executor 中均支持 `command = "repl"` 与 `command = "repl_docs"`：调用 `AutomationManager::execute_repl` / `AutomationManager::repl_docs` 时同时传入当前 Grant 的正交双权限（`command.computer_use` 与 `command.browser_use`），无需修改任何 Relay 协议即可在单次 E2EE 脚本中无缝编排 `computer.*` 与 `browser.*`。
3. **Target 本地 Admin API（`/api/remote-invoke/automation/*`）**：
   - `GET /api/remote-invoke/automation/status`：返回系统权限体检报告（macOS 通过 `AXIsProcessTrusted`、`CGPreflightScreenCaptureAccess` 与 CoreServices `AEDeterminePermissionToAutomateTarget(..., com.apple.systemevents, askUserIfNeeded=false)` 实时探测三项 TCC 状态）、运行载体、Helper TCC 状态（含 `cua_helper.automation_permission`）、浏览器就绪状态、当前配置、每应用持久化审批快照（`approvals: { always, session, denied, pending }`）、是否应显示引导弹窗、紧急中止与接管状态。
   - `GET /api/remote-invoke/automation/config` / `PUT /api/remote-invoke/automation/config`：读写本机自动化策略（含 `browser_use.origin_policies` 与 `browser_use.download_dir`）与引导状态。
   - macOS 的 CLI、桌面端、WebUI 和 `computer status` 共用运行中 Helper 的实时权限快照。辅助功能和屏幕录制都通过才就绪，自动化为可选权限。Helper 离线时显示启动引导，忽略启动时缓存的授权和宿主权限。宿主仍执行作用域、策略和审批检查，原生操作交给 Helper。
   - `POST /api/remote-invoke/automation/permissions/open` 接受 `permission_id` 与可选的 `target`。macOS 将默认目标、旧版 `local` / `carrier` 和 `helper` 统一发给 Helper。已授权时只打开设置。点击缺失项的 `Authorize` 后，先在临时目录生成并签名新副本，通过认证 RPC 停止旧进程，替换数据目录下的受管副本并启动。启动失败时恢复旧文件。新进程复查后只请求仍缺失的所选项。`bifrost remote setup --open` 每次重装一次并逐项请求缺失权限。为避免临时签名变化后旧记录仍显示开启，新 Helper 在显式请求缺失项之前，通过 `tccutil reset` 仅移除 `com.bifrost.computer-use` 对应的 Accessibility 或 ScreenCapture 记录。重置按 bundle ID 生效，可能影响同 ID 的其他副本。已授权项、自动化、主程序及被动探测不重置，最终授权仍由用户确认。
   - WebUI 提交 `background: true` 时，服务返回 HTTP 202 和 `request_id`。使用 `GET /api/remote-invoke/automation/permissions/result?request_id=…` 查询，同一数据目录中正在执行的相同操作共用任务，冲突操作返回 409。签名、Helper 启动与权限探测都在线程池运行。浏览器各标签页通过 Web Locks 共享两路待处理通知，其他标签只接收刷新信号并自行鉴权读取；不可用时使用定时查询，避免耗尽 HTTP 连接。
   - 清除旧记录后，重新启动同一签名的 Helper，由新进程执行 `permissions.request`，不再次清除记录。首次请求仅显示系统确认框，不主动将设置页置顶。需要手动进入时，按钮切换为 `Open Settings`，发送 `settings_only: true`，只定位到隐私面板。确认框由系统管理，不能根据请求返回值推断用户是否允许。
   - Helper 通过 `AXIsProcessTrustedWithOptions` 请求辅助功能，在后台请求录屏并合并同时等待的请求。设置页与引导弹窗共享 `ComputerUsePermissions` 和 `useAutomationPermissions`，请求后立即刷新、短轮询并在窗口聚焦或恢复可见时复查。打开设置不代表授权成功。用户主动请求缺失的录屏权限后，页面最多等待两分钟。若 macOS 在应用授权时退出 Helper，页面只会重新启动现有副本一次，不重装或再次重置。超时、未安装和只打开已有权限设置时不自动重启。
   - 桌面发布脚本与 CLI 安装时，在签名前将主应用的 `assets/bifrost.icns` 写入 Helper 的 `Contents/Resources`，并在 `Info.plist` 设置 `CFBundleIconFile`，保留 `com.bifrost.computer-use` 标识。
   - **Helper 退出与重启**。Launch Services 独立启动 Helper。每个数据目录由 `run/cua-instance.lock` 限制单实例。管理服务初始化共享自动化管理器时持有 `run/cua-owners.lock` 共享锁，CLI 本地宿主和 MCP 在实际使用 CUA 时持锁。进程退出或崩溃后由内核释放。最后一个宿主离开后预留 3 秒供重启接续，再走 AppKit 退出流程，清除浮层和自身连接文件。单独 CLI 授权启动、尚无宿主接管时允许空闲 5 分钟。仅已认证的实际操作延长空闲期，探活和状态轮询不续期。进行中的操作最多额外等待 110 秒。显式重装仍使用原有关闭协议。锁文件允许保留，不能按文件是否存在判断进程状态。
   - macOS 协作输入。传入精确应用名或 bundle ID 时，Helper 按可见窗口层序定位目标。目标窗口显示 2 pt 可穿透浅蓝边线和 5 pt 柔光，无横幅。Helper 通过单个后台线程按窗口 ID 读取三个系统按钮的辅助功能坐标，在原位显示青绿色胶囊和系统图标。实体指针或虚拟指针靠近时隐藏胶囊，点击照常穿透。全屏、按钮布局不符、无权限或定位超时时只保留边框。此提示不触发真实共享。Helper 的 `ping` 返回 `overlay_controls_visible` 供核验。窗口移动时标识跟随，关闭、Esc 中止或 15 秒无活动时隐藏。
   - 鼠标和键盘操作成功后，Helper 在目标窗口内绘制独立虚拟箭头，点击时显示短暂光圈。指针按实际逻辑坐标移动，超出窗口时隐藏。键盘输入优先标记指定控件或同一应用缓存的焦点区域，缺少可用位置时沿用窗口内的上次位置，首次输入时退回窗口右上角。未指定目标的键盘操作使用前台应用的可见窗口定位标识。浮层不改变输入路由，也不移动实体指针。切换窗口和隐藏时清除旧位置与光圈。
   - 控件优先使用辅助功能操作，普通坐标点击尝试目标进程的 AX 命中测试。一般应用的按键、输入、悬停和滚动按 PID 投递，避免主动激活应用或移动系统指针。进程级按键由该应用的当前响应控件处理，系统不回报是否消费事件，不能确认时不重复发送。控件明确不支持点击或赋值时自动激活目标，拖拽、长按、显式禁用 AX、分段按键等使用前台模式，会占用系统输入。
   - 在已识别的 Chrome、Chromium、Edge 和 Brave 窗口中，后台键盘事件可能被浏览器忽略。指定目标的 `type_text` 优先对当前窗口内聚焦的普通文本框按 UTF-16 选区写入，回读内容并恢复光标。控件不支持后台写入或请求 `press_key` 时，先确认目标进程已到前台且聚焦窗口匹配，再向该进程投递按键。窗口不匹配或写入结果不确定时报告错误，不重放。
   - 管理接口转发到本机 Worker 时只使用固定环回 HTTP 地址，禁用重定向和本机根证书加载，避免频繁轮询同步读取系统钥匙串。远程 HTTPS 连接仍沿用原有信任配置。
   - 宿主按作用域和应用策略检查后，将当前会话、长期批准和拒绝列表随已认证的 `cua.execute` 请求发往 Helper。Helper 用本次请求的审批结果复核目标，拒绝优先。若命中测试发现未审批的应用，支持 `live_approval` 的 Helper 在同一条连接中把实际应用名和标识发给宿主。宿主登记待审批项并按配置等待，只有收到明确许可且未急停时才能继续本次输入，拒绝、超时或断线均停止。请求之间共享窗口快照、速率限制和急停状态，审批快照不写盘。原生操作的读取超时在 15 秒通信预算上预留最长 15 秒连续点击、10 秒稳定等待和最多 60 秒审批等待。
   - 后台 `mouse_move` 和 `hover` 按目标进程和窗口记录相对于窗口左上角的逻辑坐标，窗口移动后按新的原点还原屏幕位置。首次相对移动以实体鼠标位置为起点，后续相对移动按窗口累加。省略坐标的后台滚动沿用该窗口上次移动或滚动的位置。原生 AppKit 滚动区可提供单一文档尺寸和可写滚动条时，先核对窗口 ID，再通过辅助功能设置滚动条。像素模式使用逻辑点，行模式按每行 16 点估算，页模式使用可见区域长度。无法取得滚动条时沿用定向滚轮事件。拖拽仍使用前台事件流，可能移动实体指针。浮层使用实际执行坐标，关闭窗口后在下一次后台移动时清理缓存，急停清理时清空。
   - 主机通过 `abort.poll` 合并 Helper 的 Esc 中止状态，并写入计算机、浏览器与 REPL 共用的急停开关。浏览器操作前异步查询 Helper，无需等待管理页刷新。重置时要求在线 Helper 确认 `abort.reset`。批量操作在按键按下或开始拖拽后发生错误时，通过 `inputs.release` 让持有输入的进程清理。清理未获确认时保留各步结果并返回 `cleaned_up_inputs: false` 和 `cleanup_error`。
   - `POST /api/remote-invoke/automation/abort`：触发/重置紧急中止开关，立即阻断正在进行的远端操控。
   - `POST /api/remote-invoke/automation/approvals`：设置每应用审批决策（`{ "app": "<name|bundle_id>", "decision": "always" | "session" | "deny" | "clear" }`），并转发至 `approve_app` / `deny_app` / `clear_app_approval`，自动从 `approvals.pending` 清除待审条目。
   - `POST /api/remote-invoke/automation/computer` / `POST /api/remote-invoke/automation/browser`：供本机 WebUI 自检、本机 CLI `--local` 与 MCP 本地模式调用。
   - `POST /api/remote-invoke/automation/repl` / `GET /api/remote-invoke/automation/repl/docs`：执行持久化 JS REPL 会话与按需获取 REPL API 文档。
   - `GET /api/remote-invoke/automation/helper/status` / `POST /api/remote-invoke/automation/helper/install` / `POST /api/remote-invoke/automation/helper/launch`：探测、一键安装签名并启动 macOS `Bifrost Computer Use.app` 载体（独立 TCC 身份 + 目标窗口或全屏发光边框与虚拟光标）。
   - `GET /api/remote-invoke/automation/agents` / `POST /api/remote-invoke/automation/agents/register` / `POST /api/remote-invoke/automation/agents/uninstall`：探测本机已安装 Coding Agents（Codex、TraeX、TRAE IDE、TRAE CN、Claude Code、Cursor、OpenCode）的 Bifrost MCP 注册状态，并提供一键幂等注册与卸载。
   - `POST /api/remote-invoke/automation/extension/install` / `codex-compat` / `open-dir`：内置 MV3 本地扩展释放、Native Messaging Host 注册与 Codex 扩展协议兼容桥接管理。

### 2.3 Caller 侧 CLI、本机优先顶层命令与跨设备 MCP Server（`crates/bifrost-cli`）

1. **顶层本机优先 CLI 与一键 Agent MCP 注册（零 Relay / 零代理守护进程依赖）**：
   - `bifrost browser <subcommand>`、`bifrost computer <subcommand>`、`bifrost repl ...`、`bifrost mcp [--mode repl|full] [--device <device>] [--remote]`：顶层子命令默认直连本机（无需 `--local`，不依赖 `bifrost start` 或 Relay），与 `bifrost remote browser/computer/repl/mcp` 共享完全一致的实现，全链路统一支持 `--device <device>`（兼容别名 `--target` / `--client-id`）与 `--remote` 切换至已配对远端设备；所有既有 `bifrost remote ...` 子命令保持 100% 向后兼容。
   - `bifrost install-mcp [--agent <list>] [--mode repl|full] [--uninstall] [--dry-run] [--json]`：自动探测本机已安装的 Coding Agent，使用 `toml_edit`（保留注释与无关表项）和 JSON 深度合并幂等写入/移除 `bifrost` MCP 入口（默认 `<bifrost-bin> mcp --mode repl`）：
     - Codex（`~/.codex/config.toml` `[mcp_servers.bifrost]`）
     - TraeX（`~/.trae/traecli.toml` `[mcp_servers.bifrost]`）
     - TRAE IDE / TRAE CN（`~/.trae/mcp.json` / `~/.trae-cn/mcp.json` `mcpServers.bifrost`）
     - Claude Code（`~/.claude.json` `mcpServers.bifrost`）
     - Cursor（`~/.cursor/mcp.json` `mcpServers.bifrost`）
     - OpenCode（`~/.config/opencode/opencode.json` `mcp.bifrost`）
   - `bifrost remote setup` 支持 `--install-agents` / `--uninstall-agents`（及 `--agent-mode repl|full`）；`bifrost remote doctor` 与 `bifrost browser/computer status` 同步上报本机 Coding Agents 探测与 MCP 注册状态。
   - 内置三套随二进制分发的 Skills：`skills/bifrost/`（原有统一技能保持完整）、`skills/bifrost-browser-use/SKILL.md` 与 `skills/bifrost-computer-use/SKILL.md`（高召回本机优先+远端自动化技能，固化先查 `tabs` 复用已登录标签、优先 `repl`、高危操作确认、`release-tab` 收尾等最佳实践）；`bifrost install-skill` 升级支持 `--tool universal|claude-code|codex|trae|cursor|opencode|all` 及 `--with-mcp`。
2. **Helper 快速入口、Remote 子命令与跨设备 MCP（`list_devices` + `device`/`target` + 自愈指引）**：
   - **macOS Helper 入口**。桌面 CI 和 Release 分别按目标架构构建 `bifrost-automation` 中的独立 `bifrost-cua-helper`，重命名为 `BifrostComputerUse` 并签名。该入口只调用 `run_macos_cua_helper_app`，无需链接整个 CLI。数据目录按 `--data-dir`、`BIFROST_DATA_DIR`、`~/.bifrost` 的顺序解析。签名后校验三个程序的架构和 Helper 的 16 MiB 上限，避免再次引入 CLI 副本。
   - **兼容性**。桌面 sidecar 安装或重新授权时仅从自身应用内复制协议版本相同的 Helper。独立 CLI、缺少随包 Helper 或协议不匹配时继续使用原有 CLI 快速入口（`argv[0]` 为 `BifrostComputerUse` 或 `argv[1]` 为 `__cua-helper`）。不提升协议版本，兼容的已安装副本继续复用，避免例行升级触发重新签名。
   - **验证**。首轮用 `cargo test -p bifrost-automation` 和 `test_macos_desktop_architecture_gate.sh` 检查来源、回退、架构和大小。复核签名和升级路径后重跑 [轻量 Helper 用例](../human_tests/macos-lightweight-helper.md)、`make coverage-changed` 和 Rust 项目校验。
   - `bifrost remote setup` / `bifrost remote doctor`：打印权限、浏览器与本机 Coding Agents MCP 就绪检查表，支持 `--install-helper` / `--launch-helper` 一键安装签名并启动 `Bifrost Computer Use.app`，以及一键打开系统隐私设置、拉起受管浏览器、安装本地扩展、切换 Codex 协议兼容桥或注册/卸载本机 Agent MCP。
   - `bifrost remote repl [--local] [--code <JS> | --file <PATH> | stdin] [--session <ID>] [--reset] [--close] [--timeout-ms <N>] [--docs <all|computer|browser|examples>] [--endpoint <CDP_URL>]`：在持久化 QuickJS VM 会话中执行组合了 `computer.*` 与 `browser.*` 的 JavaScript 脚本（支持本机直连与 E2EE Remote Invoke 远端执行）。
   - `bifrost remote computer <status|apps|windows|state|screenshot|activate|launch-app|mouse-move|window-manage|click|set-value|perform-action|perform-secondary-action|select-text|type-text|press-key|key-down|key-up|scroll|drag|drag-start|drag-move|drag-end|clipboard-get|clipboard-set|paste|batch|approve-app|deny-app|clear-app-approval|abort>`（支持 `--local` 直连本机或走 Remote Invoke 到远端目标机；全部多字段参数结构体均以 `Box<...Args>` 装箱以控制调试栈深）。
   - `bifrost remote browser <status|launch|tabs|profiles|claim-tab|release-tab|finalize-tabs|open-tab|close-tab|activate-tab|navigate|back|forward|history|reload|set-viewport|print-pdf|state|extract-content|downloads|cookies|storage|screenshot|click|type-text|select-text|set-value|hover|drag|select-option|upload-file|handle-dialog|wait-for|wait-for-response|console|press-key|scroll|eval|batch|cdp>`（支持 `--local` 或远端目标机；`print-pdf --output <PATH>` 自动解码写入本地 PDF 文件）。
   - `bifrost mcp` / `bifrost remote mcp [--local | --remote | --device <CLIENT_ID>] [--endpoint <CDP_URL>] [--mode <repl|full>]`：标准 MCP stdio JSON-RPC 2.0 服务端（自动屏蔽 stdout 日志与更新提示 banner）。默认 `--mode repl` 暴露精简 8 工具（`list_devices`、`automation_repl`、`automation_docs`、`computer_status`、`browser_status`、`remote_file`、`remote_exec`、`remote_job`），兼顾低 token 占用与远端文件/命令/后台任务/自动化完整闭环；`--mode full` 额外暴露全部原子 `computer_*` 与 `browser_*` 工具。Schema 统一使用规范字段 `device`（服务端静默兼容旧 `target` 别名）；`list_devices` 返回本机与各配对远端设备的 `scopes` 权限矩阵（历史连接在 `probe_remote: true` 时自动回填并持久化最新 Grant 令牌与权限）；`automation_repl` 支持按 `session_id` 自动记忆已绑定的远端 `device`（`device: "local"` 切回，`close: true` 释放）。当缺失权限、浏览器未连通、远端未配对或急停触发时，返回携带精确 CLI 自愈命令（如 `bifrost remote setup --install-helper --launch-helper --open`、`bifrost browser status`）的错误指引。`format_mcp_tool_content` 自动将顶层 `data_base64`、`screenshot.data_base64` 与 JS REPL `emitImage(...)` 产生的 `images[]` 数组逐项提升为原生 MCP `image` 内容块（并从 JSON 文本摘要中剥离原始 base64），同时保持 `application/pdf` 等非图像二进制载荷为完整 JSON 文本块。
2. **启动提示（`bifrost start`）**：
   - 在启动完成后非阻塞检测自动化权限就绪状态；若启用了 Remote Invoke 且存在缺失权限，输出 2-3 行精简提示指引运行 `bifrost remote setup` 或打开 WebUI 完成授权。
   - 受 `BIFROST_DISABLE_AUTOMATION_PROMPT=1` 环境变量控制，自动化测试与 E2E 默认静默。

### 2.4 CUA P0/P1 与 BUA Codex 对齐增强能力

1. **Computer Use P0/P1 增强**：
   - **应用激活、已安装应用发现与自动拉起（Bundle ID 支持）**：`apps --include-installed` 同时枚举运行中应用与系统已安装应用（`/Applications`、`~/Applications` 等）；`activate` 与 `launch_app` 同时支持应用显示名与 macOS `bundle_id`（如 `com.apple.Notes`）；目标应用未运行时自动拉起并等待就绪。
   - **多显示器/全虚拟桌面截图与高分屏坐标映射**：`screenshot` 支持 `--window-id`、`--app`、单屏 `--display-index <N>` 与全景拼合 `--all-displays`，返回编码尺寸、逻辑尺寸（`logical_width` / `logical_height`）、缩放比（`scale_x` / `scale_y`）及全局原点（`origin_x` / `origin_y`）；`click`、`mouse_move`、`drag` 及分段拖拽支持 `--coordinate-space logical|image`，在图像像素坐标与系统逻辑点坐标之间自动转换。
   - **分屏屏蔽敏感应用保护（Split-Screen Blocked-App Protection）**：除显式目标 App、当前前台应用及点击/拖拽/移动命中点窗口黑名单校验外，截屏与多窗口场景下同步识别屏幕上与受控窗口并排/分屏显示的 `blocked_apps` 窗口区域，执行遮挡/脱敏保护与命中拒绝，防止敏感密码管理器或钥匙串窗口泄露。
   - **完整指针、分段拖拽、剪贴板、滚轮、文本选区、窗口管理与批量编排原语**：
     - `click` 支持可重复 `--modifiers <MOD>`（如 `Super`、`Shift`、`Alt`、`Ctrl`）与按键长按 `--duration-ms <N>`，默认优先原生 `AXPress` 并支持 `--no-ax-press`（`prefer_ax: false`）回退指针点击。
     - `mouse_move` 支持按 `--element-index`、绝对 `(x, y)` 或相对 `--relative --dx --dy` 移动指针。
     - **Staged `DragHandle`（`drag_start` / `drag_move` / `drag_end`）**：支持跨多次工具调用维持按住拖拽句柄，途中可插入 `state`/`screenshot` 观测再精确落点释放，同样支持 `--coordinate-space`、`--modifiers`、`--steps` 与 `--duration-ms`。
     - `window_manage` 扩展 `--action <minimize|fullscreen|close>`，配合 `--window-id` / `--app`、聚焦（`--focus`）、定位（`--x --y`）与尺寸调整（`--width --height`）覆盖完整窗口生命周期。
     - **剪贴板原语（`clipboard_get` / `clipboard_set`）**：独立读取或写入桌面剪贴板（纯文本、HTML、Markdown），与保留原剪贴板的 `paste` 形成互补。
     - `scroll` 支持 `--unit <line|pixel|page>` 与按页滚动 `--pages <F64>`。
     - `select_text` 支持 `--selection-type <select|cursor_before|cursor_after>`，可精确选中文本或定位光标至目标片段前后。
     - `state` 支持 `--query`、`--max-depth`、`--max-nodes` 与 `--include-document-text`（从文档/编辑器/WebArea 提取完整 `document_text`）；配合 `set_value`、`perform_action`、`perform_secondary_action`、`paste`（支持 `--html` / `--markdown` 并保留原多类型剪贴板 UTI）。
     - **多步骤批处理（`batch`）**：通过 `--steps <JSON>`（默认 `--stop-on-error`，可选 `--continue-on-error`）在单次往返内顺序执行多个 Computer Use 步骤，显著降低远端高延迟场景下的 RTT。
   - **AX 感知自适应稳定等待、防休眠、主动吞噬 Esc 与原生桌面接管 HUD**：
     - **AX-Aware Adaptive Settle**：控制变更后综合窗口布局与 AX 树摘要收敛状态执行自适应稳定等待，兼顾快速响应与动画/渲染完成。
     - **Keep-Awake**：活跃 Computer Use 操控期间自动维持系统防休眠断言，避免长时间自动化任务途中锁屏中断。
     - **Active Esc Swallowing + Native Takeover HUD**：操控激活时在桌面展示原生悬浮接管提示 HUD，并同步上报 `abort.takeover_active` / `abort.escape_listener_active`；`enable_escape_abort` 在接管期间通过主动事件拦截吞噬物理 `Esc` 键（不透传误关前台窗口）并立刻触发全局紧急中止，同时配合锁屏态拒绝、滑动窗口速率限制（`max_actions_per_minute`）与高危快捷键拦截（`block_high_risk_shortcuts`）。
   - **持久化每应用审批与实时待审队列（Always / Session / Deny / Pending）**：`AppApprovalStore` 将 `Always` 与 `Deny` 决策持久化至数据目录，`Session` 仅在当前会话生效；开启 `require_app_approval` 时未获批目标自动登记至 `approvals.pending`，通过 CLI `approve-app <APP> --mode <session|always>` / `deny-app <APP>` / `clear-app-approval <APP>`、Admin API `POST /automation/approvals` 或 WebUI 实时弹窗卡片一键批准/拒绝。
2. **Browser Use P0/P1（Codex 对齐）增强**：
   - **扩展通道全双工事件（`chrome.debugger.onEvent` + `drainEvents`）**：内置 MV3 扩展宿主与 Codex 协议兼容桥接均捕获并缓冲 `chrome.debugger.onEvent`（Console、异常、JS Dialog、网络响应与下载事件；CodexCompat 完整解析 `onCDPEvent` JSON-RPC 通知中的 `params.source.tabId` / `params.method` / `params.params`），通过 `drainEvents` 与原生 WebSocket CDP 会话保持一致的事件消费语义。
   - **CodexCompat 原生扩展线协议精确对齐**：
     - `attach` 发送 `networkPolicy: { "constraints": [] }`（避免旧版 `rules` 字段触发空指针），并完整透传 `attach` 错误；对既有用户标签页自动执行 `claimUserTab` → 重试 `attach`，池化会话遭遇外部断连（`Debugger unattached`）时自动重连并重挂。
     - `executeCdp` 与 `activateTab` 使用 `commandParams` 透传 CDP 参数，并支持 `focusTab` 聚焦标签页与窗口、`detach` 显式分离、`getTabs` 读取当前会话标签页。
     - `open_tab` 在 `createTab` 返回 `about:blank` 后自动 `attach` + `Page.navigate` 至目标 URL；单标签页 `close_tab` 通过 `executeCdp("Page.close", commandParams: {})` 关闭（兼容关闭竞态下的 `listTabs` 二次核验）；`finalize_tabs` 按 `keep: [{ tabId, status: "handoff" }]` 语义调用 `finalizeTabs` 并在结束后自动轮换 `turn_id` 避免命中 `endedTurnIds`。
     - 独立运行（无上游 Codex 宿主）时自动回复扩展 30 秒心跳 `ping`（`"pong"`），防止扩展自动分离所有调试会话。
   - **多 Profile 发现与会话级 Tab Claiming**：
     - `profiles`：自动发现本机已安装的 Chromium/Chrome/Edge Profile 清单，辅助选择或排查浏览器上下文。
     - **标签页归属**。服务按浏览器端点和标签页 ID 记录认领来源。`claim_tab` 借用已有页面，`open_tab` 默认创建并认领临时页面，重复认领保留来源。`tabs --claimed-only` 列出工作集，`release_tab` 取消认领。`finalize_tabs` 只关闭该端点仍受管的临时页，分别返回 `closed`、`released`（保留的用户页）及 `errors`。同一服务同一端点的调用方共享工作集。自带扩展按 ID 对借用页发送 `detach`，只将临时页交给 `finalizeTabs`。兼容扩展中，即使只借用了用户页，也要调用 `finalizeTabs` 释放租约、解除调试连接并轮换轮次。仅将工作集之外的会话页列入 `keep`。有借用页时，若读取会话列表或结束轮次失败，返回错误并保留认领记录供重试。
     - **后台操作与弹窗**。隐藏页的点击、悬停、拖动与滚动使用 DOM 路径，不自动切换标签。需要可信输入或原生悬停效果时，调用方应明确选择 `activate_tab`。滚动先检查内层滚动容器，再沿同源 iframe 和开放 Shadow DOM 向外查找。前台滚轮留出合成器响应时间以避免双滚。点击和按键触发模态框后返回 `pending_dialog`，调用方用 `handle_dialog` 显式确认或取消。等待期间，`state` 返回弹窗信息和同一 URL 上次有效的完整 AX 树，不返回旧截图，保留上次有效元素索引，后续页面输入快速拒绝。隐藏页悬停会穿透同源 iframe 与开放 Shadow Root，并使用目标文档的局部坐标派发事件。此时会返回 `status: "partial"`、`hovered.css_hover: "unsupported"` 及 `warning`。CSS 菜单需要显式激活后再悬停，避免隐藏标签的合成器输入延迟到前台时才投递。macOS 上的托管无头 Chromium 启动时解除帧率限制，以免锁屏停止显示时钟后阻塞输入和截图。普通可见窗口和外部浏览器不改启动参数。
     - **后台拖动**。隐藏页仅派发 DOM 事件，返回 `status: "partial"`、`dragged.native_drag: "unsupported"` 和提示。网页可能已处理事件，禁止自动重放。需要原生滑块或文字选择时，先检查结果，再显式激活标签页操作。
     - **局部编辑**。`browser select-text --selector '#field' --text CUA --prefix '乙 ' --suffix ' 丙'` 在可编辑表单或富文本中要求唯一匹配，支持用 `--element-index` 替代选择器。默认选中匹配片段，`--selection-type cursor_before` 或 `cursor_after` 移动插入点。返回 UTF-16 偏移，随后用无目标的 `type-text` 在当前选区输入。REPL 对应 `browser.selectText`，MCP 对应 `browser_select_text`，均要求控制权限和来源写入许可。密码框不开放选区查询。只读、禁用和非编辑控件拒绝填值。
   - **历史导航、导航历史查看与标签页切换**：支持 `back`、`forward`、`history`（`--limit`）、`reload`（`--ignore-cache`、`--wait-until`）与 `activate_tab`，完善多 Tab 切换与页面生命周期控制。
   - **封闭组件定位**。普通 DOM、开放 Shadow Root 和同源 iframe 保留 JS 快路径。未命中时通过 CDP 查找非浏览器内部的封闭子树。单次等待复用根节点列表，定期和页面加载后重新发现，命中时逐层检查遮挡。超出遍历预算时报告搜索不完整。后台悬停和拖拽把解析后的元素传给事件函数。
   - **截图与点击**。`region` 使用视口 CSS 坐标，`full_page` 时使用文档 CSS 坐标。按轴将图片像素换算为 `origin + pixel / scale`，`css_document` 再减去对应滚动偏移。页面滚动后重新定位。macOS 在原始分辨率完成遮盖和裁剪，再应用输出尺寸上限，依据编码后尺寸计算比例。
   - **键盘输入**。`type_text` 默认保留 `Input.insertText`。启用 `dispatch_key_events` 时以美式键位发送 ASCII，包含独立 Shift 事件，Unicode 文本不模拟 IME。中途弹窗返回 `partial` 和 `pending_dialog`，`typed_chars` 统计已完成按键对对应的源字符数，`dispatched_events` 统计字符按下次数，两者都不保证页面已写入字符。
   - **Shadow DOM 穿透与跨进程 iframe（OOPIF）完整交互闭环**：选择器定位、AX 树拼接与 `click`/`hover`/`set_value`/`select_option`/`type_text` 完整穿透开放 Shadow Root 与跨进程 OOPIF（Out-of-Process iframe），并将子树坐标映射至主视口完成真实交互。
   - **Playwright 级可操作性检查（遮挡检测 + 动画稳定 + `--force` 旁路）**：`click`、`hover`、`set_value`、`select_option` 在派发输入前自动校验元素挂载、可见、非禁用、布局/动画稳定及命中测试无遮挡（Hit-Test Occlusion）；特殊浮层或自定义控件场景可通过 `--force` 显式跳过遮挡校验。
   - **Readability 正文提取与 Markdown 表格渲染（`extract_content`）**：默认启用 Readability `main_only` 正文提纯并完整转换 HTML `<table>` 为标准 Markdown 表格，支持 `--full-page`（`main_only: false`）回退整页提取以及 `--selector` / `--max-chars` 精确控制输出。
   - **视口仿真、PDF 导出、网络响应等待与多步骤批处理**：
     - `set_viewport`：支持 `--width`、`--height`、`--device-scale-factor`、`--mobile`、`--color-scheme <light|dark>` 与 `--reset`，一键验证响应式布局与亮/暗主题。
     - `print_pdf`：基于 CDP `Page.printToPDF` 生成 PDF（支持 `--landscape`、`--no-background`、`--paper-width`、`--paper-height` 与本地 `--output <PATH>` 落盘）。
     - `wait_for_response`：按 `--url-pattern`、`--status`、`--include-body`、`--timeout-ms` 阻塞等待目标 HTTP 响应并可选返回响应体，消除盲目 sleep。
     - `batch`：通过 `--steps <JSON>`（默认 `--stop-on-error`，可选 `--continue-on-error`）在单次调用内顺序执行多步浏览器动作。
   - **磁盘校验下载、Cookie 与 Web Storage 管理**：
     - `downloads`：配置下载目录（`--download-dir` 或 `browser_use.download_dir`），对完成的下载条目执行磁盘文件存在性与大小校验（Disk-Verified Downloads）并支持 `--wait-ms`。
     - `cookies`：按 `--action <get|set|clear>` 读取、写入或清理指定 `--url`/`--domain`/`--name` 的 Cookie。
     - `storage`：按 `--kind <local|session>` 与 `--action <get|set|remove|clear>` 读写页面 `localStorage` / `sessionStorage`。
   - **每源站细粒度能力策略（Per-Origin Capability Policy）**：`BrowserUseConfig.origin_policies` 支持按源站模式（精确源站、`*.example.com` 或 `*`）独立开关 `allow_read`、`allow_write`、`allow_upload`、`allow_download`、`allow_raw_cdp`、`allow_cookies`，按首条命中规则执行最小权限隔离。
   - **持久 CDP 会话池与完整交互原语**：复用 Tab 级 CDP WebSocket 会话，持续支持 `console`、`handle_dialog`、`hover`、`drag`、`select_option`、`upload_file`、`wait_for`、`eval`、`cdp` 与 React/`contenteditable` 兼容 `set_value`。

### 2.5 WebUI 启动引导与自动化页面（`web/`）

工具箱中的 `/automation` 和 `/remote-invoke` 是同级页面。Computer Use 与 Browser Use 是本机能力，无需登录 Sync 或启用 Remote Invoke 即可配置。远程调用仍受本机策略和调用方授权的双重限制。保留现有 `/api/remote-invoke/automation/*` 接口与存储格式。

- `web/src/api/remoteInvoke.ts`：扩展 `ComputerUseScope`、`BrowserUseScope`、`PermissionTarget`、`AppApprovalsSnapshot`（含 `pending?: string[]`）、`BrowserOriginPolicy`、`ComputerUseConfig`、`BrowserUseConfig`（含 `origin_policies` 与 `download_dir`）、`AbortStatus`、`CuaHelperStatus`（含 `automation_permission`）、`AgentMcpStatus`、`AutomationReplRequest`、`AutomationStatusReport.approvals`、`AutomationStatusReport.local_agents` 与 `setAutomationAppApproval`、`openAutomationPermission(id, target?)`、`getCuaHelperStatus`、`installCuaHelperApp`、`launchCuaHelperApp`、`runAutomationRepl`、`getAutomationAgents`、`registerAutomationAgents`、`uninstallAutomationAgents` 等自动化 API。
- `web/src/pages/Automation/index.tsx`：独立的 Computer Use & Browser Use 配置与权限体检面板（含接管态醒目告警横幅、Helper 权限列表和安装启动按钮、点击 `Authorize` 后立即刷新并短轮询（同时监听窗口回到焦点）自动收敛徽章到 `Granted` 且不覆盖未保存表单、**实时 `Pending App Approval Requests` 双主题警告卡片（支持一键 `Approve Always` / `Approve Session` / `Deny` 并即时刷新）**、在开启 `require_app_approval` 或 `takeover_active` 时每 4 秒静默轮询 `getAutomationStatus()` 不覆盖未保存表单、Esc 监听状态徽章、一键打开系统设置、刷新体检、紧急停止开关、App 放行/阻止列表、Per-App Approvals 管理卡片、速率限制/稳定等待/高危快捷键/按应用审批/物理 Esc 策略控件、受管浏览器启动与探测），严格遵守亮/暗双主题 Ant Design token 与 CSS 变量。
- `web/src/components/LocalAgentsMcpSection.tsx`：独立的 `Local Coding Agents (MCP)` 状态与一键 `Register to Local Agents` 组件（同时嵌入 `AutomationPanel` 与 `AutomationOnboardingModal`），展示已探测本机 Agent 的 MCP 注册状态与配置路径，支持全量一键注册与单 Agent 注册/移除，严格使用 Ant Design token 兼容亮/暗双主题并配齐双主题 Vitest 单元测试。
- `web/src/components/AutomationOnboardingModal.tsx` 在引导第一步复用同一份 Helper 体检与授权组件，支持暂不提醒、不再提示和本机 Agent MCP 注册。
- `web/src/pages/Settings/tabs/RemoteInvokeTab.tsx` 与配对审批组件：仅在配对审批和 Grant 编辑时配置各调用方的 `computer_use` 与 `browser_use` 访问级别。Remote Invoke 通过链接引导用户前往独立配置页。

### 2.6 P2 延期规划（明确边界）

以下能力明确归入 P2 后续迭代，不在本期承诺范围内：

1. **Windows / Linux 原生 Computer Use 后端**：当前保留 `ComputerBackend` trait 抽象与 `stub.rs` 明确平台错误提示，后续分别基于 Windows UI Automation + `SendInput` 与 Linux AT-SPI2 + X11/Wayland 补齐原生实现。

> 注：macOS 独立签名 `Bifrost Computer Use.app` TCC 载体 + 目标窗口或全屏发光边框/虚拟光标覆盖层，以及持久化跨调用 QuickJS JavaScript REPL（支持 `computer.*` + `browser.*` + `emitImage()` + MCP `--mode repl`）已在本期完成落地。

---

## 3. 依赖项

全部复用现有 workspace 依赖版本，不引入高风险重型依赖：

- `tokio`、`serde`、`serde_json`、`thiserror`、`tracing`、`parking_lot`、`chrono`、`base64`、`url`、`reqwest`
- `tokio-tungstenite = "0.26"`（原生 Rust CDP WebSocket 客户端）
- macOS 条件依赖：`core-foundation = "0.10"`、`core-foundation-sys = "0.8"` 及系统框架链接（`ApplicationServices`、`CoreGraphics`）

---

## 4. 验证方案

### 4.1 变更类型与验证路由

混合变更：Rust 后端/协议/CLI（新增 `bifrost-automation` + 修改 `bifrost-admin` / `bifrost-cli`）+ 前端 WebUI 行为与双主题 UI（`web/`）+ 设计文档 + `human_tests/`。

### 4.2 适用验证项

1. **单元测试**：
   - `crates/bifrost-automation`：AX 索引/Diff、快捷键解析、App 策略与分级鉴权、配置持久化、权限报告与深链、Mock `ComputerBackend` 完整调度、Mock WebSocket CDP 服务器全链路测试（`tabs` / `navigate` / `state` + AX Diff / `screenshot` / `click` / `type` / `set_value` / `press_key` / `scroll` / `eval` / `cdp`）。
   - `crates/bifrost-admin`：正交权限矩阵测试、`GrantPolicyStore` 持久化兼容测试、Executor `computer.use` / `browser.use` 分发与降权拒绝测试、Admin API 路由测试。
   - `crates/bifrost-cli`：CLI 参数解析与命令构建测试、MCP JSON-RPC `initialize` / `tools/list` / `tools/call` 单元测试、`remote doctor` 渲染测试。
2. **Rust 覆盖率与质量门禁**：
   - `make coverage-changed`（changed-lines >= 90%）
   - `cargo fmt --all -- --check`
   - `cargo clippy --workspace --all-targets --all-features -- -D warnings`
   - `cargo test --workspace --all-features`
   - `bash scripts/ci/local-ci.sh --skip-e2e`
3. **前端校验**：
   - `web/` 目录类型检查、lint、单测与 build，以及亮/暗双主题视觉验证。
4. **真实场景测试（`human_tests/`）**：
   - 新增 `human_tests/remote-computer-browser-use.md` 并同步 `human_tests/readme.md` 索引，逐条真实执行（真实权限检测、真实浏览器 CDP 操控、真实 CLI & MCP 协议调用、真实 Admin API & WebUI 双主题）。

### 4.3 Review/Fix/Test 两轮闭环方案

- **第 1 轮**：复核用户目标验证清单、`git status --short` + `git diff`，检查并发/锁/边界条件、单文件行数、跨平台 `cfg`、权限越权边界、绝对路径规范；发现问题即时修复并复跑对应单测与 `make coverage-changed`。
- **第 2 轮**：基于第 1 轮修复后的最新 `git diff` 与 `git diff --cached` 复查新风险、文档/README/human_tests 一致性，复跑完整 Rust/前端校验与真实场景回归。

---

## 5. 文档更新要求

- `design/remote-computer-browser-use.md`（本文档）
- `README.md`（补充 Remote Computer Use / Browser Use / MCP 能力说明）
- `human_tests/remote-computer-browser-use.md` 与 `human_tests/readme.md`
