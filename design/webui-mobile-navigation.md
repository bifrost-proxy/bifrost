# WebUI 小屏导航与滚动

## 页面入口

导航布局、触屏输入适配与视口/键盘适配相互解耦：

- **导航模式（`useMobileNavigation` / `useCompactWorkspace`）**：浏览器宽度不超过 767 CSS 像素，或粗指针且宽度不超过 1024、高度不超过 500 像素时，使用固定底栏与紧凑单面板工作区；iPad 竖横屏大尺寸窗口、普通桌面浏览器和原生桌面壳保留侧栏。
- **全局视口管理（`viewportManager.ts`）**：在 `AppShell` 根部挂载，不依赖 `MobileNavigation` 是否存在，覆盖底栏模式、iPad 侧栏模式、Portal 弹层（Ant Design `Drawer` / `Modal`）以及 `/login`、`/sync-login`、`/traffic/detail` 独立页面；桌面壳（Tauri）仅监听窗口尺寸而不覆盖原生壳 CSS 变量。
- **触屏与输入适配（`useTouchDevice` + `@media (pointer: coarse)`）**：面向所有浏览器布局、独立页与弹层内的文本输入控件、选择器与 Monaco 隐藏输入区统一提供 16px 防 Safari 自动放大规则。

路由、菜单可见条件和未读角标共用同一份数据。常用入口为活动、网络、规则和设置，其他可见页面、主题切换、OpenAPI 和状态栏移入“更多”。

## 统一视口、有效安全区与规则胶囊

- **单一高度基准**：`viewportManager.ts` 监听 `visualViewport`（`resize`、`scroll`）及 `window`/`document`（`resize`、`orientationchange`、`pageshow`、`focus`/`focusin`/`focusout`、`touchend`、`visibilitychange`），通过首帧即时同步 + 尾随 `requestAnimationFrame` 合并高频事件，并在旋转/恢复/失焦后追加延迟收敛，统一输出 `--viewport-visible-height`、`--viewport-visible-bottom`、`--viewport-top`、`--viewport-bottom`、`--viewport-left`、`--viewport-right`。主布局与固定底栏共用 `--viewport-visible-bottom`，避免 `100dvh`、`window.innerHeight` 与固定包含块不同步导致的遮挡或留白。
- **物理安全区与有效安全区分离**：通过 `--safe-area-*` 与 `--effective-safe-*` 分离物理安全区与有效安全区；当软键盘遮挡达到阈值（`>= 80px`）时，`data-keyboard-open="true"` 将 `--effective-safe-bottom` 置为 `0px`，消除键盘上方 Home Indicator 安全区重复占位。所有 `.web-layout`（含 iPad 与横屏侧栏模式）共享四周安全区。
- **缩放容差与异常值清理**：以 `±0.02` 容差处理 `visualViewport.scale` 浮点抖动；进入双指缩放（`|scale - 1| > 0.02`）或出现无效高度时立即清空过期键盘与顶部偏移，缩放结束或恢复可见后自动重新同步。同时保留有界诊断时间线（`window.__BIFROST_VIEWPORT__`）。
- **规则胶囊统一几何（`islandLayout.ts`）**：拖动边界、实际渲染位置与面板展开方向均由同一份 `computeIslandBounds` / `resolveIslandGeometry` 计算，遵循有效可视区、安全区与动态底栏高度；保留用户拖动锚点以防键盘收起后永久偏移，补齐 `pointercancel`、`blur`、`visibilitychange` 拖动复位及 `pointerdown` 外部关闭。
- **弹层与独立页避让**：浏览器模式下 `.ant-drawer` 与 `.ant-modal-wrap` 绑定到统一可视区矩形，Modal 正文按可视高度限制滚动以保证底部操作按钮可达；`/login`、`/sync-login`、`/traffic/detail` 均共享 `--viewport-visible-bottom` 与有效安全区，且 `SyncLogin` 遵循亮暗双主题 token。

## 状态保留、业务锚点恢复与验证

- **布局变化不重置业务状态**：`Traffic` 仅在 `observationId` 真实变化时回到列表，跨越断点或旋转屏幕时保留当前详情/筛选面板；`AppLayout` 仅在 `location.pathname` 变化时处理共享容器滚动，并按 `location.key` 在浏览器 `POP` 导航时恢复滚动位置，窗口缩放与旋转不重置滚动。
- **业务锚点滚动恢复**：`VirtualTrafficTable` 与 `useTrafficStore` 维护基于请求 ID 与行内偏移的 `scrollAnchor`，并在容器高度变化（旋转）及实时流量增长/窗口移动返回时优先按请求 ID 恢复；`UsageTable` 按业务行键与相对偏移（含跨分页迁移）恢复纵向位置并按当前宽度钳制横向滚动。
- **编辑器与重放适配**：`SplitPane` 两侧持续挂载并在面板切换/模式切换后触发 `resize` 重排；移动端 `.replay-composer` 改为随可视高度与键盘状态自适应的最小高度。
- **验证方案**：
  - 单元测试：`pnpm --dir web run test:unit` 覆盖 `viewportManager.test.ts`、`mobileLayout.test.ts`、`islandLayout.test.ts`、`VirtualTrafficTable.test.ts`、`UsageTable.test.ts`。
  - 自动化 UI/E2E：`web/tests/ui/mobile-layout.spec.ts`、`rules-dynamic-island-global.spec.ts`、`settings-tab-hit.spec.ts`、`sidebar-webkit-compatibility.spec.ts` 在 WebKit 与 Chromium 亮暗双主题下验证，`scripts/ci/run-ui-critical.sh` 纳入 `mobile route sweep` 与 Safari 兼容性回归用例。
  - 真实场景验收与真机门禁：见 [移动端验收](../human_tests/webui-mobile.md)（本任务仅修改前端与脚本，Rust 校验与覆盖率不适用；至少完成两轮 Review/Fix/Test 闭环）。
