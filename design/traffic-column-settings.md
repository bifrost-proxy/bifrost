# 网络请求列表列设置

## 范围与依赖

网络页的普通请求列表支持隐藏、显示、拖动换序、拖动列宽和恢复默认。通过工具栏或右键表头打开列设置。表头和设置面板均可拖动排序。DevTools 保持默认表格，模糊搜索继续使用 SearchResultsList。无需改动抓包、筛选、详情、推送或服务端配置。

## 实现

- 保留既有的 16 列和默认次序。列定义提供稳定的 key、译文及默认宽度，单元格按 key 获取渲染函数。表头和虚拟行使用同一份可见列和 CSS Grid 列宽。默认路径列随可用空间伸展，手动调宽后使用指定宽度。
- 拖动表头右边界时用指针捕获预览，释放后保存，取消时丢弃预览。布局变更不重新获取请求。虚拟行的 memo 比较要包含列变更。
- 独立本地存储仅记录有序的列标识、显隐和可选宽度，不记录流量。忽略无效键及重复键，补齐新列，至少显示一列。无法使用存储时仍可在当前页面操作。恢复默认同时取消手动宽度。
- 复用 React、Ant Design、Zustand 与现有虚拟列表。设置面板使用主题色和中英文翻译。

## 验证与维护

1. 第一轮检查数据边界和行复用，运行 `pnpm --dir web exec vitest run src/components/TrafficTable src/pages/Traffic`、`pnpm --dir web exec tsc -b` 和变更文件的格式与 lint 检查。检查 diff，修复后复跑。
2. 第二轮检查默认布局、DevTools、搜索、明暗主题及滚动时的表头对齐。复跑单测和 `pnpm --dir web exec playwright test traffic-columns.spec.ts`，按 `human_tests/traffic-column-settings.md` 使用独立配置实际验证。复核 diff，修复后重新验证。
3. 同步维护中英文 README、WebUI 文案和真实场景索引。按 `docs/desktop.md` 构建 macOS 应用。变更仅涉及前端，Rust 覆盖率和工作区测试不适用。
