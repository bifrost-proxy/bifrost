// Capability audit, not a conversion table. No execution or fallback rules.
const rows = [
  [
    "Card",
    "header + body",
    "月报容器",
    "仅对照根卡，未保留通用嵌套、排列和来源。",
  ],
  ["CardHeader", "header", "Summary.title", "副标题与层级没有通用映射。"],
  ["TextContent", "div", "Summary.body", "仅摘要文字，未映射任意字号、字重。"],
  [
    "EntityList",
    "column_set + div",
    "Metrics",
    "仅同一组数值，非两列键值列表，最多三项。",
  ],
  [
    "LineChart Series",
    "chart",
    "Chart",
    "仅单序列有限整数折线，无缺值、阶梯、多序列和点选联动。",
  ],
  [
    "Table Col",
    "table",
    "Table",
    "仅根级纯文本列，不保留单元格组件、操作或排序状态。",
  ],
  [
    "Buttons Button",
    "button",
    "Review A12",
    "仅固定演示按钮，JSON 禁用回调，PNG 仅附指令，无通用动作。",
  ],
  [
    "AreaChart BarChart RadarChart HorizontalBarChart PieChart RadialChart SingleStackedBarChart ScatterChart ScatterSeries Point",
    "chart",
    null,
    "平台有图表容器，未逐型验证 VChart。当前只生成单序列折线。",
  ],
  ["Slice", null, null, "未被两库 schema 引用，官方实现返回 null。"],
  [
    "MarkDownRenderer CodeBlock",
    "markdown",
    null,
    "没有任意富文本或代码输入。审批固定状态文案不等于支持 Markdown。",
  ],
  [
    "Image ImageBlock ImageText ImageTextLarge",
    "img",
    null,
    "无上传、图片键、外链或图片控件。",
  ],
  ["ImageGallery", "img_combination", null, "没有多图资源及预览状态。"],
  ["Separator", "hr", null, "没有独立分隔组件。"],
  ["Form FormControl", "form", null, "没有字段、提交、校验和错误反馈。"],
  ["Input TextArea", "input", null, "无输入值或校验规则绑定。"],
  [
    "Select SelectItem",
    "select_static",
    null,
    "未接入下拉选项、选中值和回传。",
  ],
  ["DatePicker", "date_picker", null, "未接入日期或范围选择。"],
  [
    "CheckBoxGroup CheckBoxItem",
    "checker",
    null,
    "未接入勾选、组合值和默认值。",
  ],
  [
    "Accordion AccordionItem SectionBlock SectionItem",
    "collapsible_panel",
    null,
    "未接入面板或展开状态。",
  ],
  ["IconButton", "button", null, "没有独立图标按钮或点击回调。"],
  ["Stack", "column_set", null, "未支持任意布局、换行或对齐。"],
  [
    "CompositeCardBlock CompositeCardItem ContextCardBlock ContextCardItem OverviewCardBlock OverviewCardItem SnippetCardBlock SnippetCardItem VisualCardBlock VisualCardItem",
    null,
    null,
    "未定义组合卡结构、响应式布局和点击语义。",
  ],
  [
    "Chips ChipItem OptionCards OptionCard RadioGroup RadioItem Slider SwitchGroup SwitchItem",
    null,
    null,
    "没有等价的选项、控件值、禁用状态和交互回传。",
  ],
  ["EditableTable", null, null, "仅有只读表格，不能编辑。"],
  [
    "TabItem Tabs Modal Carousel Steps StepsItem FollowUpBlock FollowUpItem",
    null,
    null,
    "无对应的切换、弹窗、步骤或追问状态。",
  ],
  [
    "Icon IconText Tag TagBlock Text BoldText Label InlineHeader TextCallout Callout MetricIndicatorInline MetricIndicatorWithStrikethrough ListBlock ListItem",
    null,
    null,
    "没有对应的结构化样式和子项语义。",
  ],
];
export function audit(name) {
  const matches = rows.filter(([ids]) => ids.split(" ").includes(name));
  if (matches.length !== 1) throw Error("Missing or duplicate audit: " + name);
  const [, feishuReference, sharedData, loss] = matches[0];
  return {
    feishuReference,
    sharedData,
    loss,
    feishu: sharedData ? "partial" : "none",
    weixin: sharedData ? "partial" : "none",
  };
}
