# OpenUI 两库离线对照

独立开发工具。固定 [react-ui 0.20.8](https://www.npmjs.com/package/@openuidev/react-ui/v/0.20.8) 和 react-lang 1.4.3，均采用 MIT 许可。使用上游 genui-lib 的两份 createLibrary 实例、官方 Renderer 和样式。主产品、Web 构建和 [受限 Lang 转换器](../openui-preview) 均不引用此目录。没有新增产品依赖、消息路由或降级策略。

## 构建与复测

Node 22，在本目录执行。预先启动[隔离预览](../../design/ui-preview.md)，将示例端口替换为独立实例的回环端口。构建要求有中文字体。仅构建时访问该端口的 CSRF 和 view-preview 接口，拒绝重定向。

```sh
npm ci --ignore-scripts
npm test
npm run build -- 18863
python3 -m http.server 18864 --bind 127.0.0.1 --directory ../../target/view-preview/openui-gallery
```

用 Bifrost 浏览器独立测试标签打开 http://127.0.0.1:18864/ 。另开终端在本目录运行以下命令，使用已认领的专用测试标签。脚本切换视口和样例，结束后重置视口并回到初始地址。

```sh
npm run verify -- /path/to/bifrost TEST_TAB_ID
```

静态入口在 `target/view-preview/openui-gallery/index.html`。挂载只需 HTML 和它引用的两个相对资源 `assets/index-*.js`、`assets/index-*.css`。含官方库和高清图片约 24 MB，建议启用压缩。JSON 和图片都内嵌，页面不请求 API 或第三方资源。默认 Chat，示例直链可用 `?component=Series`、`?library=general&component=Modal`、`?sample=long`。切换保留其他查询参数。只有固定样例能进入 Renderer，未开放自由输入、工具执行、外链、回调或 IM 发送。表单状态只在本页展示。

## 如何读结果

- `registry.json` 从组件 name 去重，每行包含分组、显式父级引用、示例、现有输出、飞书文档相关项和语义差距。开放的 Stack.children 不枚举父级。两套 `*.schema.json` 是官方 toJSONSchema 原始结果，`*.samples.json` 为官方解析器检查后的样例源文本和组件名。枚举变化、样例缺漏、解析错误和 Zod 属性错误会阻断构建。
- Chat 84、通用 82、并集 86。Chat 独有 FollowUpBlock、FollowUpItem、SectionBlock、SectionItem。通用独有 Stack、Modal。Card、TabItem、AccordionItem、Carousel 的直接 schema 不同，Tabs 与 Accordion 经子项间接变化。Chat 的 Accordion 在 TabItem 中。Label、SwitchGroup 在 Chat 的 Card 下能显示但超出所列子项。Slice 的实现返回 null，两库均无引用它的父项，饼图用标签和值数组。
- `npm run verify` 生成两库各自的 `*.results.json`、`*.interactions.json` 和按注册项汇总的 `verified.json`。每库 64 个原始样例和 3 个宿主验收样例，逐项检查 DOM、图元、图片解码、错误、页宽、JSON 版本、原图尺寸及分页。子项的证据是包含它的父例，不能解释为独立控件测试。交互覆盖输入校验、选择、禁用、保存、切换、折叠、弹窗和本地事件。不会触达外部系统。
- Web 由官方 Renderer 实际执行。原有七个完整场景使用固定 ViewSpec。新增展示、问答和混合场景直接从 Tree 生成官方调用。飞书只显示实际生成的 [Card JSON 2.0](https://open.feishu.cn/document/feishu-cards/card-json-v2-components/component-json-v2-overview)，没有官方客户端画面。微信显示真实 Rust PNG 和文字。长表三页，超限场景按现有行为仅有文字。A12 只有宿主固定上下文，JSON 按钮禁用，PNG 无点击行为。
- 使用 `?sample=display`、`?sample=interaction`、`?sample=mixed` 查看三类宿主输入。九类图表和表格从宿主返回的规范树生成官方调用。其他固定官方样例保留原组件和样式，通过离线适配器将其内容一次性导入宿主结构。没有运行时通用 Lang 解释器。对照页的 JSON、文字和图片为构建时初态快照，网页的本地交互不会重绘这些静态资源。
- `tree-coverage.json` 逐个记录静态结果。原生 PNG、自然语言、限额文字和无视觉节点分别标识。每份规范 JSON 和实际文字、图片、可用的飞书卡片均在 `trees/{chat,general}/`。将输入粘贴进工具箱视图预览，改动数据后重新渲染即可动态验证。注册项中的 legacyReportAndReview 仅描述旧格式差距，projection 和 observed 对应该次构建与实测。
- 微信按手机单列阅读顺序展开卡片，展示当前页内容。选项、提交及翻页交互用自然语言表达。图片只支持随包的三种本地风景，富文本限换行、重点及代码文本。宿主保留内容与顺序，不复刻图标、轮播动画、浮层、嵌套多列样式或完整富文本语法。飞书只输出当前映射完整的组合，不推断新类型。
