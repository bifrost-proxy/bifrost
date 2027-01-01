# 插件事件与受控任务

## 契约和事务

在现有 plugins.sqlite3 上增量创建 async_ 前缀表。包声明精确能力、资源和发起写动作。安装、普通动作权限及实例能力授权相互独立。管理者检查清单后用短期预览码绑定具体实例、安装代次和资源，敏感任务还须按输入逐次预览和确认。复用 owner_auth 的风险分级、决定与凭据脱敏和 ImScheduler 的下次运行预览。无外部渠道或后台服务配置变更。插件没有确认、授权或身份参数。

QuickJS 的同步 host.events.emit 和 host.jobs.enqueue 仅返回提案序号。宿主在写入回执的短事务内重新解析和授权全部提案，原子持久化快照、版本、审计、outbox 和回执中的 jobs。事务失败则全体撤销。动作回放不再次投递。服务启动后独立执行器领取到期任务，不在 QuickJS 或持有 SQLite 写锁时等待网络。默认执行时复查凭据摘要对应的有效期、原实例权限、能力授权代次和目的权限。工作租约与重试次数持久化，限流和大小限制在服务端生效。

同实例按主题显式订阅写动作，消费固定输入 event 和受信 host.event。任务结果可经 job.completed 投递给后续动作。消费者默认沿用原凭据，显式开通的 [Manager 委托](plugin-delegation.md) 仅绑定指定任务和回调，不能越过角色权限或 Worker 限制。链路限制重复路由、深度、扇出与总量。撤销或重建订阅不会把排队事件交给新的接收者。外部 I/O 已经发出后无法撤回，取消会阻止后续本地提交。见 [SDK 与示例](../examples/plugins/async.md)。

## 验证和交付

- 第一轮复核事务、原凭据撤销、去重、重启、失败路径和拒绝越权，修复后运行 cargo test -p bifrost-admin --lib plugins 和 cargo test -p bifrost-script plugin。
- 第二轮复核 CLI/API、Web 管理面、亮暗主题和示例。复跑 CLI 合约、Web tsc、Vitest、隔离服务 E2E 和 [真实用例](../human_tests/plugin-async.md)。失败继续修复复测。
- 按 rust-project-validate 执行格式与 clippy，工作区和远端 CI 由联合交付统一验证。保持开发文档、真实用例和索引同步。
