import { scenes, singles } from "./scenes.mjs";
const j = JSON.stringify;
const monthly = scenes.month.view;
const [metrics, series, ledger] = monthly.components;
const table = (t) =>
  "Table([" +
  t.columns
    .map(
      (label, i) =>
        "Col(" + j(label) + "," + j(t.rows.map((row) => row[i])) + ")",
    )
    .join(",") +
  "])";
const line = (s) =>
  "LineChart(" +
  j(s.labels) +
  ",[Series(" +
  j(s.title) +
  "," +
  j(s.values) +
  ')],"linear")';
const entities = (m) =>
  "EntityList(" +
  j(
    m.items.map(({ label, value }) => ({
      left: label,
      right: value,
      rightVariant: "number",
    })),
  ) +
  ',"default")';
export function approval(view) {
  const buttons =
    "Buttons([" +
    view.choices.map((c) => "Button(" + j(c.label) + ")").join(",") +
    "])";
  return {
    buttons,
    review: [
      "CardHeader(" + j("演示 · " + view.summary.title) + ")",
      "TextContent(" + j(view.summary.body) + ")",
      entities(view.components[0]),
      buttons,
    ],
  };
}
// Offline schema check uses the fixed A12 fixture. The build verifies this
// against the host response before embedding any data in the gallery.
const { review, buttons } = approval({
  summary: {
    title: "兑换积木 · A12",
    body: "小满申请兑换一套积木。家长同意后仍需本人确认。演示不会扣分。",
  },
  components: [
    {
      items: ["当前积分", "需用积分", "预计剩余"].map((label, i) => ({
        label,
        value: ["5", "2", "3"][i],
      })),
    },
  ],
  choices: [{ label: "同意 A12" }, { label: "拒绝 A12" }],
});
export const approvalFixture = { review, buttons };
export const photos = ["#6085ec", "#32af9a", "#e5a352"].map(
  (color, i) =>
    "data:image/svg+xml;base64," +
    Buffer.from(
      '<svg xmlns="http://www.w3.org/2000/svg" width="360" height="215"><rect width="360" height="215" fill="' +
        color +
        '"/><circle cx="' +
        (90 + i * 80) +
        '" cy="74" r="36" fill="#fff1c3"/><path d="M0 155L85 89L172 171L236 116L360 194V215H0" fill="#183553"/></svg>',
    ).toString("base64"),
);
const img = j(photos[0]),
  icon = 'Icon("sun")';
const groupNames = {
  scene: "同源场景",
  chart: "图表",
  content: "内容与数据",
  layout: "布局",
  form: "表单与操作",
  cards: "组合卡片",
  probe: "注册边界",
};
export function examples(mode) {
  const chat = mode === "chat";
  const list = [];
  function add(group, id, title, body, hint = "", scene = null) {
    const children = Array.isArray(body) ? body.join(",\n  ") : body;
    const response =
      "root = " + (chat ? "Card" : "Stack") + "([\n  " + children + "\n])";
    list.push({ id, group: groupNames[group], title, response, hint, scene });
  }
  for (const [id, title] of Object.entries({
    month: "积分月报",
    energy: "光伏 · 正负值",
    review: "家庭审批",
    long: "长表 · 33 行",
    empty: "空表 · 极值",
    duplicate: "重复分类",
    overflow: "长文 · 90 行",
  })) {
    const v = scenes[id].view;
    add(
      "scene",
      id,
      title,
      id === "review"
        ? review
        : [
            "CardHeader(" + j(v.summary.title) + ")",
            "TextContent(" + j(v.summary.body) + ")",
            ...v.components.map((c) =>
              ({ Table: table, Chart: line, Metrics: entities })[c.type](c),
            ),
          ],
      id === "review"
        ? "审批数据取自 A12 演示。官方按钮只记录本地事件，未绑定审批状态机。"
        : "三端取自同一份固定 ViewSpec。对照的是数据，不假定分页、排序、排版一致。",
      id,
    );
  }
  const labels = j(series.labels),
    values = j(series.values);
  const pairs = labels + ',[Series("积分",' + values + ")]";
  for (const [id, title, params] of [
    ["LineChart", "折线", pairs + ',"linear"'],
    ["AreaChart", "面积", pairs + ',"natural"'],
    ["BarChart", "柱状", pairs + ',"grouped"'],
    ["HorizontalBarChart", "条形", pairs + ',"stacked"'],
    ["RadarChart", "雷达", pairs],
    ["PieChart", "饼图", labels + "," + values],
    ["RadialChart", "径向", labels + "," + values],
    ["SingleStackedBarChart", "单条堆叠", labels + "," + values],
    [
      "ScatterChart",
      "散点",
      '[ScatterSeries("积分",[' +
        series.values
          .map((v, i) => "Point(" + (i + 1) + "," + v + ")")
          .join(",") +
        '])],"时段序号","积分"',
    ],
  ])
    add(
      "chart",
      id,
      title,
      id === "LineChart" ? line(series) : id + "(" + params + ")",
      "月报五期数据。散点横轴使用 1–5 序号。",
      id === "LineChart" ? "LineChart" : null,
    );
  add(
    "chart",
    "negative",
    "跨零折线",
    line(scenes.energy.view.components[1]),
    "光伏原始值 −16、24、−8。",
    "negative",
  );
  add(
    "chart",
    "donut",
    "半环",
    "PieChart(" + labels + "," + values + ',"donut","semiCircular")',
  );
  add(
    "chart",
    "multi",
    "双序列堆叠",
    "BarChart(" +
      labels +
      ',[Series("积分",' +
      values +
      '),Series("上月",[12,22,14,15,5])],"stacked")',
  );
  add(
    "chart",
    "step",
    "阶梯与缺值",
    "LineChart(" + labels + ',[Series("积分",[18,32,null,42,14])],"step")',
  );
  const content = (id, title, body, hint = "", scene) =>
    add("content", id, title, body, hint, scene);
  for (const [id, title] of [
    ["Card", "卡片"],
    ["CardHeader", "卡片标题"],
    ["TextContent", "正文"],
  ]) {
    const { summary } = singles[id].view;
    const pair =
      "CardHeader(" +
      j(summary.title) +
      "),TextContent(" +
      j(summary.body) +
      ")";
    add(
      id === "Card" ? "layout" : "content",
      id,
      title,
      id === "Card" && !chat ? "Card([" + pair + "])" : pair,
      "ViewSpec 要求摘要同时包含标题与正文。",
      id,
    );
  }
  content("InlineHeader", "行内标题", 'InlineHeader("能耗分析","三个时段")');
  content(
    "MarkDownRenderer",
    "Markdown",
    'MarkDownRenderer("**本周记录**\\n\\n- 阅读 18 次\\n- 骑行 4 次","sunk")',
  );
  content(
    "Callout",
    "消息状态",
    ["info", "warning", "error", "success", "neutral"].map(
      (s, i) =>
        'Callout("' +
        s +
        '","' +
        ["提示", "注意", "失败", "完成", "等待"][i] +
        '","' +
        s +
        '")',
    ),
  );
  content(
    "TextCallout",
    "文字提醒",
    ["neutral", "info", "warning", "success", "danger"].map(
      (v) => 'TextCallout("' + v + '","' + v + '","本地演示")',
    ),
  );
  content("CodeBlock", "代码块", 'CodeBlock("json","{\\"balance\\":156}")');
  content("Image", "行内图片", 'Image("山景",' + img + ")");
  content("ImageBlock", "图片块", "ImageBlock(" + img + ',"山景")');
  content(
    "ImageGallery",
    "多图",
    "ImageGallery(" +
      j(
        photos.map((src, i) => ({
          src,
          alt: "山景 " + i,
          details: "本地示例",
        })),
      ) +
      ")",
    "点击图片查看。",
  );
  content("Table", "列式表格", table(ledger), "纯文本列。", "Table");
  content(
    "EditableTable",
    "可编辑表格",
    'EditableTable("grid",[{"type":"text","key":"task","header":"项目"},{"type":"number","key":"points","header":"积分"}],[{"id":"a","values":["阅读",54]},{"id":"b","values":["骑行",20]}])',
    "选中单元格后再点一次编辑。",
  );
  content(
    "EntityList",
    "键值数据",
    entities(metrics),
    "同一组指标，布局不同。",
    "EntityList",
  );
  content("TagBlock", "标签组", 'TagBlock(["阅读","运动","家务"],"md")');
  const items =
    'ListBlock([ListItem("阅读","18 次"),ListItem("骑行","4 次")],"number")';
  content(
    "ListBlock",
    "列表",
    items,
    chat ? "" : "通用库 Stack 的 children 允许任意节点。",
  );
  const layout = (id, title, body, hint) =>
    add("layout", id, title, body, hint);
  const a = 'TextContent("周内 108 分")',
    b = 'TextContent("周末 20 分")';
  layout("Separator", "分隔线", [a, 'Separator("horizontal")', b]);
  layout(
    "Tabs",
    "标签页",
    'Tabs([TabItem("a","周内",[' + a + ']),TabItem("b","周末",[' + b + "])])",
    "切换页签。",
  );
  const acc =
    'Accordion([AccordionItem("a","周内",[' +
    a +
    ']),AccordionItem("b","周末",[' +
    b +
    "])])";
  layout(
    "Accordion",
    "折叠区",
    chat ? 'Tabs([TabItem("a","积分明细",[' + acc + "])])" : acc,
    "Chat 通过 TabItem 容纳 Accordion。",
  );
  layout(
    "Carousel",
    "轮播",
    "Carousel([[" + a + "],[" + b + ']],"sunk")',
    "左右滑动。",
  );
  layout(
    "Steps",
    "步骤",
    'Steps([StepsItem("已提交","等待家长审批"),StepsItem("已通过","等待本人确认")])',
  );
  if (chat) {
    layout(
      "FollowUpBlock",
      "追问",
      'FollowUpBlock([FollowUpItem("哪些项目得分最多？"),FollowUpItem("查看上月结余")])',
      "点击仅捕获本地事件。",
    );
    layout(
      "SectionBlock",
      "分区",
      'SectionBlock([SectionItem("a","周内",[' +
        a +
        ']),SectionItem("b","周末",[' +
        b +
        "])],true)",
      "点击标题展开或收起。",
    );
  } else {
    layout(
      "Stack",
      "弹性布局",
      "Stack([" + a + "," + b + '],"row","m","center","between",true)',
    );
    layout(
      "Modal",
      "对话框",
      'Modal("积分明细",true,[' + a + "," + b + '],"sm")',
      "按 Esc 或点击关闭，重置可重新打开。",
    );
  }
  const controls = [
    [
      "Input",
      "文本",
      'Input("topic","至少两个字","text",{"required":true,"minLength":2})',
    ],
    ["TextArea", "多行文本", 'TextArea("notes","填写本地备注",3)'],
    [
      "Select",
      "单选下拉",
      'Select("period",[SelectItem("a","本周"),SelectItem("b","本月")],"选择周期")',
    ],
    ["DatePicker", "选择日期", 'DatePicker("date","single")'],
    ["range", "日期范围", 'DatePicker("period","range")'],
    ["Slider", "滑块", 'Slider("goal","discrete",0,100,10,[40],"目标")'],
    [
      "CheckBoxGroup",
      "勾选",
      'CheckBoxGroup("tasks",[CheckBoxItem("阅读","每晚","a",true),CheckBoxItem("骑行","周末","b",false)])',
    ],
    [
      "RadioGroup",
      "单选",
      'RadioGroup("day",[RadioItem("周六","上午","sat"),RadioItem("周日","下午","sun")],"sat")',
    ],
    [
      "Chips",
      "多选标签",
      'Chips("tags","multiple",[ChipItem("a","阅读"),ChipItem("b","户外"),ChipItem("c","不可选",' +
        icon +
        ",true)])",
    ],
    [
      "OptionCards",
      "选项卡",
      'OptionCards("choice","single",[OptionCard("a","户外","骑行",' +
        icon +
        '),OptionCard("b","室内","阅读"),OptionCard("c","未开放","禁用",' +
        icon +
        ",true)])",
    ],
  ];
  function form(fields) {
    return (
      'Form("demo",Buttons([Button("本地提交")]),[' +
      fields
        .map(([, label, body]) => 'FormControl("' + label + '",' + body + ")")
        .join(",") +
      "])"
    );
  }
  const control = (
    id,
    title,
    body,
    hint = "修改字段后本地提交，下方可查状态。",
  ) => add("form", id, title, body, hint);
  control(
    "Form",
    "校验与提交",
    form(controls.slice(0, 3)),
    "先空提交，再输入至少两个字。不会保存或发送。",
  );
  for (const [id, title, body] of controls)
    control(id, title, form([[id, title, body]]));
  add(
    "form",
    "Buttons",
    "审批按钮",
    buttons,
    "按钮只能由 A12 宿主生成。飞书保留完整禁用按钮和必要的审批上下文，微信仅有文字指令。",
    "review",
  );
  control(
    "IconButton",
    "图标按钮",
    'IconButton("收藏",Icon("star"))',
    "点击查看事件。",
  );
  const boundary = chat
    ? "Chat 的 Card 未声明此子项。此处仅探测 Renderer 是否宽容显示，不能作为合法嵌套。"
    : "置于通用 Stack 的开放 children 中。";
  add("probe", "Label", "独立标签", 'Label("目标积分")', boundary);
  add(
    "probe",
    "SwitchGroup",
    "开关组",
    'SwitchGroup("alerts",[SwitchItem("周报","每周一次","weekly",true),SwitchItem("月报","每月一次","monthly",false)],"card")',
    boundary,
  );
  add(
    "probe",
    "Slice",
    "未引用的数据项",
    'Slice("第 1 周",18)',
    "注册实现返回 null，两个 schema 均没有引用它。仅探测空输出，饼图使用数组。",
  );
  const cards = (id, title, body) => add("cards", id, title, body);
  const lhs =
    "IconText(" + icon + ',"info","md","阅读","每晚",true,"horizontal")';
  const rhs =
    "ImageText(" + img + ',"山景","骑行","周末",true,"horizontal",36)';
  const plain = 'Text("number","54","分","text","md")',
    bold = 'BoldText("number","20","分","text","md")';
  cards(
    "SnippetCardBlock",
    "简报卡",
    'SnippetCardBlock([SnippetCardItem("a",' +
      lhs +
      "," +
      plain +
      '),SnippetCardItem("b",' +
      rhs +
      "," +
      bold +
      ')],"grid",true)',
  );
  cards(
    "OverviewCardBlock",
    "概览卡",
    'OverviewCardBlock([OverviewCardItem("a",' +
      lhs +
      ',MetricIndicatorInline("54","分",{"direction":"up","value":12})),OverviewCardItem("b",' +
      rhs +
      ',MetricIndicatorInline("20","分",{"direction":"down","value":4}))],"grid",true)',
  );
  cards(
    "ContextCardBlock",
    "上下文卡",
    'ContextCardBlock([ContextCardItem("a",Tag("本周",' +
      icon +
      ',"md","info"),"建议运动"),ContextCardItem("b","下周","安排阅读","gray")],"grid",true)',
  );
  cards(
    "CompositeCardBlock",
    "组合卡",
    'CompositeCardBlock([CompositeCardItem("a",ImageTextLarge(' +
      img +
      ',"山景","山间","骑行",true),[' +
      plain +
      '],{"price":MetricIndicatorWithStrikethrough("20","分","30")}),CompositeCardItem("b",' +
      rhs +
      ",[" +
      bold +
      '])],"grid",true)',
  );
  cards(
    "VisualCardBlock",
    "视觉卡",
    "VisualCardBlock([VisualCardItem(" +
      bold +
      ',"a",' +
      img +
      ',Tag("周末"),"山景"),VisualCardItem(' +
      bold +
      ',"b",' +
      j(photos[1]) +
      ',Tag("户外"),"山景")],"grid",true)',
  );
  // Keep arrow navigation, the grouped picker and the exported order identical.
  return Object.values(groupNames).flatMap((group) =>
    list.filter((x) => x.group === group),
  );
}
