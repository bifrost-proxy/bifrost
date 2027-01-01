# Manager Mailbox 隔离回归

在临时数据目录中启动测试内置的 loopback HTTP 服务、合成 Provider 和 mock runner。禁止连接真实 IM。运行 `cargo test -p bifrost-admin --lib mailbox -- --test-threads=1`，CLI 用 `cargo test -p bifrost-cli mailbox`。仅在一次性测试虚拟机中执行。每个用例使用独立临时目录。

| 编号 | 操作与原问题 | 修复后预期 |
|---|---|---|
| MB-01 | 为微信 A 创建绑定任务，写入 inbox，切换为 B，用旧任务分别 POST notify 和 inbox，读取旧邮件及两种上下文。旧版继续接收 | 两次均拒绝，不注入或投递。恢复 A 后原绑定可用 |
| MB-02 | 禁用 runner，合批 Worker 和 Mailbox，再令发送失败。旧版丢掉邮件并置已读 | 回退含两类消息，失败保留未读。成功或明确 NO_ACTION 才消费 |
| MB-03 | 发送正文相同的两封邮件，重试第一批。旧版按文本去重 | 不同 ID 分开发送，重试使用相同标识 |
| MB-04 | 在隔离远端执行器记录 remote exec 参数，运行 agent report。旧版缺少任务环境 | 只传本任务身份，父端核验任务，拒绝错配 |
| MB-05 | 创建话题、错绑话题、删除绑定，再触发回退。旧版可能发送至主群 | 仅正确绑定回复 root，错绑或缺失不发送 |
| MB-06 | TTL 到期后重启，两个连接并发发信，旧版重置计数 | 冷却和累计上限保留，最多一次获得余额 |
| MB-07 | 回调期间排入正常用户消息，旧版用户轮次沿用 hop | 回调内降级，用户轮次可正常 notify |

结束后关闭测试进程，释放临时目录及本地监听，不触碰已安装的服务。

### 远程入口复核

在同一个临时测试环境执行下列命令。测试使用独立父端与远端网关、临时配对执行器及真实 CLI。只允许回环流量。

```sh
cargo build --locked -p bifrost-cli --bin bifrost
BIFROST_MAILBOX_TEST_CLI="$PWD/target/debug/bifrost" cargo test --locked -p bifrost-admin --lib mailbox_remote_exec_cli_round_trip -- --ignored --test-threads=1
```

核对错任务回报被拒绝，父端收到一封正确任务的邮件，远端邮箱为空。

### 授权、迁移和恢复回归

1. 在回环网络内运行 `cargo test --locked -p bifrost-admin --lib mailbox -- --test-threads=1` 和 `cargo test --locked -p bifrost-cli --lib mailbox -- --test-threads=1`。使用独立的 HOME 和数据目录，检查未授权、冲突声明、跨租户、会话清空和凭据过期均拒绝。合法管理员 CLI 能列出收件箱，Worker 只能回报。
2. 使用上面编译的二进制，设置 `BIFROST_MAILBOX_TEST_CLI` 后运行 `mailbox_policy_real_cli_credential_lifecycle` 的 ignored 测试。检查报告、列表、阅读与确认，再重新启动授权代次验证旧凭据失效。
3. 复核 `mailbox_policy_migrate_243_crash_and_two_restarts`，检查回滚未完成事务后两次重启，旧已处理状态不变，来源不明的旧信不可见，新的告警只领取一次。核验离线快照完整性。不得使用线上数据。
4. 分别在发送前和发送中断开进程，检查旧领取凭据无法补写，未到发送边界的任务可重试，结果未知的任务不再自动发出。原账号撤销后，旧唤醒不能向新账号发送。
5. 在独占的临时环境执行 ignored 测试 `mailbox_policy_synthetic_load` 与 `mailbox_policy_foreground_benchmark`。记录对照版本、样本量、分位数、最老可见未读、文件增长和进程峰值。观察普通用户回合是否能及时收到模拟飞书回复。两组使用相同编译参数和完全隔离的数据库。

### 告警重放与前台输入回归

在上述隔离环境中运行 `cargo test --locked -p bifrost-admin --lib mailbox_replay_fix -- --test-threads=1`。使用临时数据库、模拟 CLI 和回环飞书服务，观察以下结果。

1. 卡住一次告警回调，排入一条用户消息，再确认告警。等过一次续租周期后，用户输入只执行一次，回环接口只收到一次回复。设置 `BIFROST_MAILBOX_TEST_CLI` 后单独运行 ignored 用例 `mailbox_replay_fix_cli_ack_during_callback`，从实际 CLI 以 Owner 权限再次验证同样的确认路径。另在模型调用中取消整个回调任务，检查原会话能再次取出。
2. 在用户输入开始执行后确认告警，保持用户轮次跨过续租点。此时同会话下一封仍排队。释放用户轮次后，检查下一封完成、前台仅回复一次。
3. 在慢会话后追加同会话告警及另一个会话的告警。检查后者可先完成。五个会话同时排队时仅四个持有租约，释放一个槽位后继续处理。第二个 SQLite 连接不得领取已有有效租约的会话。过期后新租约可接管，旧凭据无法续租、发送或提交回执。
4. 让自动回执与人工确认交换先后顺序并并发提交。检查先提交的结果保留，三种自动回执可区分。对同批第二条已读写入注入失败，检查两条回执均回滚。
