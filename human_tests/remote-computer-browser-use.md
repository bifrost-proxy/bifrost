# Remote Computer Use & Browser Use 真实场景测试用例

## 功能模块说明

验证 Bifrost 本机及远程调用可用的 **Computer Use** 与 **Browser Use (Native CDP)** 能力，包括：
- 启动权限体检（macOS Accessibility / Screen Recording / Automation + 载体识别）与一键系统设置深链（dry-run 验证）
- CLI `bifrost remote doctor`、`bifrost remote setup`、`bifrost remote computer --local`、`bifrost remote browser --local`
- 标准 stdio MCP Server (`bifrost remote mcp`) 的 `initialize`、`tools/list`、`tools/call`（含截图 `image` block）
- 原生 Rust CDP 客户端连接真实 Chromium/Chrome/Edge 进程完成导航、AX 树提取与 Diff、截图、DOM 点击/设值/JS 执行
- 本地 Admin API (`/api/remote-invoke/automation/*`) 状态、配置持久化、紧急中止开关（AbortSwitch）与策略拒绝边界
- WebUI `工具箱 → 桌面与浏览器自动化` 中的 `Computer Use & Browser Use` 面板与启动引导弹窗在亮色/暗色双主题下可读性与交互验证

## 前置条件

1. 在项目根目录编译最新二进制：
   ```bash
   cargo build --bin bifrost
   ```
2. 使用隔离临时数据目录与非 9900 端口，并启用测试启动护栏：
   ```bash
   export BIFROST_DATA_DIR=./.bifrost-human-test-automation
   export BIFROST_DISABLE_TRAY=1
   export BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT=1
   export BIFROST_DISABLE_AUTOMATION_PROMPT=1
   ```
3. 准备可用的 Chromium 系浏览器（Google Chrome / Microsoft Edge / Chromium），用于在隔离 profile 与随机空闲 CDP 端口上执行真实 Browser Use 测试。

## 测试用例列表

### TC-RCB-01：权限体检与载体识别（`bifrost remote doctor`）
- **操作步骤**：
  1. 执行 `BIFROST_DATA_DIR=./.bifrost-human-test-automation ./target/debug/bifrost remote doctor`
  2. 执行 `BIFROST_DATA_DIR=./.bifrost-human-test-automation ./target/debug/bifrost remote doctor --json`
- **预期结果**：
  - 文本输出包含 `Bifrost Remote Automation Doctor`、当前平台、授权对象（macOS 为 `Bifrost Computer Use.app`）、Computer Use 权限项与 Browser Use (CDP) 区块。
  - JSON 输出为合法 JSON，包含 `permissions.platform`、`permissions.carrier`、`permissions.items`、`browser.endpoint`、`browser.installed_browsers`、`should_prompt_onboarding` 字段。

### TC-RCB-02：权限引导与配置持久化（`bifrost remote setup`）
- **操作步骤**：
  1. 执行 `BIFROST_DATA_DIR=./.bifrost-human-test-automation BIFROST_AUTOMATION_DRY_RUN_OPEN=1 ./target/debug/bifrost remote setup --open --dismiss --json`
  2. 检查 `./.bifrost-human-test-automation/automation.json` 内容。
  3. 执行 `BIFROST_DATA_DIR=./.bifrost-human-test-automation ./target/debug/bifrost remote setup --reset-onboarding --json`
- **预期结果**：
  - 第 1 步返回 `config.onboarding.dismissed == true` 且 `should_prompt_onboarding == false`，dry-run 下不弹出系统窗口。
  - `automation.json` 已原子落盘。
  - 第 3 步恢复 `config.onboarding.dismissed == false`。

### TC-RCB-03：真实 Browser Use (CDP) 全链路验证（导航 + AX 树 + Diff + 截图 + 点击 + 设值 + JS）
- **操作步骤**：
  1. 在本机启动一个临时本地 HTML 服务（提供含 `<input id="q">`、`<button id="go">` 和结果区 `<div id="out">` 的测试页面）。
  2. 使用隔离临时 profile 和独立空闲端口以 `--headless=new --remote-debugging-port=<PORT>` 启动本机 Chrome/Edge。
  3. 依次执行：
     - `bifrost remote browser --local --endpoint http://127.0.0.1:<PORT> status`
     - `bifrost remote browser --local --endpoint http://127.0.0.1:<PORT> tabs`
     - `bifrost remote browser --local --endpoint http://127.0.0.1:<PORT> navigate http://127.0.0.1:<HTML_PORT>/`
     - `bifrost remote browser --local --endpoint http://127.0.0.1:<PORT> state --include-screenshot`
     - `bifrost remote browser --local --endpoint http://127.0.0.1:<PORT> eval "document.title"`
     - `bifrost remote browser --local --endpoint http://127.0.0.1:<PORT> screenshot --output ./.bifrost-human-test-automation/page.png`
- **预期结果**：
  - `status` 返回 `connected: true` 且 `open_tabs >= 1`。
  - `state` 返回非空 `ax_text`（包含页面按钮与输入框角色/名称）与非空 `screenshot.data_base64`。
  - `eval` 返回测试页面真实标题。
  - `page.png` 存在且文件头为合法 PNG (`\x89PNG`)。

### TC-RCB-04：本地 Computer Use 只读观测与策略拒绝验证
- **操作步骤**：
  1. 执行 `bifrost remote computer --local status`
  2. 执行 `bifrost remote computer --local windows`
  3. 执行 `bifrost remote computer --local activate "1Password"`（验证默认敏感 App 黑名单拦截）
- **预期结果**：
  - `status` 返回 `enabled: true` 与完整权限报告。
  - `windows` 在 macOS 上返回可见窗口数组（JSON 格式）。
  - `activate "1Password"` 返回非零退出码，错误信息明确指出被本地 `computer_use` 策略拦截。

### TC-RCB-05：标准 MCP stdio Server (`bifrost remote mcp`) 协议验证
- **操作步骤**：
  1. 通过管道向 `bifrost remote mcp` 发送 3 条 NDJSON JSON-RPC 2.0 请求：`initialize`、`tools/list`、`tools/call`（`computer_status` 与 `browser_status`）。
- **预期结果**：
  - `initialize` 返回 `serverInfo.name == "bifrost-remote-automation"` 与 `capabilities.tools`。
  - `tools/list` 包含 `computer_state`、`computer_click`、`browser_state`、`browser_navigate`、`browser_cdp` 等专用工具。
  - `tools/call` 返回 `isError: false` 与合法 `content` 文本块。

### TC-RCB-06：Admin API 自动化状态、配置与紧急中止开关验证
- **操作步骤**：
  1. 使用临时数据目录与空闲端口（非 9900）启动 Bifrost：`BIFROST_DATA_DIR=./.bifrost-human-test-automation BIFROST_DISABLE_TRAY=1 BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT=1 BIFROST_DISABLE_AUTOMATION_PROMPT=1 ./target/debug/bifrost start -p <PORT> --no-system-proxy`
  2. 调用 `GET /_bifrost/api/remote-invoke/automation/status`
  3. 调用 `POST /_bifrost/api/remote-invoke/automation/abort`（`{"reason":"human test stop"}`），再调用 `POST /_bifrost/api/remote-invoke/automation/computer`（`{"command":"windows","args":{}}`）
  4. 调用 `POST /_bifrost/api/remote-invoke/automation/abort`（`{"reset":true}`）
- **预期结果**：
  - `GET /status` 返回 HTTP 200 与完整权限/浏览器/配置 JSON（即使未开启 Sync/Remote Invoke 也可用）。
  - 触发紧急中止后，后续 `/computer` 调用返回 HTTP 409 Conflict（`automation aborted`）。
  - 重置中止开关后恢复 `aborted: false`。

### TC-RCB-07：工具箱独立自动化入口与远程授权（亮色、暗色）
- **操作步骤**：
  1. 在浏览器打开 `/_bifrost/toolbox`，分别使用亮色和暗色主题。未登录 Sync 时点击「桌面与浏览器自动化」（Computer Use & Browser Use），刷新详情页并通过面包屑返回。
  2. 在有配对记录的测试环境中，打开旧链接 `/_bifrost/settings?tab=remote-invoke`。编辑设备授权，检查两项权限后取消。点击页面顶部的本机自动化链接。
  3. 使用未完成首次引导的测试配置打开页面，检查引导弹窗和浏览器扩展接入选项。关闭弹窗后检查桌面和浏览器配置。
- **预期结果**：
  - 两张卡片同级，`/_bifrost/automation` 可直接打开。工具箱保持选中，页面显示应用权限、应用名单、Browser Use (CDP) 连接状态、紧急停止和保存按钮。窄屏下操作按钮可见。
  - 旧链接仍进入 Remote Invoke，Grant 编辑器保留 Computer Use / Browser Use 授权下拉框。页面不再嵌入本机配置，顶部链接进入同一独立页面。
  - 启动引导独立展示系统权限和 Browser Extension Bridge，亮暗主题下状态标签与控件清晰可读。

### TC-RCB-08：内置本地扩展一键释放与 Codex 扩展协议兼容桥验证
- **操作步骤**：
  1. 在隔离临时目录执行 `BIFROST_DATA_DIR=./.bifrost-human-test-automation ./target/debug/bifrost remote doctor --json`，检查 `browser.extension` 字段。
  2. 通过 Admin API `POST /_bifrost/api/remote-invoke/automation/extension/open-dir`（`BIFROST_AUTOMATION_DRY_RUN_OPEN=1`）验证自动释放 `./.bifrost-human-test-automation/browser-extension/`（含 `manifest.json`、`background.js`、`README.txt`）。
  3. 验证 `node --check ./.bifrost-human-test-automation/browser-extension/background.js` 与 `manifest.json` 合法性。
- **预期结果**：
  - `browser.extension` 包含 `bifrost_extension_id`、`bifrost_extension_dir`、`codex_extension_installed`、`recommended_action`、`chrome_store_codex_url`、`edge_addons_codex_url`。
  - 释放的 `manifest.json` 为合法 MV3 且锁定扩展 ID，`background.js` 通过 Node 语法检查。

### TC-RCB-09：Computer Use P0/P1 加固、原生 AX 动作与远程 MCP 模式回归验证
- **操作步骤**：
  1. 执行 `bifrost remote computer --local state --query "Button" --max-depth 6 --max-nodes 200` 与 `bifrost remote computer --local screenshot --app Finder --output ./.bifrost-human-test-automation/finder.png`，检查返回的缩放比例元数据（`scale_x` / `scale_y` / `logical_width` / `logical_height` / `origin_x` / `origin_y`）。
  2. 验证高危快捷键拦截：`bifrost remote computer --local press-key Super+q`；验证会话级应用审批开关开启后的 `approve-app` / `deny-app` 流程。
  3. 验证新增 CLI 子命令参数解析与原生 AX 动作路由：`set-value`、`perform-action`、`perform-secondary-action`、`select-text`、`key-down`、`key-up`、`click --coordinate-space image --no-ax-press`、`drag --steps 8 --duration-ms 200 --coordinate-space logical`、`paste "hello" --html "<b>hello</b>" --markdown "**hello**"`。
  4. 通过管道向 `bifrost remote mcp` 发送 `tools/list`，确认返回所有新增 `computer_*` 与 `browser_*` 工具；向 `bifrost remote mcp --target <CLIENT_ID>`（或已连接的远端目标）发送 `tools/call` (`computer_screenshot`)，验证远端调用通过 Relay 返回原生 MCP `image` 内容块且不向 stdout 输出杂散文本。
  5. 检查 WebUI `工具箱 → 桌面与浏览器自动化` 中 `AutomationPanel` 的 Rate Limit、Post-Action Settle、Block High-Risk Shortcuts、Require Per-App Approval、Physical Esc Emergency Abort 控件及 `takeover_active` 告警横幅在亮/暗主题下可读且可持久化保存。
- **预期结果**：
  - `Super+q` 被 `block_high_risk_shortcuts` 策略拒绝并返回明确错误信息；`deny-app` 立即拦截后续目标应用操作。
  - 截图包含完整坐标映射元数据，CLI 与 MCP 工具清单覆盖全部 P0/P1 CUA 动作。
  - `bifrost remote mcp --target <CLIENT_ID>` 仅在 stdout 输出合法 JSON-RPC 2.0 NDJSON 响应，并将截图数据提升为 `{ "type": "image", "mimeType": "image/png", "data": "..." }`。
  - WebUI 策略项修改保存后刷新仍保持一致。

### TC-RCB-10：Browser Use Codex 对齐原语回归验证（选择器、悬停、拖拽、下拉、上传、弹窗、等待、控制台）
- **操作步骤**：
  1. 启动临时本地 HTML 测试页，包含 React/受控或标准 `<input id="q">`、`<div contenteditable="true" id="ed">`、`<select id="city">`、`<input type="file" id="up">`、触发 `alert()`/`prompt()` 的按钮、延迟出现 DOM 节点 `#ready` 的按钮、以及调用 `console.error("demo-err")` 的按钮。
  2. 以隔离 profile 与空闲端口启动本地 Chrome/Edge（`--remote-debugging-port=<PORT>`），依次执行：
     - `bifrost remote browser --local --endpoint http://127.0.0.1:<PORT> navigate http://127.0.0.1:<HTML_PORT>/ --wait-until domcontentloaded --timeout-ms 5000`
     - `bifrost remote browser --local --endpoint http://127.0.0.1:<PORT> state --query "city" --max-depth 8 --max-nodes 300`
     - `bifrost remote browser --local --endpoint http://127.0.0.1:<PORT> set-value --selector "#q" --value "bifrost-test"`
     - `bifrost remote browser --local --endpoint http://127.0.0.1:<PORT> hover --selector "#city"`
     - `bifrost remote browser --local --endpoint http://127.0.0.1:<PORT> select-option --selector "#city" --value "sg"`
     - `bifrost remote browser --local --endpoint http://127.0.0.1:<PORT> upload-file --selector "#up" --files ./.bifrost-human-test-automation/sample.txt`
     - `bifrost remote browser --local --endpoint http://127.0.0.1:<PORT> drag --from-selector "#src" --to-selector "#dst" --steps 6 --duration-ms 200`
     - `bifrost remote browser --local --endpoint http://127.0.0.1:<PORT> wait-for --selector "#ready" --timeout-ms 3000`
     - `bifrost remote browser --local --endpoint http://127.0.0.1:<PORT> handle-dialog --dismiss`（及带 `--prompt-text` 接受）
     - `bifrost remote browser --local --endpoint http://127.0.0.1:<PORT> console --level error --clear`
- **预期结果**：
  - `navigate --wait-until domcontentloaded` 等待页面就绪后返回。
  - `set-value --selector` 成功更新输入框并触发 `input`/`change` 事件；`select-option` 成功切换选中项；`upload-file` 使 `input.files.length == 1`。
  - `wait-for` 在 `#ready` 出现时返回成功；`handle-dialog` 正确处理活动 JS 弹窗；`console --level error` 返回捕获到的 `demo-err` 并在 `--clear` 后清空缓冲。

### TC-RCB-11：Computer Use P1 扩展原语与持久化每应用审批（Admin API + CLI + WebUI 双主题）
- **操作步骤**：
  1. 启动隔离临时 Bifrost 服务（非 9900 端口，开启测试护栏），依次验证新增 CUA CLI 参数与动作：
     - `bifrost remote computer --local launch-app com.apple.TextEdit`
     - `bifrost remote computer --local window-manage --app TextEdit --focus --x 120 --y 120 --width 800 --height 600`
     - `bifrost remote computer --local mouse-move --x 200 --y 200 --coordinate-space logical` 与 `mouse-move --dx 20 --dy -10 --relative`
     - `bifrost remote computer --local click --x 220 --y 190 --modifiers Super --modifiers Shift --duration-ms 120`
     - `bifrost remote computer --local scroll --direction down --unit page --pages 1.5` 与 `--unit pixel --amount 120`
     - `bifrost remote computer --local select-text --element-index 1 --text "demo" --selection-type cursor_after`
     - `bifrost remote computer --local screenshot --display-index 0 --output ./.bifrost-human-test-automation/display0.png`
  2. 验证持久化每应用审批 CLI 与 Admin API：
     - `bifrost remote computer --local approve-app Safari --mode always`
     - `bifrost remote computer --local approve-app Notes --mode session`
     - `bifrost remote computer --local deny-app Mail`
     - `bifrost remote computer --local clear-app-approval Mail`
     - 调用 `POST /_bifrost/api/remote-invoke/automation/approvals` 依次传入 `decision` 为 `always`、`session`、`deny`、`clear`、非法值（预期 HTTP 400），并对 `GET /_bifrost/api/remote-invoke/automation/approvals` 验证 HTTP 405。
  3. 在浏览器打开 `http://127.0.0.1:<PORT>/_bifrost/automation`，在亮色（Light）与暗色（Dark）双主题下操作 `Per-App Approvals (Always / Session / Deny)` 卡片：输入应用名分别点击 `Approve Always`、`Approve Session`、`Deny`，再点击标签右侧关闭按钮清除对应决策。
- **预期结果**：
  - 所有新增 CUA CLI 子命令与标志正确解析并分发至对应后端 op；`display0.png` 为合法 PNG 且与分屏敏感应用遮挡策略协同工作。
  - `GET /_bifrost/api/remote-invoke/automation/status` 中 `approvals` 精确反映 `always`、`session`、`denied` 数组；重启后 `always` 与 `denied` 仍保持持久化，`session` 自动清空。
  - WebUI 在亮/暗双主题下无硬编码亮色背景，绿/蓝/红三色标签清晰可读，增删决策后状态立即刷新一致。

### TC-RCB-12：Browser Use P1 原语（历史导航、Tab 激活、Markdown 提取、下载/Cookie/Storage、Shadow DOM/OOPIF、Per-Origin 策略与 MCP 全量工具）
- **操作步骤**：
  1. 启动临时本地 HTML 服务（提供含 Shadow DOM 按钮、延迟可见元素、同源/跨域 iframe、可下载链接及两页跳转链接的测试页），并在隔离 profile 与空闲端口启动本地 Chrome/Edge（`--remote-debugging-port=<PORT>`）。
  2. 依次执行：
     - `bifrost remote browser --local --endpoint http://127.0.0.1:<PORT> open-tab http://127.0.0.1:<HTML_PORT>/page2`
     - `bifrost remote browser --local --endpoint http://127.0.0.1:<PORT> activate-tab <TAB_ID>`
     - `bifrost remote browser --local --endpoint http://127.0.0.1:<PORT> back --tab-id <TAB_ID>`
     - `bifrost remote browser --local --endpoint http://127.0.0.1:<PORT> forward --tab-id <TAB_ID>`
     - `bifrost remote browser --local --endpoint http://127.0.0.1:<PORT> reload --ignore-cache --wait-until load --tab-id <TAB_ID>`
     - `bifrost remote browser --local --endpoint http://127.0.0.1:<PORT> extract-content --selector main --max-chars 4000 --tab-id <TAB_ID>`
     - `bifrost remote browser --local --endpoint http://127.0.0.1:<PORT> cookies --action set --name demo_sid --value v1 --url http://127.0.0.1:<HTML_PORT>/ --tab-id <TAB_ID>` 后执行 `--action get` 与 `--action clear`
     - `bifrost remote browser --local --endpoint http://127.0.0.1:<PORT> storage --kind local --action set --key theme --value dark --tab-id <TAB_ID>` 后执行 `--action get`、`--action remove --key theme`、`--action clear`
     - `bifrost remote browser --local --endpoint http://127.0.0.1:<PORT> downloads --download-dir ./.bifrost-human-test-automation/downloads --wait-ms 2000 --tab-id <TAB_ID>`
  3. 在 `./.bifrost-human-test-automation/automation.json` 配置 `browser_use.origin_policies`（对目标 origin 设 `allow_cookies: false` 或 `allow_raw_cdp: false`），复测对应 `cookies` / `cdp` 命令验证策略拒绝。
  4. 通过管道向 `bifrost remote mcp` 发送 `tools/list`，核对全部新增工具（`computer_launch_app`、`computer_mouse_move`、`computer_window_manage`、`computer_clear_app_approval`、`browser_activate_tab`、`browser_back`、`browser_forward`、`browser_reload`、`browser_extract_content`、`browser_downloads`、`browser_cookies`、`browser_storage`）均存在于 schema 中。
- **预期结果**：
  - `activate-tab`、`back`、`forward`、`reload` 均成功驱动浏览器历史与焦点切换。
  - `extract-content` 返回规整 Markdown 正文且长度不超过 `--max-chars`。
  - `cookies` 与 `storage` 完整验证读写删除周期；`downloads` 返回下载目录配置与下载条目状态。
  - Per-Origin 策略拒绝受限操作并返回明确 `policy denied` 错误。
  - `bifrost remote mcp` 的 `tools/list` 完整包含所有新增 CUA/BUA 工具及其参数字段。

### TC-RCB-13：Computer Use 进阶原语（分段拖拽、剪贴板、已安装应用、窗口动作、AX 感知稳定等待、批处理与实时待审授权流）
- **操作步骤**：
  1. 启动隔离临时 Bifrost 服务（非 9900 端口，开启测试护栏），依次验证新增 CUA CLI 子命令与标志：
     - `bifrost remote computer --local apps --include-installed`
     - `bifrost remote computer --local state --app TextEdit --include-document-text`
     - `bifrost remote computer --local screenshot --all-displays --output ./.bifrost-human-test-automation/all-displays.png`
     - `bifrost remote computer --local window-manage --app TextEdit --action minimize`（以及 `--action fullscreen`、`--action close` 校验）
     - `bifrost remote computer --local clipboard-set "bifrost-clip" --html "<b>bifrost-clip</b>" --markdown "**bifrost-clip**"` 后执行 `bifrost remote computer --local clipboard-get`
     - 分段拖拽闭环：`bifrost remote computer --local drag-start --x 200 --y 200 --coordinate-space logical` → `drag-move --x 260 --y 240 --steps 6 --duration-ms 120` → `drag-end --x 320 --y 280`
     - 多步批处理：`bifrost remote computer --local batch --steps '[{"command":"status","args":{}},{"command":"clipboard_get","args":{}}]'` 及带 `--continue-on-error` 与非法 JSON `--steps "{bad"` 拒绝校验
  2. 验证实时 Pending App Approval WebUI 交互流：
     - 在 WebUI `http://127.0.0.1:<PORT>/_bifrost/automation` 开启 `Require Per-App Approval`，保持页面打开不手动点击刷新。
     - 通过 API 或 CLI 触发对未批准应用的控制操作：`POST /_bifrost/api/remote-invoke/automation/computer`（`{"command":"activate","args":{"app":"TextEdit"}}`），观察返回 HTTP 403 且 `GET /_bifrost/api/remote-invoke/automation/status` 中 `approvals.pending` 包含 `"textedit"`。
     - 等待 WebUI 4 秒自动轮询出现 `Pending App Approval Requests` 警示卡片，分别在亮色（Light）与暗色（Dark）主题下检查对比度，然后点击该行 `Approve Session` / `Approve Always` / `Deny` 按钮。
  3. 核对主动 Esc 吞噬与原生桌面接管 HUD 状态：操控期间确认 `abort.takeover_active == true`，触发物理 `Esc` 后立即进入 `aborted: true` 且不向目标窗口透传 `Esc` 键。
- **预期结果**：
  - `apps --include-installed` 同时返回运行中与已安装应用；`state --include-document-text` 返回完整文档正文；`screenshot --all-displays` 写出合法多屏拼合 PNG。
  - `clipboard-set` / `clipboard-get` 完整回环读写纯文本与富文本类型；`drag-start`/`drag-move`/`drag-end` 顺序维持拖拽句柄并平滑释放。
  - `batch` 顺序返回每步结果并在非法 `--steps` JSON 时立即返回错误。
  - WebUI 无需手动刷新即在 4 秒内弹出 `Pending App Approval Requests` 卡片；点击审批按钮后 `approvals.pending` 立即清空并移入对应已批/拒绝分组，且后台轮询不清空用户正在编辑的策略输入框。

### TC-RCB-14：Browser Use 进阶原语（OOPIF 全交互、遮挡/动画可操作性、Readability+表格提取、视口/PDF/网络响应等待、Profile/Tab 认领、历史与批处理）
- **操作步骤**：
  1. 启动临时本地 HTML 服务（提供含跨域 OOPIF 表单、CSS 动画/遮挡浮层按钮、含 `<article>` 与 `<table>` 的新闻正文页、触发 `/api/demo-data` 返回 JSON 的按钮以及可下载文件的测试页），并以隔离 profile 与空闲端口启动本地 Chrome/Edge（`--remote-debugging-port=<PORT>`）。
  2. 依次执行：
     - `bifrost remote browser --local --endpoint http://127.0.0.1:<PORT> profiles`
     - `bifrost remote browser --local --endpoint http://127.0.0.1:<PORT> open-tab http://127.0.0.1:<HTML_PORT>/` 并获取 `<TAB_ID>`
     - Tab 认领周期：`claim-tab <TAB_ID>` → `tabs --claimed-only` → `release-tab <TAB_ID>` → 重新 `claim-tab <TAB_ID>`
     - `set-viewport --width 390 --height 844 --device-scale-factor 3 --mobile --color-scheme dark --tab-id <TAB_ID>` 后执行 `set-viewport --reset --tab-id <TAB_ID>`
     - Readability 与表格提取：`extract-content --tab-id <TAB_ID>`（默认 `main_only: true` 过滤导航噪点并保留 Markdown 表格）与 `extract-content --full-page --tab-id <TAB_ID>`
     - 遮挡可操作性检查：对被浮层遮挡的按钮执行 `click --selector "#covered-btn" --tab-id <TAB_ID>` 验证遮挡拦截，再执行 `click --selector "#covered-btn" --force --tab-id <TAB_ID>` 验证旁路成功；验证 OOPIF 内按钮/输入框的 `state` + `click`/`set-value` 闭环
     - `wait-for-response --url-pattern "/api/demo-data" --status 200 --include-body --timeout-ms 5000 --tab-id <TAB_ID>`
     - `print-pdf --landscape --no-background --paper-width 8.5 --paper-height 11 --output ./.bifrost-human-test-automation/page.pdf --tab-id <TAB_ID>`
     - `history --limit 20 --tab-id <TAB_ID>`
     - `batch --steps '[{"command":"tabs","args":{"claimed_only":true}},{"command":"history","args":{"limit":5}}]' --continue-on-error`
     - `finalize-tabs` 清理已认领标签页
  3. 通过管道向 `bifrost remote mcp` 发送 `tools/list`，核对全部新增 MCP 工具（`computer_drag_start`、`computer_drag_move`、`computer_drag_end`、`computer_clipboard_get`、`computer_clipboard_set`、`computer_batch`、`browser_set_viewport`、`browser_print_pdf`、`browser_wait_for_response`、`browser_profiles`、`browser_claim_tab`、`browser_release_tab`、`browser_finalize_tabs`、`browser_history`、`browser_batch`）及其参数字段均存在。
- **预期结果**：
  - `profiles` 返回本机已发现 Chromium Profile 列表；`tabs --claimed-only` 仅返回已认领标签页；`finalize-tabs` 收尾已认领标签页且不误关未认领标签页。
  - `set-viewport` 切换视口与 `prefers-color-scheme: dark` 并在 `--reset` 后恢复默认。
  - `extract-content` 默认返回 Readability 提纯正文及合法 Markdown `| ... |` 表格，`--full-page` 返回整页内容。
  - 被遮挡元素未传 `--force` 时返回明确遮挡错误，传 `--force` 后成功触发；OOPIF 子文档元素可通过统一索引交互。
  - `wait-for-response` 命中 `/api/demo-data` 并返回状态码 200 与响应体；`page.pdf` 存在且文件头为合法 PDF（`%PDF-`）；`history` 返回导航条目；`batch` 顺序返回各步结果；MCP `tools/list` 完整覆盖全部新增 CUA/BUA 工具且 `browser_print_pdf` 载荷不被误提升为 MCP `image` 块。

### TC-RCB-15：持久化 JavaScript REPL 会话、正交双权限门禁与 MCP `--mode repl` 精简模式验证
- **操作步骤**：
  1. 执行 `bifrost remote repl --local --docs all` 与 `bifrost remote repl --local --docs computer`，验证按需文档输出。
  2. 在隔离临时 Bifrost 服务（非 9900 端口）上通过 Admin API 连续调用 `POST /_bifrost/api/remote-invoke/automation/repl`：
     - 第 1 次：`{"session_id":"demo","code":"globalThis.counter = 41; computer.status().enabled"}`
     - 第 2 次：`{"session_id":"demo","code":"globalThis.counter + 1"}`（验证跨调用持久化状态）
     - 第 3 次：`{"session_id":"demo","reset":true,"code":"typeof globalThis.counter"}`（验证 `--reset` 清空 VM 状态）
     - 第 4 次：`{"session_id":"demo","close":true}`（验证释放会话）
     - 并调用 `GET /_bifrost/api/remote-invoke/automation/repl/docs` 与 `GET /_bifrost/api/remote-invoke/automation/repl`（预期 HTTP 405）。
  3. 测试 CLI `--code`、`--file <PATH>`、标准输入管道（`printf '6 * 7' | ./target/debug/bifrost remote repl --local --session cli-demo`）与 `--close`。
  4. 通过管道向 `bifrost remote mcp --mode repl` 发送 `tools/list` 与 `tools/call`（`automation_repl` 与 `automation_docs`），再测试返回 `images: [{ mime_type, data_base64 }]` 时的多图 MCP `image` 内容块提升。
  5. 验证 E2EE Remote Invoke Executor 对 `command == "repl"` 同时强制执行 `computer_use` 与 `browser_use` 正交双权限（如 `computer_use=observe, browser_use=control` 允许 `computer.status()` 拒绝 `computer.click()`）。
- **预期结果**：
  - 同一 `session_id` 在连续求值间保留全局状态，`--reset` 后重新初始化，`--close` 后安全释放；`--code`、`--file` 与 stdin 三种输入模式均返回合法 JSON。
  - `bifrost remote mcp --mode repl` 的 `tools/list` 精确仅返回 4 个工具（`automation_repl`、`automation_docs`、`computer_status`、`browser_status`），`--mode full` 包含 `automation_repl`、`automation_docs` 及全量 `computer_*` / `browser_*` 工具。
  - `emitImage(...)` 产出的每一项均被提升为独立 MCP `{ "type": "image", "data": ..., "mimeType": ... }` 块，且 JSON 文本摘要中不再冗余包含原始 base64 字符串。
  - Executor 严格校验两个正交权限，越权操作立即被拒绝。

### TC-RCB-16：`Bifrost Computer Use.app` Helper 安装启动、TCC 载体与全屏接管覆盖层验证
- **操作步骤**：
  1. 在隔离临时数据目录执行 `BIFROST_DATA_DIR=./.bifrost-human-test-automation BIFROST_AUTOMATION_DRY_RUN_OPEN=1 ./target/debug/bifrost remote setup --install-helper --launch-helper --json`。
  2. 通过隔离运行中的临时 Bifrost 实例调用 Admin API：
     - `GET /_bifrost/api/remote-invoke/automation/helper/status`
     - `POST /_bifrost/api/remote-invoke/automation/helper/install`
     - `POST /_bifrost/api/remote-invoke/automation/helper/launch`
     - `POST /_bifrost/api/remote-invoke/automation/helper/status`（预期 HTTP 405）与 `GET /_bifrost/api/remote-invoke/automation/helper/install`（预期 HTTP 405）。
  3. 检查快速入口识别：`argv[0]` 为 `BifrostComputerUse` 或 `bifrost __cua-helper [--data-dir <PATH>]` 在 clap 解析前即分流至 macOS helper 主循环（非 macOS 返回明确不支持错误并退出码 1）。
  4. 在浏览器打开 `http://127.0.0.1:<PORT>/_bifrost/automation` 与首次启动引导弹窗，在亮色（Light）和暗色（Dark）双主题下检查 `Bifrost Computer Use.app Helper (TCC + Overlay)` 卡片的 `Installed / Running / TCC Ready` 状态标签与一键 `Install & Launch Helper App` 按钮。
- **预期结果**：
  - `GET /helper/status` 返回完整状态 JSON（`installed`、`app_path`、`bundle_id`、`signed`、`running`、`accessibility_trusted`、`screen_recording_granted`、`overlay_available`）。
  - macOS 下安装流程创建并签名 `Bifrost Computer Use.app` 载体包（解耦终端 TCC 身份并支持全屏发光接管边框与虚拟光标）；Admin API 错误方法返回 HTTP 405。
  - WebUI `AutomationPanel` 与 `AutomationOnboardingModal` 在亮/暗双主题下均使用 Ant Design token 渲染，状态标签对比度清晰，点击 `Install & Launch Helper App` 后完成安装启动并自动刷新状态。

### TC-RCB-17：CUA/BUA/REPL/MCP 异常保真度、反黑箱状态透出与紧凑 Token 契约回归验证
- **操作步骤**：
  1. **CUA 防吞错与紧凑状态**：
     - 执行 `bifrost computer status` 与 `bifrost computer status --verbose`，对比响应体积（默认紧凑视图不含 `local_agents` 与重复审批数组）。
     - 执行 `bifrost computer state --app NonExistentAppXYZ999` 与 `bifrost computer window-manage --window-id 99999999 --focus`，确认返回非零退出码与结构化 JSON 错误（`APP_NOT_FOUND` / `WINDOW_NOT_FOUND` / `SCREEN_LOCKED`），不回退前台窗口。
     - 执行 `bifrost computer batch --steps '[{"command":"status"},{"command":"activate","args":{"app":"NonExistentAppXYZ999"}},{"command":"apps"}]'`，验证非零退出码、stderr 返回 `BATCH_PARTIAL_FAILURE` 且 stdout 包含 `failed_index: 1`、`completed: 1`、`skipped_indices: [2]`。
  2. **BUA 反黑箱、防吞错与故障诊断**：
     - 在隔离 Chrome 与本地测试页上验证：
       - `bifrost browser --endpoint $EP status` 默认紧凑视图（含 `headless`，不含商店 URL/`local_agents`）。
       - `navigate` 重定向页返回最终 `url`、`redirected_from` 与 `title`。
       - `state` 默认省略冗长 `snapshot`（`--include-snapshot` 按需返回）；`extract-content` 默认仅返回 `markdown` 且过滤 `display:none` 隐藏文本（`--format text|both` 按需切换）。
       - `scroll --selector "#does-not-exist"` 返回 `ELEMENT_NOT_FOUND`（exit 4）；合法滚动返回 `scroll_x`/`scroll_y`/`at_top`/`at_bottom`。
       - `click --selector "#occluded-btn"` 返回 `ELEMENT_OCCLUDED` + `occluded_by` + `--force` 自救提示；`type-text --selector "#disabled-input"` 返回 `ELEMENT_DISABLED`；`claim-tab nonexistent` 返回 `TAB_NOT_FOUND`；跨域 iframe 未命中时在 `details.cross_origin_iframes` 显式透出。
       - `wait-for --selector "#hidden-div" --timeout-ms 400` 返回 `WAIT_TIMEOUT`（exit 5）并注明 `selector_found: true, selector_visible: false`；`wait-for-response` 超时返回 `RESPONSE_TIMEOUT` 与 `recent_requests`。
       - `screenshot --output ...` 返回 `coordinate_space: "css_viewport"`、`device_pixel_ratio`、`logical_width`/`logical_height`；`eval` 抛错返回紧凑 `JS_EVAL_ERROR`（无 `objectId`/`scriptId`）；`batch` 中途失败返回非零退出码且 `completed` 仅计成功步。
  3. **REPL 与 MCP 保真度及 Token 护栏**：
     - `bifrost repl --code "browser.tabs().tabs.length"` 首轮默认不注入 `api_docs`（传 `--include-docs` 按需注入）；运行时异常返回 `REPL_RUNTIME_ERROR` 并保留最多 10 条前置 `logs` 与最多 5 帧 `stack`；语法错返回 `REPL_SYNTAX_ERROR`（exit 2）。
     - 通过 MCP stdio 调用 `browser_print_pdf` 验证 PDF 自动落盘仅返回 `saved_to` + `byte_length`（不再把 raw Base64 塞入文本块）；调用失败的 `browser_batch` 验证 `isError: true`；对点击后自移除元素复用旧 `element_index` 验证返回 `STALE_ELEMENT_REF` 与重刷 `state` 引导。
- **预期结果**：
  - 全部 25+ 组故障注入与黑箱探测用例 100% 通过；所有 CLI/MCP/Admin/Relay 错误均以紧凑结构化 JSON 透传（含稳定 `error_code` 与 `hint`，无 `Error: Config error:` 双重包装），且单轮会话回包 Token 较改造前大幅瘦身。


### TC-RCB-18：Browser Use CodexCompat 协议修复与全量 BUA 工具回归验证
- **原 Bug 复现背景**：
  - 旧版 CodexCompat 协议实现在 `attach` 中误传 `networkPolicy: { "rules": [] }`（应为 `{ "constraints": [] }`）且吞掉 `attach` 失败错误导致后续 `executeCdp` 全报 `Debugger unattached`；`executeCdp` 与 `activateTab` 误传 `params`（应为 `commandParams`）；既有用户标签页未先调用 `claimUserTab`；`closeTab` 误发 `finalizeTabs { tabIds }`（单标签页关闭应发 `executeCdp("Page.close", commandParams: {})`，`finalizeTabs` 应传 `keep` 数组并轮换 `turn_id`）；`open_tab` 未对 `createTab` 返回的 `about:blank` 导航；未解析 Codex `onCDPEvent` 通知；未回复独立模式心跳 `ping`；扩展通道下 `scroll` 触发 10s `mouseWheel` 超时、`upload_file` 触发 `-32000 Not allowed`。
- **操作步骤**：
  1. 编译最新二进制 `cargo build --bin bifrost`，确认不触碰正式 9900 端口。
  2. 运行严格模拟真实 Codex 扩展 `background.js` 线协议的自动化集成测试：`cargo test -p bifrost-automation codex_compat_tests`，验证拒绝旧错误字段并无错通过全量 BUA 工具。
  3. 通过安装有 OpenAI Codex 扩展的真实 Microsoft Edge 连接到隔离数据目录 `./.bifrost-human-test-automation` 下的最新 `bifrost remote browser-host --codex-compat --data-dir ./.bifrost-human-test-automation`（不重启 Edge、不触碰 9900 端口），依次执行：
     - `bifrost remote browser --local status`、`tabs`、`profiles`
     - `bifrost remote browser --local open-tab https://www.google.com` 并记录临时 `<G_TAB>`
     - `activate-tab <G_TAB>`、`navigate https://www.google.com --tab-id <G_TAB> --wait-until load`、`wait-for --selector "textarea[name=q], input[name=q]" --tab-id <G_TAB>`
     - `state --include-screenshot --tab-id <G_TAB>`、`extract-content --tab-id <G_TAB>`
     - `hover`、`click`、`type-text "你好"`、`set-value --value "你好"`、`press-key Enter`、`wait-for --text "你好"`、`scroll --direction down --amount 400`、`eval`、`screenshot --output ./.bifrost-human-test-automation/google-nihao.png`、`cookies`（`set`/`get`/`clear`）
     - 启动临时本地 HTML 服务并打开临时 `<L_TAB>`，执行 `scroll`（验证 `scrollY` 增长）、`select-option`、`drag`、`upload-file`（验证 `DataTransfer` 回退使 `input.files.length == 1`）、`storage`（`set`/`get`/`remove`）、`batch`（含 `console`、`wait_for_response` 与 `downloads`，验证真实 `onCDPEvent` 实时消费）、通过 `bifrost remote repl --local` 验证 `handle_dialog`（`prompt` 弹窗捕获与接受）和 `finalize_tabs`（轮换 `turn_id` 后下一轮 `eval` 仍成功）、`back`/`forward`/`reload`/`history`、`set-viewport`（含 `--reset`）、`print-pdf --output ./.bifrost-human-test-automation/lab.pdf`、`cdp`、`claim-tab`/`release-tab`、`bifrost remote mcp --local`（`browser_status` + `browser_eval`）
     - 仅执行 `close-tab <G_TAB>` 与 `close-tab <L_TAB>` 清理临时测试标签页，确认用户原有标签页数量与内容不受影响。
- **预期结果**：
  - `codex_compat_tests` 全绿通过，严格校验拒绝 `networkPolicy.rules`、`executeCdp.params`、无 `keep` 的 `finalizeTabs` 及复用已结束 `turn_id`。
  - `status` 返回 `connected: true`、`connection_mode: "codex_extension"`。
  - Google 搜索 `"你好"` 完整到达搜索结果页（标题含 `"你好"`），`scroll` 在毫秒级完成且 `window.scrollY > 0`，`google-nihao.png` 含合法 PNG 头（`\x89PNG`），`lab.pdf` 含合法 PDF 头（`%PDF-`）。
  - `upload-file` 成功附加本地文件（`input.files.length == 1`），`console` / `wait_for_response` / `handle_dialog` 通过真实 `onCDPEvent` 完整闭环，`finalize_tabs` 关闭临时标签页后下一轮调用仍正常。
  - 仅临时测试标签页被关闭，原有浏览器标签页及原 `browser-host` 连接状态恢复如初。

### TC-RCB-19：顶层本机优先 CLI、本机 Coding Agent MCP 自动探测/幂等注册、跨设备 MCP `list_devices` 与三套高召回 Skills 验证
- **操作步骤**：
  1. 使用隔离临时 HOME 与临时数据目录（严禁触碰真实 `~/.codex` / `~/.trae` / `~/.claude.json`）：
     ```bash
     export ISO_HOME=./.bifrost-human-test-automation/fake-home
     mkdir -p "$ISO_HOME/.codex" "$ISO_HOME/.trae" "$ISO_HOME/.trae-cn" "$ISO_HOME/.cursor" "$ISO_HOME/.config/opencode"
     printf '# keep my comment\nmodel = "o3"\n\n[mcp_servers.github]\ncommand = "npx"\nargs = ["-y", "github-mcp"]\n' > "$ISO_HOME/.codex/config.toml"
     printf '# traex comment\nprofile = "default"\n' > "$ISO_HOME/.trae/traecli.toml"
     printf '{"theme":"dark","mcpServers":{"keep":{"command":"node","args":["a.js"]}}}\n' > "$ISO_HOME/.claude.json"
     printf '{"$schema":"https://opencode.ai/config.json","mcp":{"other":{"type":"local","command":["echo","ok"]}}}\n' > "$ISO_HOME/.config/opencode/opencode.json"
     ```
  2. 零守护进程/零 Relay 状态下直接运行顶层本机优先命令：
     - `BIFROST_DATA_DIR=./.bifrost-human-test-automation BIFROST_AGENT_HOME_DIR="$ISO_HOME" ./target/debug/bifrost browser status`
     - `BIFROST_DATA_DIR=./.bifrost-human-test-automation BIFROST_AGENT_HOME_DIR="$ISO_HOME" ./target/debug/bifrost computer status`
     - `BIFROST_DATA_DIR=./.bifrost-human-test-automation ./target/debug/bifrost repl --session local-demo --code '21 * 2'`
  3. 验证 `bifrost install-mcp` 干跑、幂等注册、模式切换与卸载：
     - `BIFROST_AGENT_HOME_DIR="$ISO_HOME" ./target/debug/bifrost install-mcp --dry-run --json`（确认不落盘）
     - 连续执行两次 `BIFROST_AGENT_HOME_DIR="$ISO_HOME" ./target/debug/bifrost install-mcp --json`（第 1 次 `installed`，第 2 次 `unchanged`；核对 Codex/TraeX TOML 注释与 `mcp_servers.github` 完好、Claude Code `theme`/`keep` 完好、OpenCode `mcp.bifrost` 为 `type: "local"` 数组命令）
     - 执行 `BIFROST_DATA_DIR=./.bifrost-human-test-automation BIFROST_AGENT_HOME_DIR="$ISO_HOME" ./target/debug/bifrost remote doctor` 验证输出包含 `Local Coding Agents (MCP):` 与 `[MCP OK]`
     - 执行 `BIFROST_AGENT_HOME_DIR="$ISO_HOME" ./target/debug/bifrost install-mcp --uninstall --json`（验证仅移除 `bifrost` 条目，原有配置与注释全部保留）
     - 执行 `BIFROST_DATA_DIR=./.bifrost-human-test-automation BIFROST_AGENT_HOME_DIR="$ISO_HOME" ./target/debug/bifrost remote setup --install-agents --json` 与 `--uninstall-agents --json`
  4. 验证顶层 `bifrost mcp --mode repl` 的 `tools/list`（含 5 工具：`list_devices`、`automation_repl`、`automation_docs`、`computer_status`、`browser_status`）、`list_devices` 调用、`device: "local"` 路由以及缺失远端设备时的自愈提示（含 `Next step:` 与 `list_devices` / `bifrost remote conn up`）。
  5. 验证升级后的 `bifrost install-skill --with-mcp`：
     - `BIFROST_INSTALL_SKILL_SOURCE=embedded BIFROST_AGENT_HOME_DIR="$ISO_HOME" ./target/debug/bifrost install-skill --tool all --with-mcp -y`
     - 检查 `$ISO_HOME/.agents/skills/`、`$ISO_HOME/.claude/skills/`、`$ISO_HOME/.codex/skills/`、`$ISO_HOME/.trae/skills/`、`$ISO_HOME/.cursor/skills/`、`$ISO_HOME/.config/opencode/skills/` 下均包含 `bifrost/SKILL.md`、`bifrost-browser-use/SKILL.md`、`bifrost-computer-use/SKILL.md`，且 Codex/Claude 等配置中已自动注册 `bifrost` MCP。
  6. 在隔离端口（非 9900）启动临时 Bifrost 实例（设置 `BIFROST_AGENT_HOME_DIR="$ISO_HOME"` 与完整测试护栏），依次调用 Admin API：
     - `GET /_bifrost/api/remote-invoke/automation/agents`
     - `POST /_bifrost/api/remote-invoke/automation/agents/uninstall`（`{"agents":["codex"]}`）
     - `POST /_bifrost/api/remote-invoke/automation/agents/register`（`{"mode":"repl"}`）
     - 验证 WebUI `LocalAgentsMcpSection`、`AutomationPanel` 与 `AutomationOnboardingModal` 在亮色/暗色双主题下渲染正常且一键 `Register to Local Agents` 可用。
- **预期结果**：
  - 顶层 `bifrost browser`/`computer`/`repl`/`mcp` 在未启动代理守护进程且无 Relay 配对时直接返回本机合法 JSON，输出无杂散日志/更新提示。
  - `install-mcp` 与 `remote setup --install-agents/--uninstall-agents` 对 7 个 Agent 配置实现严格幂等合并与无损卸载，原有用户注释、字段与 sibling MCP 服务器 100% 保留。
  - `bifrost mcp --mode repl` 的 `tools/list` 精确暴露 5 个工具（所有自动化工具含可选 `device` 与 `target` 参数），`list_devices` 返回本机就绪态与远端列表，异常路径附带可执行自愈指引。
  - `install-skill --with-mcp` 将三套技能完整写入 6 个标准 Agent skills 目录并同步完成 MCP 注册。
  - Admin API `/agents` 读写准确，WebUI 双主题 Vitest 单测全部通过。

### TC-RCB-20：CUA / BUA / REPL / MCP 0.0.218 审计与全场景极限压测缺陷全量回归验证（BUG-01..BUG-17 与高危热键策略）
- **原 Bug 复现背景**：
  - 审计缺陷 `BUG-01`..`BUG-09`：`CodexCompat` 下 `handle-dialog` / `close-tab` 重复发送 `attach`/`claimUserTab` 触发扩展 `executeScript` 清理死锁（BUG-01）；`cookies --action clear` 缺少 `--name` 时忽略 `--url`/`--domain` 误调 `Network.clearBrowserCookies({})`（BUG-02）；`"Detached while handling command."` / `"Target closed"` 未触发扩展会话重附着重试（BUG-03）；`state` diff 仍返回完整 `snapshot` 且 MCP `format_mcp_tool_content` 重复输出 `ax_text` + 冗余 `snapshot`（BUG-04）；`browser drag` 在隐藏/锁屏页缺少 DOM/HTML5 拖拽兜底（BUG-05）；`downloads --download-dir` 扩展模式静默失效且二次查询遗忘目录（BUG-06）；`querySelectorDeep` 不穿透同源 `iframe.contentDocument`（BUG-07）；macOS 15+/26 截屏走 `CGWindowListCreateImage` 触发 ~1s WindowServer 像素读取卡顿（BUG-08）；QuickJS 持久 REPL 跨轮顶层 `const`/`let` 重声明报 `SyntaxError`（BUG-09）；`policy.rs:74` 高危热键注释与 `Shift+Cmd+Delete` 实现不一致。
  - 高密度压测新发现缺陷 `BUG-10`..`BUG-17`：跨域 OOPIF 与三层 `Shadow -> iframe -> Shadow` 通过 `--element-index` 点击时未在 `scrollIntoView` 后重测父 iframe 实时视口偏移或未沿 `win.parent` 累计同源 iframe 偏移（BUG-10）；Direct CDP headless `scroll` 被 compositor 静默丢弃且 CLI/MCP 缺少 `--selector`（BUG-11）；遮挡按钮 `click --force` 仍发坐标点击被遮罩层截获（BUG-12）；`browser press-key` CLI/MCP 缺少 `--selector`（BUG-13）；`browser batch` 未向子步骤透传顶层 `endpoint`/`tab_id`（BUG-14）；`computer batch` 缺少顶层 `ok` 布尔字段（BUG-15）；CUA `key_down`/`drag_start` 急停释放不完整（BUG-16）；锁屏时 MCP 误提示 `--install-helper`（BUG-17）。
- **操作步骤**：
  1. 在隔离独立 Headless Chrome（Direct CDP）与隔离临时数据目录（`CodexCompat` 真实 Edge，不触碰 9900 端口与已有用户标签页）使用新编译 `./target/debug/bifrost` 执行全量无破坏压测：
     - **Track 1（Direct CDP 39 子命令 + 20 轮持久 REPL 压测）**：三层嵌套 `Shadow -> iframe -> Shadow`（`--selector` + `--element-index`）、跨源 OOPIF（`set-value`/`type-text`/`click` 屏下自动滚入）、遮挡按钮 `click` 拒控与 `click --force` 直达 DOM 点击、Direct CDP 容器/窗口 `scroll --selector`、`press-key --selector`、多文件上传、HTML5 Kanban 拖拽重排、并发 `wait-for-response --include-body`、全部 4 类真实弹窗（`alert` / `confirm` accept & dismiss / `prompt`）、自定义 `--download-dir` 磁盘校验、`cookies` 护栏、`storage`、`set-viewport`、`screenshot`/`print-pdf`、`console`、12 步 `batch`（含 `--endpoint` 继承与 `stop-on-error`）、原始 `cdp`、20 轮持久 REPL 压测（含 `const`/`let` 重声明、`await`、`try/catch`、`emitImage`、`--reset`/`--close`）。
     - **Track 2（`CodexCompat` 真实 Edge + 10 轮极速压测）**：复杂 SPA + Shadow/同源 iframe + 隐藏页 hover/drag DOM 兜底 + 多文件 DataTransfer 上传 + `wait-for-response` + `downloads` 降级诊断 + 10 轮连续 `openTab -> state -> diff -> eval -> closeTab` 压测，并核验 `before_ids == after_ids`。
     - **Track 3（MCP 双模式全矩阵）**：`--mode repl` 5 工具与 4 类文档 + `emitImage` 原生 `ImageContent` 提升；`--mode full` 校验全部 73 个工具 Schema 合法性并逐一调用所有 `browser_*` 与安全 `computer_*` 工具，核验 `state` diff 无重复 `ax_text`/无冗余 `snapshot` 及锁屏解锁引导文案。
     - **Track 4（CUA 31 子命令活体校验 + 代码审计）**：10 个观测/治理子命令（含 macOS 26 `computer screenshot` 亚 60ms 与 `computer batch` 顶层 `ok` 字段、敏感 App 策略拒控）+ 21 个交互/剪贴板子命令锁屏 fail-closed 护栏 + 持键急停释放单测。
  2. 清理临时 Headless Chrome、临时测试标签页（核验 `before_tabs == after_tabs`）、临时下载文件、临时目录并终止仅由本次测试派生的临时 `__automation-host` 进程。
- **预期结果**：
  - Track 1（64/64）、Track 2（11/11，含 10/10 极速压测）、Track 3（68/68，含 73 工具全 Schema 校验）、Track 4（18/18，含 21/21 锁屏护栏与 `~50–60 ms` macOS 26 截屏）全部 **100% 通过（161/161，0 失败）**；9900 端口守护进程与 101 个预存用户标签页零变动。

## 清理步骤

1. 终止本次测试派生的临时 Bifrost 实例、临时本地 HTML 服务和临时 Chromium 进程（仅按记录 PID 清理，严禁 `pkill -f bifrost`）。
2. 删除临时目录 `./.bifrost-human-test-automation`。

### TC-RCB-21：macOS Helper 单一授权、状态刷新、重装与图标回归

仅使用临时数据目录与隔离端口。真实用户的 Helper 只读检查，无需改变本机授权。重装和模拟授权使用独立测试进程。

1. 以独立的 macOS 应用包启动本地服务，从工具箱打开 Computer Use & Browser Use。未连接 Helper 时只提供安装或启动入口，不显示主应用授权。运行 `bifrost remote doctor` 和 `bifrost remote doctor --json`，核对 TC-RCB-01 的字段。
2. 在临时目录中只读连接运行中的 Helper。比对 CLI、`GET /_bifrost/api/remote-invoke/automation/status` 和浏览器中的三项权限。仅出现一组 Helper 权限，部分授权时每行状态与实时探测一致，辅助功能与屏幕录制均授权后才显示就绪。
3. 在另一隔离目录启动 CLI 服务，使用带令牌的模拟 Helper 和拦截系统打开操作的测试启动器。初始只缺辅助功能。点已授权录屏的 `Open Settings`，确认 PID 不变。点辅助功能的 `Authorize`，确认旧进程退出、旧包标记文件消失，新进程只收到辅助功能请求。模拟授权后页面自动变为就绪，且没有主程序授权入口。
4. 对相同测试启动器执行 `bifrost remote setup --open --json`，将测试启动器切换为新进程只缺屏幕录制。验证只替换一次，且只请求缺失项。
5. 对 CLI 安装包与 `scripts/package-cua-helper-app.sh` 生成的包运行 `plutil -lint`、`codesign --verify --deep --strict`。按 `CFBundleIconFile` 取出资源，与 `assets/bifrost.icns` 和主应用图标逐字节比较。确认包标识为 `com.bifrost.computer-use`。

6. 使用 `reset_is_scoped_to_the_requested_missing_helper_service` 的临时工具记录参数，验证缺失授权只重置 `com.bifrost.computer-use` 的指定项，已授权、自动化和 dry run 均不重置。经用户同意才在真机移除指定旧记录，再由用户在设置开启。确认另一个权限与主程序权限不受影响。

7. 在临时实例请求缺失的录屏权限。让测试进程在接受请求后模拟 macOS 退出，确认授权页只调用一次 launch，恢复的进程就绪且无重复安装、重置或授权。对已授权的 Open Settings、启动错误和等待超时分别验证没有反复拉起。

8. 用独立目录、单个 Tokio 工作线程及环回端口启动 CLI。测试 Helper 仅模拟 RPC，记录重置请求并要求换进程后再请求录屏，等待 5 秒后应答并退出。用同一 Chromium 上下文依次打开四个管理页，确认总共两条待处理通知连接，每次管理接口均返回 200。授权应立即返回 202，重复请求共用任务，冲突请求返回 409。并发查询两类状态并连续转发本地 HTTP 请求和刷新管理页，均不应超时。检查授权只清理一次，使用新进程请求一次，系统设置未额外弹出。单独验证“打开设置”仅导航、不重置，以及界面能从权限变更引起的退出中恢复。不要改动真实系统授权或代理设置。
9. 在 macOS 上保持上述 5 秒慢授权，在单线程 CLI 上并发请求 6 次自动化状态，持续检查代理转发和管理接口各 36 次。用 sample 仅采样此测试进程，确认管理转发路径没有同步加载系统信任证书，且授权任务及时返回 202。

### TC-RCB-22：macOS 协作输入与目标窗口标识

1. 在已登录的 macOS 上执行 `BIFROST_TEST_MACOS_OVERLAY=1 cargo test -p bifrost-cli --test macos_window_overlay`。确认无标题栏 AppKit 窗口仅有 2 pt 可穿透的细发光边缘。标准标题栏窗口的标记按 TC-RCB-23 第 7 步检查。移动后标识跟随，窗口切到前台后光边仍可见，窗口关闭后标识消失。无操作 15 秒或按 Esc 应结束标识。
2. 使用临时目录启动 CLI 与已授权的本次构建 Helper。准备带输入框和按钮的测试应用，另开空白前台窗口，记录前台 PID 和光标。用 `computer state --app <测试应用> --disable-diff` 获取控件，按相同 app 分别执行 `set-value`、`type-text`、`click --element-index <按钮索引>` 及普通坐标点击。确认测试应用内容和按钮回调、标识仅在目标窗口上、前台保持、光标未被移动，空白窗口未收到输入。
3. 对同一测试应用用 `--no-ax-press` 或不支持 AXPress 的控件验证自动前台回退，确认只触发一次。重复 `targeted_input_activates_only_for_unsupported_controls` 验证后台路径不激活应用，失败回退只激活一次。对过期窗口 ID 请求应返回错误。锁屏时禁止发送真实输入，解锁并核对 Helper 授权后再验证。
4. Chrome 后台输入回归。macOS 登录且终端具有辅助功能和录屏权限时，用独立临时用户目录通过 `open -gn -a "<Google Chrome for Testing.app 路径>" --args --user-data-dir="<临时目录>" --no-first-run --no-default-browser-check --force-renderer-accessibility --app="file://$PWD/crates/bifrost-cli/tests/fixtures/chromium-typing.html"` 打开测试页。保持其他应用在前台，执行 `BIFROST_TEST_CHROMIUM_PID=<测试浏览器主进程 PID> BIFROST_TEST_CHROMIUM_FOREGROUND=1 cargo test -p bifrost-automation --lib chrome_fixture`。验证只替换选中的表情，后续输入留在 Z 之前，页面拒绝的字符返回错误且不回放，前台不变。自定义按键处理区只在明确启用前台测试时接管，收到一次 a、b、右方向键并返回原应用。每次重跑先重开测试页，结束后关闭测试浏览器并清理临时目录。

5. 在单线程临时 CLI 上使用带令牌的模拟 Helper，不向真实桌面发按键。开启逐应用审批，依次给测试应用会话批准、长期批准、拒绝，确认前两次 RPC 带上对应决定，拒绝时返回 403。模拟 Helper 按下 Esc，核对管理状态与 `computer status`，分别通过命令和管理页中止、重置，确认两端恢复。先对获准目标执行 `key_down`，下一步访问未批准目标，验证只收到一次 `inputs.release`，清理后保留首步成功回执。让三次长按点击的 RPC 延迟 16 秒，检查等待期间配置可读、调用只成功一次。结束后删除临时数据。
6. 沿用单线程 CLI 和带令牌的模拟 Helper。让 Helper 在执行过程中通过原连接发送新的命中应用，设置 6 秒审批等待。请求保持挂起时，从管理状态读取新增的待审批项，依次测试会话允许和拒绝。前者只收到一次许可且原操作成功，后者返回 403 且不发送许可。确认两项均移出待审批列表。
7. 模拟 Helper 检测到 Esc，先不刷新状态，直接调用只读的 Browser Use profiles。应返回 409 和 ABORTED。清除模拟 Helper 的急停标志，宿主仍应拒绝操作。通过管理接口明确复位后再查询，应返回 200。用后台移动 RPC 用例核对两个窗口省略滚动坐标时分别沿用自己的光标，显式滚动更新对应窗口的位置。
8. 虚拟光标回归。运行第 1 步的独立窗口测试，使用真实 Helper 的浮层接口移动、点击、拖动虚拟箭头。核对 `ping.overlay_cursor_visible` 在窗口内为真，移出、隐藏、重新打开和关闭时为假，移回窗口后随窗口移动。该测试只操作独立浮层，锁屏也不投递系统事件。运行 `cargo test -p bifrost-automation --lib macos_helper_app` 验证模拟键盘输入可定位焦点、缺少焦点时保留上次位置或使用窗口右上角、切换窗口和隐藏后清除旧光标与点击光圈。解锁后结合第 2 步目视核对箭头、点击光圈与实体指针相互独立。

### TC-RCB-23 浏览器后台协作、弹窗与 CUA 隔离回归

准备独立临时数据目录。启动仅绑定回环的单线程 CLI，禁用系统代理、托盘和全局按键监听。使用独立 Chromium 配置和本地静态页，禁止借用个人标签。把完整 Chromium 可执行路径赋给 `BIFROST_TEST_CHROMIUM`，运行 `cargo test -p bifrost-automation --test browser_parity`，并通过实际 CLI、HTTP 或 MCP 核对以下结果。

1. 创建含相同文本、只读输入框、按钮及富文本的页面。CLI、REPL、MCP 分别选中或替换“甲 CUA 乙 CUA 丙”的第二区段，使用前缀“乙 ”及后缀“ 丙”。不带上下文应拒绝，不能改动只读控件。用表情及富文本核对前后插入位置和实际内容。
2. 点击弹出 prompt 的按钮，要求 4 秒内返回弹窗信息。先记录触发前的完整 AX 树。在未回答时读取状态，确认返回同页上次完整 AX 树、非增量且无旧截图，并再次点击，确认快速拒绝新输入，显式回答后能读到正确结果，页面仍可操作。
3. 新建并激活临时标签。对原页面执行后台填值、点击、悬停、滚动和截图。核对目标页保持隐藏，活动页不变，点击仅一次。在同源内框的开放 Shadow Root 中检查悬停事件送达实际按钮，事件坐标与所属文档正确。检查纯 CSS 悬停菜单在隐藏页保持收起，接口明确提示部分完成与 CSS 不可用，显式激活并再次悬停后菜单展开。分别检查同源内框能滚动和无法滚动时的内外层位移，前台单次滚动也不能重复生效。认领原页面后收尾，核对临时页关闭且原页面内容保留。另运行 `cargo test -p bifrost-automation --lib codex_compat`，通过受控扩展协议核对仅借用用户页时收尾会解除调试连接、释放租约、保留页面，且新轮次可以重新操作。模拟列表读取失败及条目缺失 ID，重试前不能误关其他页或报告释放成功。另用自带扩展在独立 Chromium 测试目录中操作本地页，分别只借用和混用临时页，收尾后确认调试连接解除、原页内容保留且临时页关闭。运行 `cargo test -p bifrost-automation --lib extension_cdp_session_drains` 验证解除失败可重试。
   - 在同一个 Chromium 用例中对原生滑块从 (200, 120) 拖到 (270, 120)。确认隐藏页仍在后台，滑块值为 50，返回部分完成和原生拖动不可用。显式激活后再拖动，值超过 70，且无后台提示。
4. 用测试 Helper 查看双主题授权页，每个权限只列一次。发送无坐标悬停和不存在的窗口 ID，确认拒绝后没有新浮层。用独立原生测试窗口复测 TC-RCB-22 的虚拟光标浮层，禁止向桌面注入事件。三轮中止及恢复后，同时读取管理状态、转发本地代理请求并重复访问失效窗口，检查无挂起。
5. 用只处理测试数据目录的模拟 Helper 延迟授权回执 5 秒，拦截系统设置跳转。重复请求复用同一任务，不同权限并发请求返回冲突。挂起期间持续核验管理接口与代理转发的响应和正文。结束后清理临时实例，不修改实际系统权限。
6. 解锁的 macOS 测试机上，使用获准的临时 Helper。准备一个含原生 NSScrollView、可记录实际偏移的独立窗口，另一个带空输入框的应用保持前台。向目标窗口移动虚拟指针并省略滚动坐标，下滚 4 行。在文档足够长时应移动约 64 点。将窗口向右移动 80 点、向上移动 50 点，上滚 3 行，检查落点也移动了同样的距离，偏移回到约 16 点。随后相对移动光标，检查边框和光标随窗口移动，窗口截图只含目标内容。前台应用、实体指针和输入框保持不变。关闭目标窗口后，旧 ID 的移动、点击、输入请求均应被拒绝。可另用 `BIFROST_TEST_APPKIT_SCROLL=1 cargo test -p bifrost-automation --lib native_scroll_area` 核验真实滚动条和错误窗口拒绝路径。
7. 解锁后用有辅助功能权限的测试实例执行 `BIFROST_TEST_MACOS_CONTROLS=1 BIFROST_TEST_MACOS_OVERLAY=1 cargo test -p bifrost-cli --test macos_window_overlay -- --test-threads=1`。分别用亮色和深色测试标准标题栏，核对左上角青绿色胶囊、虚拟光标和细发光边框。在前台保留独立空白输入框，确认提示不激活目标。把虚拟光标移到关闭按钮附近，或将忽略点击的测试窗口按钮移到静止的实体鼠标下，核对胶囊隐藏、原按钮可见，离开后恢复。无标题栏时不显示胶囊，移窗后标记跟随，关闭后消失。

### TC-RCB-24 macOS Helper 随宿主退出

1. 用已编译的 CLI 在全新 `.bifrost-e2e-lifetime-*` 数据目录，以 `start --host 127.0.0.1 -p <空闲端口> --no-system-proxy --skip-cert-check` 启动。访问 `/_bifrost/api/remote-invoke/automation/helper/status`，再以同一数据目录启动测试二进制 `__cua-helper --data-dir <目录>`。禁用 Esc 监听，不请求授权。核对管理状态对应测试 PID，通过该代理请求本机 HTTP 测试服务。
2. 分别对测试 CLI 正常发送 SIGINT 和模拟崩溃。确认最后一个宿主消失后，Helper 在约 3 秒后以状态 0 退出，`run/cua-helper.json` 消失。另在退出后立即用同一目录重启宿主，并访问上述接口。等待 4 秒后 PID 应保持不变，退出新宿主后应自动回收。
3. 执行 `BIFROST_TEST_MACOS_LIFETIME=1 cargo test -p bifrost-cli --test macos_window_overlay native_helper_exits_on_last_owner_loss`。重复启动应被拒绝，第一个宿主正常退出后第二个宿主仍可使用原 Helper，第二个宿主意外退出后不留进程，随后同目录可再次启动和退出。
4. 在另一独立目录单独运行测试 Helper，确认在授权等待期持续运行，约 5 分钟空闲后正常退出且连接文件清除。检查未遗留本用例的进程，清理临时目录。不要操作已有安装、用户授权或系统代理。

### TC-RCB-25：BUA 默认优先复用用户已打开浏览器与默认 Profile，仅显式请求时启动独立 Profile

1. 构建本次修改后的 CLI（`cargo build -p bifrost-cli --bin bifrost`）。在已通过扩展桥接连接用户日常 Chrome/Edge 的环境中运行 `./target/debug/bifrost browser status` 与 `./target/debug/bifrost browser launch`（不传 `--isolated-profile`）。
   - 预期：`browser launch` 直接复用已连通的用户浏览器，返回 `already_running: true`、`profile_mode: "default"`、`connection_mode: "codex_extension"` 或 `"bifrost_extension"`，且**不会**启动新的隔离 Chrome 窗口或创建 `~/.bifrost/browser-profile`。
2. 运行 `./target/debug/bifrost browser launch --help`，核对帮助信息明确包含 `--isolated-profile`（别名 `--isolated`）、`--profile-dir` 与 `--profile-directory`，并说明默认复用已打开浏览器或用户默认 profile。
3. 在隔离临时数据目录（`BIFROST_DATA_DIR=/tmp/...`）中验证显式隔离模式：启动独立无头 Chromium 或调用 `./target/debug/bifrost browser launch --isolated-profile --profile-dir <临时profile目录>`（配合自定义 `managed_cdp_port`），核对仅在显式传 `--isolated-profile` / `--profile-dir` 时才会创建目标隔离目录并传 `--user-data-dir`，返回 `profile_mode: "isolated"` 与对应 `profile_dir`；随后停止该测试浏览器并清理临时目录。

### TC-RCB-26：Codex 任务 BUA 路由、CodexCompat 断连诊断与 REPL 易用性回归

1. 构建本次修改后的 CLI（`cargo build -p bifrost-cli --bin bifrost`），使用临时数据目录执行 `./target/debug/bifrost browser status --verbose`。
   - 预期：当 `codex_compat_enabled=true` 且 `bridge_connected=false` 时，`extension.recommended_action` 与顶层 `setup_guidance` 明确提示兼容桥接已配置但未连接（含重载扩展或重跑 `bifrost remote setup --enable-codex-compat`），且**不再**误导用户执行 `--install-extension` 安装另一套未打包扩展。
2. 执行 `./target/debug/bifrost repl --docs browser` 与 `./target/debug/bifrost repl --docs computer`。
   - 预期：`browser` 文档明确标出 `tabs(opts?)` 数组位于 `.tabs`、`state(...)` 元素位于 `snapshot.elements`、`openTab` 兼容别名 `newTab`、禁止顶层 `return` 及 Codex 扩展约 `10s` 单条 CDP 超时说明；`computer` 文档明确标出 `coordinate_space?:'logical'|'image'`。
3. 在隔离数据目录执行 REPL 语法/运行时报错与别名验证：
   - `./target/debug/bifrost repl --code 'const a = 1; return a;'` 应返回 `REPL_SYNTAX_ERROR` 且 `hint` 提示改用末尾表达式。
   - `./target/debug/bifrost repl --code 'const obj = { tabs: [] }; obj.filter(x => x);'` 应返回 `REPL_RUNTIME_ERROR` 且 `hint` 提示 `browser.tabs()` 返回 `{ endpoint, tabs: [...] }` 与 `browser.state()` 返回 `{ ax_text, snapshot: { elements } }`。
   - `./target/debug/bifrost repl --code '({ sync: typeof browser.newTab, async: typeof browser.async.newTab })'` 应返回 `{"sync":"function","async":"function"}`。
4. 启动一次 stdio MCP 握手（`./target/debug/bifrost mcp --mode repl`，发送 `initialize` 与 `tools/list`）：
   - 预期：`automation_repl` 描述明确说明支持复用已登录 Chrome/Edge 标签页、锁屏可用、`browser.tabs().tabs` 与 `browser.state()` 返回结构；`browser_status` 描述明确说明锁屏可用与按 `setup_guidance` 恢复连接。
