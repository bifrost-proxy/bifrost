# 本地插件开发

1. 将业务拆成成员角色、可见字段、只读查询、写入与待审批动作。先用合成数据。运行 `bifrost plugin dev new notes --id daily`，目录须为空或不存在。
2. 编辑 manifest.json。id 决定 /_bifrost/apps/daily，title 可改。首个获准的 view 为默认界面。query 只能是空输入的 read。字段类型为 string、integer、number、boolean、array、object。每个集合必须且只能声明 policy 或 shared:true。共享集合按动作授权，私有数据使用 policy。own 由宿主绑定成员。
3. main.js 返回同步动作对象，签名为 (input, host)。使用 host.db.query、insert、aggregate 和 host.context.member。禁止 SQL、网络、动态加载和自行验证身份。需要任务时按授权声明 capabilities 并经 host.jobs.enqueue 提交提案，入队不代表完成。
4. declarative 支持 statistic、list、chart、table 和 form。tree 查询输出 {tree:{title,children}}，例如 children 为 [{type:"Text",style:"body",text:"本周"}]。写动作另用 form 绑定。react 使用 view.js 的 Bifrost.mount，沙箱只经 sdk.run 调用当前 actions。不要接收管理凭据。需要独立审批时在 manifest 配置 approvals，由宿主试算、申请、他人批准、本人执行。
5. 执行 `bifrost plugin dev check notes`。编辑 tests.json，按顺序给出 action、input、expect（完整输出），至多 32 项。运行 `bifrost plugin dev test notes --mount 0`。每次创建临时库，用指定授权组合的测试成员执行，不启动网关、任务泵或后台服务。根据失败步骤修正后重跑。校验脚本不等于验证真实浏览器。
6. 提交说明、测试与包供审查。不得自行安装到生产、发放权限或发送消息。显式授权后才由管理员安装、创建实例和绑定成员，更新包要递增版本。

## 从一句需求开始

例如“记录我读的书名、每次分钟数，并能在手机和报表查看累计时间”。开发 Agent 先提炼角色、输入、边界和三个可执行验收例，再选择起点并编辑生成的文件。以下命令只用本地模板，不请求模型，支持“阅读/读书/reading”和“笔记/notes”两类关键词。含两类或都没有时拒绝猜测。其他需求从 notes 起步，由作者或受托 Agent 按实际业务改写。不要把提示词拼入代码、HTML、身份或权限字段。

```bash
bifrost plugin dev components Table --channel feishu
bifrost plugin dev new journal --id reading --request '记录本人阅读书名和分钟'
bifrost plugin dev check journal
bifrost plugin dev test journal --mount 0 > review.json
```

- 注册表 v1 覆盖 web、wechat（单页 PNG）、feishu（原生卡片）、svg、text。省略过滤条件查看全表。MCP plugin 也可用 {"op":"components","name":"Plot","channel":"svg"}。组件名区分大小写。native 表示原生，conditional 需要满足布局、预算或字体等条件，fallback 是可读替代，unsupported 需要其他视图。实际渲染由宿主决定，发现不会授权。预览地址 /_bifrost/view-preview。
- 新集合显式声明 owner 和 own 读写投影。不要把私有记录放入共享快照。main.js 必须是单个对象表达式，末尾不加分号。模板中的书名和时长在动作内校验。React 页面用 type=button 触发 SDK，原生表单提交受沙箱限制。
- React 的 pairedTree 必须指向本包同一 query、相同动作集合的 Tree。使用同一数据版本和当前实例授权，不支持跨包引用、二次跳转、字段覆盖。plugin view desk journal 仅输出该成员可见的 Tree。未配对时要求打开已授权 Web 页面。不要执行或截取插件 HTML。Tree 控件与消息只表达状态，不能发起实际审批。
- 故意将 tests.json 第 2 项 expect.saved 改为 false。复跑应非零退出，case=2，action=record。检查实际产品行为后修正相应文件，重跑直到通过。不能放宽权限来跳过错误。review.json 应包含安装内容 digest、版本、配对、授权组合下的测试数和 Tree 组件。digest 不含独立测试与说明文件。
- 在全新回环服务用合成成员打开业务直链，使用 Bifrost 浏览器实测写入、跨视图刷新和撤权。将截图、实际输出、未覆盖项与源目录交给审核者。分别记录哪些是 Agent 写的代码、模板生成、模拟 Runner、真实模型调用或人工修正。测试用例通过不代表已验证所有权限或真实投递。禁止以测试为由连接正式服务、申请额外权限或发送真实消息。
