# 桌面端标题栏融合方案

## 功能模块说明

macOS Tauri 桌面端需要去掉截图中独立的灰色系统标题栏，让原生窗口控制区与 Bifrost Web UI 视觉融为一体。同时，左侧导航栏应提供可拖拽区域，用户可从左侧菜单区域移动窗口位置。

Windows Tauri 桌面端同样需要使用 Web UI 自定义 chrome：不能显示 Windows 原生标题栏，也不能显示 `Bifrost / File / Edit / View / Window` 原生菜单栏，否则会把共享 Web UI 向下挤压并遮掉底部状态栏。

普通浏览器打开的 CLI Web UI 不参与该能力，避免把桌面窗口行为泄漏到共享 Web UI。

## 实现逻辑

- Rust 窗口层：
  - 按 Tauri 官方窗口自定义文档，macOS host window 使用 `hidden_title(true)` 和 `TitleBarStyle::Overlay`，保留原生红黄绿窗口控制与系统窗口能力，同时让 Web UI 背景延伸到标题栏下方。
  - 不能使用 `TitleBarStyle::Transparent` 作为最终方案：它只让标题栏透明，但仍保留标题栏布局高度，会形成一条占位色带。
  - 启动 handoff 完成、窗口恢复为主界面时再次设置 `TitleBarStyle::Overlay`，避免 `set_decorations(true)` 回到默认可见标题栏或透明但占位的标题栏。
  - Windows host window 从创建到前端 ready handoff 后都必须保持 `decorations(false)`。handoff 期间禁止无条件 `set_decorations(true)`，否则原生标题栏和菜单栏会重新出现。
  - 不提供前端 JS 坐标移动或自定义 `start_window_drag` command；固定热区使用 Tauri 属性，布局空白通过官方 `startDragging()` 交给系统移动。
  - 本地视觉验证可设置 `BIFROST_DESKTOP_SKIP_CERT_PREFLIGHT=1` 跳过证书信任预检，避免截图和拖拽验证时触发 macOS 系统授权弹窗；生产默认仍执行证书预检。
- Web UI 层：
  - 当 `isDesktopShell()` 且平台为 `macos` 或 `windows` 时启用自定义 chrome 拖拽区域。
  - 左侧侧栏顶部预留 38px 原生/自定义窗口控制区，避免菜单项压到 macOS traffic lights 或 Windows 自定义控制按钮的视觉节奏。
  - 全局顶部 35px 作为桌面拖拽保留区；内容容器统一从 35px 以下开始，避免透明拖拽层覆盖页面按钮、输入框或筛选栏。
  - macOS 主布局在侧栏和路由内容后面绘制一层 `PrismBackdrop`。网格、棱镜、光晕和明暗底色共用同一个坐标系。侧栏和内容容器透明，顶部 35px 只约束前景。表格、编辑器等信息区域保留自己的底色。
  - 工具箱通过 Outlet 复用窗口画布，卡片仍能改变光晕颜色。浏览器、Windows 和 Linux 只在工具箱挂载局部背景。macOS 窗口画布限制到约 30 fps，隐藏时暂停，遵循减少动态效果设置。
  - 顶条和左上角占位区使用 `data-tauri-drag-region`，保留 Tauri 原生双击处理。窗口背景和标题使用 macOS 专属的冒泡阶段 `mousedown`。只响应未被消费、无修饰键的主键单击，排除固定热区、Portal、交互控件、编辑器、浮层、可选正文和特殊光标。自定义控件可用 `data-tauri-drag-region="false"` 排除整个子树。
  - 保留正常点击和拖动侧栏按钮、链接、分栏线及规则浮岛的行为。避免在整个根节点使用 `deep`，以免将自定义控件和可选正文当作标题栏。
  - 使用 [Tauri 窗口定制文档](https://v2.tauri.app/learn/window-customization/)、[Overlay 说明](https://docs.rs/tauri-utils/latest/tauri_utils/enum.TitleBarStyle.html) 和 [2.11.3 的拖拽脚本](https://github.com/tauri-apps/tauri/blob/tauri-v2.11.3/crates/tauri/src/window/scripts/drag.js) 核对窗口装饰、命中与双击行为。

## 依赖项

- Tauri v2 WindowBuilder `title_bar_style` / `hidden_title`。
- Tauri `data-tauri-drag-region` 原生拖拽区域。
- Web 运行时已有 `isDesktopShell()` 与 `getDesktopPlatform()`。

## 测试方案

- 单元测试：
  - `web/src/runtime.test.ts` 验证 macOS 平台归一化，确保 Rust 返回 `macos` / `darwin` 时 Web UI 都进入桌面 macOS 分支。
  - `web/src/runtime.test.ts` 验证 Windows 平台归一化，确保 Rust 返回 `windows` / JS 返回 `win32` 时 Web UI 进入桌面 Windows 分支。
  - `desktop/src-tauri/src/main.rs` 单测验证 Windows 主界面 handoff 保持无边框 decorations。
  - `pnpm --dir web exec tsc -b --pretty false` 覆盖 Layout 中 `data-tauri-drag-region` 与 CSSProperties 变更。
- E2E / 真实场景：
  - 使用临时数据目录和 `BIFROST_DESKTOP_SKIP_CERT_PREFLIGHT=1` 启动 macOS 桌面端，观察标题栏已不再出现灰色系统栏。
  - 在 Windows 11 VM 中构建并启动当前桌面端，等待前端 ready handoff 后截图确认没有原生标题栏/菜单栏，底部状态栏完整可见。
  - 在侧栏空白、页面标题、卡片间隙、顶部 35px 区域拖拽，确认窗口由系统接口跟随鼠标移动，不出现倍速或分辨率比例偏差。
  - 点击导航项、OpenAPI、主题切换等交互控件，确认普通点击仍正常响应，拖动控件不移动窗口。
  - 分别切换暗色/亮色主题，并逐页截图 Network、Replay、Rules、Values、Scripts、AI、DevTools、Notify、Settings，确认顶部 35px 保留区一致，且页面控件从保留区下方开始。
- 回归：
  - 浏览器 CLI Web UI 不启用拖拽 handler，不展示 macOS window control spacer。

## Review/Fix/Test 闭环方案

第 1 轮复核 Rust 窗口样式、Web 拖拽过滤和 macOS 主题视觉；运行 targeted unit test、Tauri check 和桌面启动验证。

第 2 轮复核真实截图、拖拽行为、CLI Web UI 隔离和前一个桌面更新回归；复跑受影响测试后再提交。

## 校验要求

- `pnpm --dir web exec vitest run src/components/Layout src/runtime.test.ts src/desktop/tauri.test.ts src/pages/Toolbox`
- `pnpm --dir web run build:desktop`
- `cargo check --manifest-path desktop/src-tauri/Cargo.toml`
- `cargo fmt --manifest-path desktop/src-tauri/Cargo.toml --all -- --check`
- 按修改范围执行 E2E 与 human_tests。
