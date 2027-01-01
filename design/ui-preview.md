# 跨通道视图预览 · ViewSpec v1

## 体验与输入

从工具箱打开「跨通道视图预览」或访问 `/_bifrost/view-preview`。选择[积分月报](../web/src/pages/ViewPreview/fixtures/month.json)、[家庭审批](../web/src/pages/ViewPreview/fixtures/review.json)或[社区光伏](../web/src/pages/ViewPreview/fixtures/energy.json)。箭头上移，减号删除，加号插入带示例值的组件。也可以直接编辑 JSON 后按 Ctrl / ⌘ + Enter。切换样例或重置会替换编辑内容。切换通道复用本轮结果。

插件、模型和 Runner 可显式向管理端 POST 一份 JSON。保留既有管理端鉴权与 CSRF，不解析聊天文本，不注册工具、不入队、不发 IM。以下命令从仓库根目录运行，端口换成本地隔离实例的实际端口。

```sh
api=http://127.0.0.1:18862/_bifrost/api
csrf=$(curl -fsS -H 'X-Client-Id: preview' "$api/security/csrf" | jq -r .csrf_token)
curl -fsS "$api/im-gateway/view-preview" -H 'Content-Type: application/json' \
  -H 'X-Client-Id: preview' -H "X-Bifrost-CSRF: $csrf" \
  --data-binary @web/src/pages/ViewPreview/fixtures/month.json | jq -r .text
```

将最后的 `.text` 换为 `.feishu` 可查看卡片 JSON，`.images[]` 逐页输出裸 PNG 的 Base64。`?pages=0` 禁用图片，1–3 设置预览页数上限。响应还有已解析的 `web` 和供坐标轴使用的 `ticks`。

- 顶层仅允许 `version: 1` 与 `view`。Report 要求 `summary`（标题 1–40 字符，正文 1–240）和有序 `components`（可以为空）。各类型最多一次，按输入顺序显示。Metrics 支持 1–3 个字符串键值对，每项至多 12 字符。Chart 接收 2–12 对标签（至多 32 字符）和 ±999999 内整数。Table 接收 1–6 列、0–120 行，行宽须一致，列名至多 24 字符，单元格至多 256 字符。
- Review 仅接受 `{"version":1,"view":{"type":"Review","ref":"A12"}}`。宿主填充示例申请及 `A12.approve` 和 `A12.reject` 引用。选择家长或孩子模拟角色。首次打开审批起五分钟内仅家长可决定一次，切通道或重新渲染不会重新授权。重开演示或重新载入页面创建独立实例。状态只在当前页面，不能用于真实授权或扣款。
- 请求限制 64 KiB。未知字段、类型、非法文本和不完整数据拒绝。无任意 URL、脚本、HTML、执行接口或收件人字段。所有输入按数据处理。网页用 React 和已有 ECharts，工具箱外的回复和通道路由保持不变。

## 通道与资源

匿名配置只用于读取已有 Provider 的 `channel_capabilities`。飞书要求原生卡片能力，输出 2.0 卡片，[普通文本](https://open.feishu.cn/document/feishu-cards/card-components/content-components/plain-text)呈现趋势和表格，审批按钮禁用。Web 近似预览卡片，未接平台回调。微信要求原生图片能力，展示真实 PNG、可复制文字和模拟回复。CLI 面板展示完整纯文字，命令行通过上面的 HTTP 调用取值。没有新增 CLI 子命令。

Rust 复用微信表格的 ab_glyph、image、字体查找、换行、分列和分页。三倍采样，每页宽 2184 像素，最多 16 Mi 像素。表格分页时保留表头及页面其他组件。带负值的图标注零线，关闭面积填充。Web 和 PNG 共用两行刻度，密集时抽样，完整标签保留在文字中。最多两个并发绘图，单图上限取通道限制与 10 MiB 的较小值，总计至多 12 MiB。缺字、超限、忙碌时整组退回文字，不展示半张报表。卡片上限 24 KiB，超限返回 null。中文出图需系统有受支持的中文字体，例如 Linux 的 Noto Sans CJK。

## 可选 OpenUI 转换

```sh
cd scripts/openui-preview
npm ci --ignore-scripts
npm test
node convert.mjs < month.openui
node convert.mjs < review.openui
```

独立工具只读标准输入，输出上述 JSON。限定一条 root 赋值、双引号 JSON 字面量、16 KiB、6 层括号。用[官方 createParser](https://github.com/thesysdev/openui/blob/main/packages/lang-core/README.md)解析后检查完整性、错误、引用、节点、属性与规范化回写。上游可以修复缺右括号的输入，也可以解析虚构编号，均须额外拒绝。禁用 Query、Mutation、@Run、表达式、脚本及外链，不保存 AST，不启动运行时。安装跳过上游 postinstall。仓库主构建不导入该目录，不依赖 SDK、Node 服务、云网关或 QuickJS。

| 上游入口 | 版本与许可证 | 压缩 JS / gzip 字节 | 选择 |
| --- | --- | ---: | --- |
| lang-core createParser | 1.4.3 MIT | 500088 / 108971 | 仅离线工具引入。含 Zod 4.6.7 和适配逻辑共 534573 / 121838 |
| react-lang Renderer、createLibrary、defineComponent | 1.4.3 MIT | 589453 / 141896 | 静态渲染示例可行。已有 React 组件足够，不引入第二套状态管理 |
| [channels](https://github.com/thesysdev/openui/blob/main/packages/channels/README.md) createEngine、defineBlockComponent | 0.3.0 MIT | 504966 / 110830 | 自定义块可生成两端结果，现有网关已有能力协商和预算，不重复接入 |

测量采用 esbuild 0.25.12、Node 22 目标、bundle、minify、ESM，外置 React、React DOM 和 MCP SDK。各行独立测量，不能相加。channels 的可选 PNG 路径还需 React DOM、Recharts 2 和 resvg。实测 Recharts 2.15.4（MIT，npm 解包 4.65 MB，已弃用）和 @resvg/resvg-js 2.6.2（MPL-2.0，macOS ARM64 原生包解包 3.54 MB）可生成折线图，光伏样例两端中文标签被裁。上游说明 Recharts 3 的布局依赖 React effect，服务端渲染不适用。保留原生绘图，主路径新增 npm 和 Cargo 依赖均为零。

## 验证

首轮检查校验、权限和绘图预算，运行 `cargo test -p bifrost-admin --lib view_preview`、独立转换测试和[四个真实场景](../human_tests/ui-preview.md)。复查改序、空表、长标签、窄屏、明暗主题和降级，移走转换工具的 node_modules 后在 web 目录执行 `pnpm run build`、`pnpm exec vitest run src/pages/ViewPreview src/pages/Toolbox` 并重跑 HTTP 和 UI 验证。Rust 按 rust-project-validate 执行格式、Clippy 和工作区测试。入口与约束同步到 README 和真实场景索引。
