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
