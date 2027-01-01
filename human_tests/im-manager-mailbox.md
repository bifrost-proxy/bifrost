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
| MB-08 | 禁用 Runner，向回环微信上报进度，再引用回执并切换用户、账号 | 只发一条，以图表导出和进展开头，引用仅在原绑定可找回任务 |
| MB-09 | 回环飞书模拟慢 Runner 启动后真实 GET 阅读，等待 5 秒测试超时，再尝试重派。另测已读告警重启与 ACK | 只投递一次，记录 delivered。已读可继续，确认或已有回执时不再发送 |
| MB-10 | 占用 Manager 会话，合批两个任务，提供伪造标签和私有字段，再确认一封并重试 | 单条消息含两项任务进展，无内部前缀和私有字段，不错误关联单一任务，确认后不重发 |

MB-08 至 MB-10 可独立使用临时 HOME 和数据目录执行，运行 `cargo test --locked -p bifrost-admin --lib mailbox_notice_ -- --test-threads=1`。仅使用自带的回环 HTTP 服务和合成身份。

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
