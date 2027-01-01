# 本地插件开发

1. 将业务拆成成员角色、可见字段、只读查询、写入与待审批动作。先用合成数据。运行 `bifrost plugin dev new notes --id daily`，目录须为空或不存在。
2. 编辑 manifest.json。id 决定 /_bifrost/apps/daily，title 可改。首个获准的 view 为默认界面。query 只能是空输入的 read。字段类型为 string、integer、number、boolean、array、object。collections 显式配置 policy，省略会共享。own 由宿主绑定成员。
3. main.js 返回同步动作对象，签名为 (input, host)。使用 host.db.query、insert、aggregate 和 host.context.member。禁止 SQL、网络、动态加载和自行验证身份。需要任务时按授权声明 capabilities 并经 host.jobs.enqueue 提交提案，入队不代表完成。
4. declarative 支持 statistic、list、chart、table 和 form。tree 查询输出 {tree:{title,children}}，例如 children 为 [{type:"Text",style:"body",text:"本周"}]。写动作另用 form 绑定。react 使用 view.js 的 Bifrost.mount，沙箱只经 sdk.run 调用当前 actions。不要接收管理凭据。需要独立审批时在 manifest 配置 approvals，由宿主试算、申请、他人批准、本人执行。
5. 执行 `bifrost plugin dev check notes`。编辑 tests.json，按顺序给出 action、input、expect（完整输出），至多 32 项。运行 `bifrost plugin dev test notes --mount 0`。每次创建临时库，用指定授权组合的测试成员执行，不启动网关、任务泵或后台服务。根据失败步骤修正后重跑。校验脚本不等于验证真实浏览器。
6. 提交说明、测试与包供审查。不得自行安装到生产、发放权限或发送消息。显式授权后才由管理员安装、创建实例和绑定成员，更新包要递增版本。
