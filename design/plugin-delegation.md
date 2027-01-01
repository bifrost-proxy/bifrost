# 插件跨会话任务委托

## 目标和边界

Manager 私聊租约只在当前轮次有效，最长 900 秒。原队列用摘要回查 credentials，导致已获准的延迟任务在 Lease 销毁后失败。保留这个默认边界。只有管理者在能力预览和确认两步指定相同的 delegate_seconds，宿主才会为后续 Manager 提案逐项签发委托。授权持续至撤销、重授或安装代次变化，每个任务的期限从入队开始，最长 7 天。到期时间不晚于计划执行时间的提案会令整个动作回滚。

- 签发只发生在宿主 Manager 写动作事务中。外部模型只读，不能直接获得写租约或创建委托。Worker 不能写，owner、普通成员及旧队列仍按原凭据验证。QuickJS、Agent 和成员没有授权或确认接口。涉及 HTTP、AI、通知、定时或跨插件调用仍须管理者按每笔输入批准。
- 委托表保存来源身份、会话标识的单向摘要、实例成员、原权限和精确挂载租约。Space 绑定含 binding、成员 epoch 和实例。跨插件分别冻结两侧。任务凭据摘要留空，既不留用原密钥也不签发后台登录凭据。
- 同一事务记录业务变化、回执、任务和审计。宿主指纹覆盖任务 ID、根 ID、实例、作用域、截止时间及完整票据，包括动作、能力、安装及授权代次、订阅、目标和输入。指纹用于防止错配，数据库须由宿主保护，不能防御有本地数据库写权限的人。
- 领取、重试、外部请求发送前和提交事务内校验工作租约、有效期、撤销标记、原权限及代次。删除重建和权限恢复不会恢复旧租约。终态不再领取，动作重放复用原回执。服务重启后可接管过期工作租约。外部请求结果不明时标记失败，绝不自动重发。
- 同一授权只允许声明的事件或目标动作，以及入队时已订阅的 job.completed 回调。回调绑定实际结果并继承原期限和撤销根，不能派生其他任务。单独撤销按根取消未完成任务，不影响同能力的其他任务。撤销不能追回已发出的请求或回滚已完成的本地结果。
- 只有 owner 可列出及检查授权。job.delegation_limit、job.delegate、job.undelegate、job.expired 记录配置、签发、撤销与待审批过期，其他运行结果沿用 job.attempt 和 job.succeeded。旧库增量建表，无需改写原任务。

## 验证

参见 [使用示例](../examples/plugins/async.md) 和 [真实场景](../human_tests/plugin-delegation.md)。运行 `cargo test -p bifrost-admin --lib plugins::tests::delegation` 检查租约真实销毁及隔离子进程迟发。使用测试时钟，既不调整系统时间也不注册 IM 调度任务。构建本地 CLI 后，运行 `bash e2e-tests/tests/test_plugin_delegation.sh` 核对授权契约，Unix 可额外执行 `BIFROST_TEST_DELEGATION_CLI=1 cargo test -p bifrost-admin --lib manager_notification_can_be_revoked_after_drop` 验证真实服务上的单项撤销。
