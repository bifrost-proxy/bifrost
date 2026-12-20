# 代理账号最近连接时间

使用独立临时数据目录、回环端口和本地 HTTP 测试站。用本次构建启动 Bifrost，禁用系统代理修改与 TLS 拦截。通过 `account add tester --password-stdin` 添加临时账号，启用 `account set-loopback-auth true`。下列步骤只对新建的测试实例操作。

## 1. 认证开关与时间可见性

1. 执行 `account disable`，用 HTTP 和 SOCKS5 各访问一次本地站点。两次请求都应成功，`account list --json` 与 `state.json` 均不应出现该账号的连接时间。
2. 执行 `account enable`，使用有效凭据先通过 HTTP、再通过 SOCKS5 各发 100 个请求，批次之间跨越一秒。核对响应正文，检查账号列表的时间逐次前进且不回显密码。
3. 每批后等待至多 5 秒，确认 `state.json` 的 `userpass_last_connected_at.tester` 与列表显示时间换算到同一秒。

## 2. 同秒合并

在新的一秒刚开始时发一次已认证请求，等待时间落盘并记录文件修改时间。随即用同一账号经 HTTP 和 SOCKS5 各发 100 个请求。确认请求成功，账号列表时间和文件修改时间均保持不变。若流量跨秒则重新选取完整的一秒。

## 3. 重启和清理

1. 使用同一数据目录重启，检查账号列表保留已保存的时间。
2. 执行 `account set-loopback-auth false`，跨秒后通过 HTTP 和 SOCKS5 免密访问回环站点，确认成功且账号时间不变。
3. 用 `account remove tester` 删除测试账号，再次重启。账号列表和状态文件都不应恢复该记录。关闭实例并清理临时目录。
