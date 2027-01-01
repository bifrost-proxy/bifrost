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

将最后的 `.text` 换为 `.feishu` 可查看卡片 JSON，`.images[]` 逐页输出裸 PNG 的 Base64。`?pages=0` 禁用图片，1–3 设置每次返回的图片数量上限。响应还有已解析的 `web` 和供坐标轴使用的 `ticks`。

- 顶层仅允许 `version: 1` 与 `view`。Report 要求 `summary`（标题 1–40 字符，正文 1–240）和有序 `components`（可以为空）。各类型最多一次，按输入顺序显示。Metrics 支持 1–3 个字符串键值对，每项至多 12 字符。Chart 接收 2–12 对标签（至多 32 字符）和 ±999999 内整数。Table 接收 1–6 列、0–120 行，行宽须一致，列名至多 24 字符，单元格至多 256 字符。
- Review 仅接受 `{"version":1,"view":{"type":"Review","ref":"A12"}}`。宿主填充示例申请及 `A12.approve` 和 `A12.reject` 引用。选择家长或孩子模拟角色。首次打开审批起五分钟内仅家长可决定一次，切通道或重新渲染不会重新授权。重开演示或重新载入页面创建独立实例。状态只在当前页面，不能用于真实授权或扣款。
- 请求限制 64 KiB。未知字段、类型、非法文本和不完整数据拒绝。无任意 URL、脚本、HTML、执行接口或收件人字段。所有输入按数据处理。网页用 React 和已有 ECharts，工具箱外的回复和通道路由保持不变。

## 通道与资源

匿名配置只用于读取已有 Provider 的 `channel_capabilities`。飞书要求 native_card 原生能力，输出 [Card JSON 2.0](#飞书组件映射与边界)。网页根据同一份可复制 JSON 模拟布局和翻页，图表按 VChart 字段取值，用已有 ECharts 绘制。未连接飞书平台。微信要求原生图片能力，展示真实 PNG、可复制文字和模拟回复。CLI 面板展示完整纯文字，命令行通过上面的 HTTP 调用取值。没有新增 CLI 子命令。

Rust 复用微信表格的 ab_glyph、image、字体查找、换行、分列和分页。三倍采样，每页宽 2184 像素，最多 16 Mi 像素。表格分页时保留表头及页面其他组件。带负值的图标注零线，关闭面积填充。Web 和 PNG 共用两行刻度，密集时抽样，完整标签保留在文字中。最多两个并发绘图，单图上限取通道限制与 10 MiB 的较小值，总计至多 12 MiB。旧格式 Report、Review 在缺字、超限、忙碌时整组退回文字。Tree 支持按批续取。报告采用雾蓝底和圆角白卡。表格为内缩的无竖线布局，仍按整张画布计算像素预算。折线按真实坐标线性插值，用像素覆盖率消除锯齿，只有非负数列填渐变。原有聊天 Markdown 表格仍用旧布局。中文出图需系统有受支持的中文字体，例如 Linux 的 Noto Sans CJK。

## 飞书组件映射与边界

[卡片结构](https://open.feishu.cn/document/feishu-cards/card-json-v2-structure)要求声明 `schema: "2.0"`，面向 7.20 及更新客户端。旧版可能只显示标题和升级提示。只用共享卡片 `config.update_multi=true`，单卡最多 200 个元素或组件。这里固定一个摘要和至多三个不同组件，审批另由宿主定义，元素总量远低于此限。正文数组保持源顺序。下列链接指向官方 2.0 组件文档。

| 输入 | 输出与官方约束 | 预览选择 |
| --- | --- | --- |
| Summary | [标题](https://open.feishu.cn/document/feishu-cards/card-json-v2-components/content-components/title)放在顶层 header，正文第一项是 [div](https://open.feishu.cn/document/feishu-cards/card-json-v2-components/content-components/plain-text) | 标题带“演示”，摘要使用 plain_text。内容不参与模板替换 |
| Metrics | [column_set](https://open.feishu.cn/document/feishu-cards/card-json-v2-components/containers/column-set) 内放 column，最多嵌套五层。列内不允许 table 或 form。weighted 宽度在 flex_mode 为 none 时生效，权重 1–5 | 一层 1–3 个等宽列，各放标签和 heading-2 数值两个 div，符号原样显示 |
| Chart | [chart](https://open.feishu.cn/document/feishu-cards/card-json-v2-components/content-components/chart) 使用 VChart 1.6.x 的 chart_spec，单卡建议至多五图。不支持 JS，移动端还限制纹理、圆锥渐变和部分图元背景 | 根级单折线，固定 period 和 amount 字段，数值保留正负和输入次序。含负值加 [markLine](https://visactor.io/vchart/guide/tutorial_docs/Chart_Concepts/marker) 零线。保留平台自适应，实际标签取舍可能与本地不同。分类重复可能合并点位，因此保留原序转文字并提示 |
| Table | [table](https://open.feishu.cn/document/feishu-cards/card-json-v2-components/content-components/table) 只能在 body.elements 根层，不容纳子组件。每卡至多五表，每表至多 50 列，page_size 为 1–10。auto 行高需 7.33+ | 每页五行，使用 low 行高，冻结首列。列名用 c0 等内部键，用户列头仅进入 display_name。单元格均为 text，数值列右对齐，保留前导零和原始符号。空表改为带列头的文字。长内容可能被平台省略，CLI 提供全文 |
| Review / Choice | [Markdown](https://open.feishu.cn/document/feishu-cards/card-json-v2-components/content-components/rich-text) 放宿主状态，[按钮](https://open.feishu.cn/document/feishu-cards/card-json-v2-components/interactive-components/button) 放分栏内，不使用旧版 action 容器 | 两按钮始终 disabled。所需 behaviors 只放不可触发的 callback 占位，值只有 preview_only，不传操作编号、角色、交易数据或地址。网页通过卡片外的受控演示区决定，状态写入当前展示和复制的 JSON 副本，无远端更新 |

原生卡片沿用现有 `feishu_card_exceeds_limit`，取 Bifrost 的 24 KiB 保守上限与通道限制中的较小值，以紧凑 JSON 的 UTF-8 字节计。超限先保留其余组件，表格改为带说明的前十行以内，仍过大则减半或只保留提示。无法容纳时返回 null，完整输出始终在 text。API 的 `feishu_warnings` 给出局部降级原因。所有类型、字段和样式由宿主生成。用户内容只进入 JSON 数据值，不接受卡片 JSON 透传，不解析标签或链接。只有固定状态文案调用现有 `convert_to_feishu_markdown`。普通消息压缩标题与原生卡片保留标题的旧路径均不变。

使用光伏输入复验分页时，把第一项表格的 rows 扩至 33 行，图表改为 [-999999, 0, 999999]，可看到七页飞书表格。改为 90 行、每行 128 个汉字可触发局部降级。保留图表，分别改用空表及重复横轴可验证其余分支。拿到 JSON 可独立检查，预览入口没有收件人、发布或发送能力。

### 官方 SDK 与社区对照

核查了[飞书网页组件 SDK](https://open.feishu.cn/document/common-capabilities/web-components/component-sdk-authentication-process)、[网页应用](https://open.feishu.cn/document/client-docs/h5/introduction)、[官方 Node SDK](https://github.com/larksuite/node-sdk) 和 [CardKit 服务端组件接口](https://open.feishu.cn/document/uAjLw4CM/ukTMukTMukTM/cardkit-v1/card-element/create)。在上述公开入口及 npm 检索中，没有找到可以在任意浏览器中离线加载 Card JSON 2.0 的官方通用渲染 SDK。服务端操作卡片实体、修改组件和在浏览器中绘制卡片是不同能力。未登录搭建器，未请求飞书凭证，也没有验证真实客户端回调。

独立目录中用 `npm install --ignore-scripts` 安装 [feishu-card-renderer](https://github.com/meixg/feishu-card-renderer) 0.2.0（社区项目，MIT）、React 和 React DOM 19.2.7。传给 CardRenderer 的是同一批七份已生成 JSON，设备 pc、语言 zh_cn、浅色 600 CSS 像素、3 倍采样。只在回环地址提供本地资源，禁用网络连接，不注册 onAction。结果如下。

| 样本 | 社区渲染观察 |
| --- | --- |
| 月报、光伏 | 真实 VChart 2.2.3 画布，能看到五个时间点、负数和零线。列对齐、字号与本地模拟存在差异 |
| 审批 | 禁用按钮和状态可见。没有提供处理器，报告 missing_on_action |
| 33 行、超限 | 第一页分别为 1/7 与 1/2，保留图表。极值标签在社区版本中可能靠近折线 |
| 空表、重复横轴 | 空表显示文字和折线。重复横轴显示原始顺序的文字 |

esbuild 0.25.12 将这个独立入口及七份样本打成单包，JS 2,902,321 字节（gzip 836,991），CSS 42,256 字节。社区库实际使用的 VChart 与飞书文档标明的 1.6.x 版本不同，截图仅作非官方交叉检查。产品未引入社区渲染器、VChart 或 OpenUI。

### 内置边界与最小接入建议

- **宿主已内置**。Admin 的 [独立处理器](../crates/bifrost-admin/src/handlers/im_gateway/view_preview.rs) 限制请求并查询匿名通道能力，[转换器](../crates/bifrost-admin/src/im_gateway/view_preview/feishu_card.rs)与 Rust 离屏绘图负责生成数据。Web 工具箱和预览 API 可以直接使用。当前没有自动解析模型消息、注册插件入口、上传文件、选择收件人或扣分。
- **插件或 Runner 接入建议**。先让可信宿主按调用方现有权限代为请求 preview，插件只交付 ViewSpec，宿主展示返回结果。不要把管理凭据、地址、收件人、卡片脚本或业务参数交给生成端。无需加运行时。尚未注册自动触发的插件或工具。
- **将来如需分发**。另行授权后，在宿主显式确认收件人并针对实际账号重新协商能力、执行脱敏和大小检查。可复用 [messages.rs](../crates/bifrost-admin/src/handlers/im_gateway/messages.rs) 的 SendPartRequest、NativeCard 与上传后的 Image 以及 [ImProvider](../crates/bifrost-admin/src/im_gateway/provider.rs) 发送路径，保留幂等标识和文字降级。真实审批还需宿主绑定身份、对象和有效期，验签、去重并持久化决策。当前的演示卡片不能直接用于审批，也没有连接这些路径。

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

首轮检查校验、权限和绘图预算，运行 `cargo test -p bifrost-admin --lib view_preview`、独立转换测试和[六个真实场景](../human_tests/ui-preview.md)。复查改序、空表、长标签、窄屏、明暗主题和降级，移走转换工具的 node_modules 后在 web 目录执行 `pnpm run build`、`pnpm exec vitest run src/pages/ViewPreview src/pages/Toolbox` 并重跑 HTTP 和 UI 验证。Rust 按 rust-project-validate 执行格式、Clippy 和工作区测试。入口与约束同步到 README 和真实场景索引。

## 官方组件库对照

[独立离线目录与复测方法](../scripts/openui-gallery/README.md)覆盖 react-ui 0.20.8 的 Chat 和通用库。用真实 Renderer、同源预览 API 的 Card JSON 2.0 和 Rust PNG 逐项对照。没有客户端画面时只展示 JSON。仅限固定数据的开发工具，不接入产品运行时。插件中心入口与视图预览入口并存，插件未自动获得预览、分发或交易权限。

## 宿主组件树与回复

同一 POST 支持 `{"version":1,"view":{"type":"Tree","title":"周报","children":[{"type":"Text","style":"body","text":"本周已读三本书"}]}}`。完整示例见[展示、问答和混合](../web/src/pages/ViewPreview/fixtures/trees.json)。输入只携带数据。Rust 先按枚举和字段边界校验，再将同一实例交给离屏绘图、文本和已有飞书映射。响应 `web.tree` 加上 `type: "Tree"` 即为规范化 view。宿主 Web 用 React、Ant Design 和 ECharts 呈现。调整本地选项后点击「更新本地预览」，同一份 JSON 随新请求同步。原 Report 和 Review 输入继续可用。

| 节点 | 数据与边界 |
| --- | --- |
| Group | layout、title、active 和有序 children。最多 8 层、128 个节点。卡片、行、列表、步骤、分区、画廊和弹窗按内容流展示，标签、折叠和轮播取当前项。隐藏子树同样校验 |
| Text、Rule、Picture | 文本最多 4096 字，常用标题、提示、代码、粗体及段落。图片仅 dawn、lake、sunset 三个宿主素材，不接收 URL、文件或上传凭证 |
| Metrics、Table | 最多三项指标，表格 1–6 列、最多 120 行。空表明确标识。复用现有测量、中文换行和分页，超预算保留全文 |
| Plot | line、area、bar、horizontalBar、radar、pie、radial、singleStackedBar、scatter。最多 4 个 series、12 个标签，散点每组最多 24 对坐标，整数绝对值不超过 999999。折线和面积图缺值断开，正负柱分开堆叠。比例图一组非负且总量为正，雷达图至少三项非负值。PNG 图例保留完整数据 |
| Question | label、kind、options、disabled、current、required、min_length 和滑块 range。当前值必须符合选项和范围。微信只读提示排除禁用选项，不绘制可点击控件。无业务动作、权限、外链或交易参数 |

微信的 `reply` 优先提供自然语言问题和当前状态，纯问答没有 PNG。混合树只画展示节点，`text` 保留完整上下文。回复处理、身份、确认和幂等仍归宿主，未接真实回调。飞书沿用已有分栏、普通文本、折线、表格与 A12 映射，无法表达完整组合时返回空卡和说明。预览服务保持 64 KiB 输入、并发二、每批最多 3 页和 12 MiB 总 PNG 预算。

### 多层树的显示与诊断

`Group` 是数据与阅读顺序容器。Web 中 card 有边框，row 可水平换行，tabs、accordion、carousel 用本地选择器切换一个 active 分支。stack、list、steps、section、dialog、gallery、form 按纵向内容流显示，表单字段可交互。宿主没有通用弹窗层、轮播动画或栅格布局。PNG 对三种切换容器只遍历当前项。row 中相邻两段短文字能完整排下时并排，长文、表格和图表单列换行。相邻短标签、配图和简单组合卡按实测宽度排列，详见[紧凑排版](#紧凑排版与问题归属)。card 保留同页背景，section 标题有独立层次，list 与 steps 对多项文本编号。其余容器按输入次序展开。所有分支都计入深度和数量并接受校验。隐藏正文和问题不会进入当前文字或图片，切换提示可列出选项名。`web.tree` 仍含所有分支，隐藏状态不能用来授权或隔离敏感数据。

Tree 的 `image_status` 说明图片结果。HTTP 200 表示校验和预览成功。调用方应结合状态决定如何展示结果。

| 值 | 含义 |
| --- | --- |
| rendered / interaction_only | 已出图 / 纯问答，直接展示文字 |
| disabled / unsupported / busy | 显式关闭 / 缺通道图片能力 / 两个绘图许可都在使用 |
| partial | 本批已出图，仍有后续页。batch_limit 为 page_limit 或 total_bytes |
| plan_limit / component_too_tall | 超出整树排版保护上限 / 单组件放不进空白页 |
| table_limit / missing_glyph | 表格测量或分页失败（可含缺字） / 字形不可用 |
| image_bytes / total_bytes / encode_error | 单页字节超限 / 合计字节超限 / 编码失败 |

### 续取同一输入

`POST /_bifrost/api/im-gateway/view-preview?pages=3&from_page=1`。不传参数时从第 1 页取最多 3 张。既有 Report 和 Review 沿用原有行为。只有 Tree 支持续取。响应仍含 web、images、text 和 reply。另有 first_page、total_pages、next_page、page_message。请求页数为 0 时不绘图。非法参数或正常绘图时越界的起始页返回 400。

1. 检查 image_status。partial 表示本批有效，按 next_page 继续。rendered 且 next_page 为空表示本次已到末页。page_message 是可选只读说明，当前无实际回复处理。
2. 续取时提交同一份树和相同字体环境。示例中第 4 页起的请求是 `?from_page=4`。无需保存内容、授权令牌或上游 AST。输入或字体变化时从第一页重新开始。工具箱切换批次只保留页码历史，已编辑未应用的输入禁止翻页。
3. busy 可重试同一批。缺字、单件本身无法排入完整一页或超出绝对限制时返回明确状态和完整当前文字。每次校验全部节点并测量，再按当前批次逐页绘制，不构建整树大位图。

每张逻辑页宽 728、最高 2460，三倍绘制，最多 2184 × 7380。请求仍限 64 KiB、128 节点、8 层深、并发绘制 2。测量限 4096 个块和 128 个逻辑页。每批最多 3 张、单张不超过 10 MiB 与通道限制的较小值、合计不超过 12 MiB。按实测高度推进，标题尽量保留到首个正文块，图例与图形不拆。表头随页重复，宽表按列分组并重复首列键，过高单元格在行间拆分。顺序排版不承诺最少页数或整棵树无条件单图。详见[压力回归](../scripts/view-tree-stress/README.md)。

### 手机图文与官方组件对照

以隔离工具中的 OpenUI Chat 0.20.8 实际输出作参考。相同的阅读数据分别投影为 Card、OverviewCardBlock 和 LineChart，对照宿主的嵌套卡、指标和折线。能源样例比较跨零柱形和表格，活动样例比较扇区和图例。官方渲染器只在开发工具中加载。工具箱 Web 沿用现有宿主组件。

| 元素 | 对照观察和原生绘制规则 |
| --- | --- |
| 层级 | 官方标题和内容直接相邻。Tree 去掉固定品牌行和分区色条。按宽 728 逻辑像素排版，标题 40，指标 36，章节与图题 31，正文 26，辅助文字 22 至 25。展示宽 360 至 390 时约为一半大小 |
| 卡片和表格 | 同组共享白底，内部用浅灰区分指标和短行。常规圆角 24，短边限制半径，左右正文留白 48，卡间距 12 至 16。表头用细线分隔，长文向上对齐，数值列靠右 |
| 颜色 | 标题和数值用深灰蓝，辅助文字降低明度对比。正负值保留符号，配合绿色和砖红。首序列使用蓝色，后续按序使用青绿、紫色和橙色。图例按源数据顺序给出文字和原值 |
| 图表 | 官方图有交互提示。PNG 用完整数据替代悬停。折线、面积和竖柱能排下时，图例数值在横轴类别下对齐。按字宽分两行，密集的短标签可上下交错。仍然拥挤时省略轴标签并保留完整图例。数轴按 1、2、5 的十进制倍数取刻度，虚线网格，零线实线。点位始终以原值域计算。饼图图例按宽度选择侧排、下方双列或全宽单列，原始数值右对齐。官方示例显示百分比 |
| 可访问性 | PNG 只表达当前展示状态，正文、数值和自然语言问题同时可通过 text 和 reply 获取。网页的悬停、选择和表单输入不绘成可点击控件。预览无真实回复处理 |

复核时使用同一规范树请求新旧预览，保存两端原始 PNG 和全文。官方 Web 直接加载同源的组件参数。对照页可离线加载，浏览器画面只用来核对表达，不参与原生图片生成。

### 紧凑排版与问题归属

- 连续的根级文字、卡片内的短句、纯文字列表和步骤共用背景。Markdown 空行只计段间距。字号、文字色、删除线及输入顺序保留，能并排的短行取两项中较大的字号。表格行距不变。
- row、stack、section 和 gallery 中的相邻短标签按字形宽度换行。相邻图可排两至三列。无标题的简单卡片可排双列，支持首图和短文字。图形按列宽原生绘制，图注和文字测量不合适时回到纵排。独立的末尾两张大图尽量同页。不会将其他布局的所有子项强制排成网格。
- tabs、accordion 和 carousel 合并提示一次。列出所属分组、当前内容提示及其他选项的公开标题，无公开标题时用序号。隐藏分支的正文、值与问题不参与文字输出。同一组的提问不重复组名。只读预览不提交回复。
- 与 `cb47fbacd` 同源输入对照，嵌套示例的原图高度由 3582 降至 2601，四项短标签饼图由 2742 降至 1686，52 节点三页合计由 21228 降至 18396。宽度均为 2184。字体与内容影响实际尺寸，未改变像素或分页预算。
