# WebUI 小屏验收

准备一份可用的本地 Bifrost 隔离后端构建（`BIFROST_UI_TEST_PREBUILT_BINARY` 指向 `./target/debug/bifrost` 或预构建产物），安装 `web/` 依赖及 Playwright WebKit / Chromium。测试时始终携带 `BIFROST_DISABLE_TRAY=1`、`BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT=1` 与 `--no-system-proxy`，仅使用隔离端口，禁止使用正式端口 `9900`。如需验证内置静态产物可设置 `BIFROST_UI_TEST_SERVE_BUILT_FRONTEND=1`，如需验证本机 Edge 可设置 `PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH`。

## MOB-01 移动端首屏和返回

在 `web/` 目录运行 `pnpm exec playwright test tests/ui/mobile-layout.spec.ts --browser=webkit`，并以 `--browser=chromium` 重复。390×844 首屏无需滚动即看到活动页标题。滚至底部、切换到设置、聚焦输入、缩小高度、旋转至 844×390、从更多切换到通知再返回，底栏位置等于可视区域下沿且按钮命中无遮挡（弹窗遮罩激活场景除外）。首屏顶部和内容区最后一行均避开底栏。模拟键盘上移与 `pageshow` 后的偏移恢复。重新加宽至 1280 后恢复侧栏。320 宽度可切换规则列表与编辑器，重放集合和请求之间切换后保留输入。切换亮暗双主题有效。检查 25 个应用路由和子页、3 个独立入口，不连接真实认证服务，且 `scripts/ci/run-ui-critical.sh` 覆盖全部 9 条移动端用例（含 `mobile route sweep`）。

在同一组测试里延迟返回生效规则。胶囊出现前后和展开时，设置页的内容与标签起点应完全一致。滚动时胶囊保持悬浮。轻触可以展开和收起，设置的更多、网络筛选、重放的历史及编辑入口可直接点击。将胶囊拖到右上角以外再横屏，按钮和展开面板均不得超出可见区域或被底栏盖住。补跑 `rules-dynamic-island-global.spec.ts` 和 `settings-tab-hit.spec.ts`，确认无生效规则时不渲染胶囊，桌面拖动、跳转和窄屏性能标签均可用。

## MOB-02 真流量和桌面回归

大屏运行 `pnpm exec playwright test tests/ui/sidebar-webkit-compatibility.spec.ts --browser=webkit` 及 `--browser=chromium` 版本，验证亮暗主题下侧栏几何与小高度（900×360）滚动无回归。结合 [观测场景](./observability.md) 的 OBS-01/OBS-02 核对 390 宽度下设备表格横向滚动后进入 Network、点行进详情并返回恢复原行与横向位置。

## MOB-03 统一视口、有效安全区与双指缩放偏移清理

- **步骤**：在 `web/` 目录运行 `pnpm exec playwright test tests/ui/mobile-layout.spec.ts --grep "effective safe area drops bottom padding" --browser=webkit` 与 `--browser=chromium`。注入非零物理安全区（`top=47px`、`bottom=34px`、`left=12px`、`right=12px`），验证常规态底栏高度含底部安全区（94px）且内容避开顶部安全区；随后模拟软键盘弹出与焦点平移（`offsetTop=68`、`height=461`、`scale=1.005`），再模拟双指缩放（`scale=1.8`）及缩回（`scale=1.002`）。
- **预期**：软键盘弹出时 `data-keyboard-open="true"`，有效底部安全区降为 `0px`（底栏缩为 60px，无重复占位），胶囊位于 `>= 115px`；双指缩放时 `data-viewport-zoomed="true"` 且过期 `--viewport-top`/`--viewport-bottom` 立即清零；缩回后恢复正常视口同步。

## MOB-04 规则胶囊触控拖动、取消恢复与键盘联动展开

- **步骤**：运行 `pnpm exec playwright test tests/ui/mobile-layout.spec.ts --grep "touch pointer drag, pointercancel recovery" --browser=webkit` 与 `--browser=chromium`。对规则胶囊依次派发触控 `pointerdown` → `pointermove` → `pointercancel`，再完整拖动至屏幕底部后模拟弹出软键盘（`offsetTop=40`、`height=430`）并轻触展开，最后收起键盘。
- **预期**：`pointercancel` 后 `data-dragging="false"` 且交互不卡死；软键盘弹出时胶囊被钳制在底栏之上，面板按实际渲染位置向上展开（`data-up="true"`）且不与触发器、底栏或顶部遮挡区重叠；键盘收起后胶囊回到原拖动锚点。

## MOB-05 iPad 侧栏安全区、分屏状态保留与弹层/独立页键盘避让

- **步骤**：运行 `pnpm exec playwright test tests/ui/mobile-layout.spec.ts --grep "iPad sidebar safe area" --browser=webkit` 与 `--browser=chromium`。在 390×844 下滚动活动页后切到 iPad 820×1180 侧栏模式并注入四周安全区与软键盘；随后在真实流量列表中打开详情，跨越 767px 断点（390 → 820 → 390）并持续产生新流量再旋转至 844×390 后返回列表；接着在亮暗双主题下分别触发软键盘并打开 Sync Modal、“更多” Drawer、`/login` 与 `/traffic/detail`。
- **预期**：跨断点切换不重置活动页滚动位置与流量详情面板；iPad 侧栏共享四周安全区并在键盘弹出时收缩至可视高度；动态流量增长并旋转返回后原目标请求仍锚定可见；Modal 底部按钮、Drawer 及独立登录/详情页主操作均位于键盘上方可视区内。

## MOB-06 中文界面、触屏 16px 防放大、重放高度适配与亮暗双主题

- **步骤**：运行 `pnpm exec playwright test tests/ui/mobile-layout.spec.ts --grep "Chinese UI, 16px coarse inputs" --browser=webkit` 与 `--browser=chromium`，并在本地实机/浏览器核对亮色与暗色主题下的移动端主导航、规则胶囊、Modal、More Drawer、Replay 及独立页可读性与对比度。
- **预期**：中文导航标签正常显示且无溢出；粗指针下 Replay URL 输入框计算字号 `>= 16px`；键盘弹出后 `.replay-composer` 自适应压缩最小高度且发送按钮在可视区内；亮暗双主题样式均通过 CSS 变量 / Ant Design token 正确渲染，无硬编码底色错位。

## 真机 Safari 发布前验收补充

上述自动化用例使用真实 WebKit 与 Chromium 引擎及本地隔离 Bifrost 服务，可验证统一视口数学模型、安全区与键盘避让、胶囊几何及业务锚点恢复，但仍不等同于真机 iOS/iPadOS Safari 的系统地址栏动画、Dynamic Island 物理硬件裁切、中文系统输入法候选词栏、真实 BFCache 与 iPad Split View / Stage Manager / 浮动键盘行为。发布前需在代表设备（iPhone SE 3 / iPhone 13 / iPhone 15 Pro / Pro Max / iPad mini / iPad Air）真机 Safari 复核，并通过 `window.__BIFROST_VIEWPORT__.getTimeline()` 采集视口事件时间线归因。

## 清理步骤

Playwright `globalTeardown` 自动回收隔离测试后端进程与临时流量生成器；如手动创建了临时数据目录或报告目录，验收结束后直接删除对应临时目录即可，禁止清理正式端口 `9900` 或使用全机进程名查杀命令。
