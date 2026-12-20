# WebUI 小屏验收

准备一份内嵌最新 WebUI 的本地 Bifrost 构建，使用绝对路径设置 BIFROST_BIN 与 BIFROST_UI_TEST_PREBUILT_BINARY。安装 web 依赖及 Playwright WebKit。只使用隔离实例，设置 BIFROST_UI_TEST_SERVE_BUILT_FRONTEND=1。运行 WebKit 时取消 PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH，运行 Edge 时将此项设为本机 Edge 可执行文件。

## MOB-01 移动端首屏和返回

在 web 目录运行 `pnpm exec playwright test mobile-layout.spec.ts --browser=webkit`，并用 Edge 以 `--browser=chromium` 重复。390×844 首屏无需滚动即看到活动页标题。滚至底部、切换到设置、聚焦输入、缩小高度、旋转至 844×390、从更多切换到通知再返回，底栏位置等于可视区域下沿。首屏顶部和内容区最后一行均避开底栏。模拟键盘上移与 pageshow 后的偏移恢复。重新加宽至 1280 后恢复侧栏。320 宽度可切换规则列表与编辑器，重放集合和请求之间切换后保留输入。切换主题有效。检查 25 个应用路由和子页、3 个独立入口，不连接真实认证服务。

在同一组测试里延迟返回生效规则。胶囊出现前后和展开时，设置页的内容与标签起点应完全一致。滚动时胶囊保持悬浮。轻触可以展开和收起，设置的更多、网络筛选、重放的历史及编辑入口可直接点击。将胶囊拖到右上角以外再横屏，按钮和展开面板均不得超出可见区域或被底栏盖住。补跑 `rules-dynamic-island-global.spec.ts` 和 `settings-tab-hit.spec.ts`，确认无生效规则时不渲染胶囊，桌面拖动、跳转和窄屏性能标签均可用。

## MOB-02 真流量和桌面回归

运行 [观测场景](./observability.md) 的 OBS-01 和 OBS-02。390 宽度从设备进入 Network，连接可见，点行可进详情，能回到相同列表位置。大屏运行 `pnpm exec playwright test sidebar-webkit-compatibility.spec.ts --browser=webkit` 及 Edge 版本，验证侧栏与小高度滚动。

上述模拟使用真实浏览器引擎与本地服务。无需实体设备，不等同于真机 Safari 刘海、地址栏和键盘动画验证。
