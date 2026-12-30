# macOS 单栈 TUN 严格路由回归

只在隔离的 macOS 来宾中操作。记录已有 VPN 的启动参数、配置校验值和路由。取得切换许可后断开原会话。准备独立数据目录、本次构建的 Bifrost、sing-box 1.14.11 和回环测试网关。无论测试结果如何都要恢复原会话。

## TC-MAC-STRICT-01 两段 IPv6 路由与清理

1. 以管理员权限设置 `BIFROST_BIN`、`SING_BOX_BIN`，运行 `python3 e2e-tests/tests/vpn_system_stack.py --strict`。配置仅有 IPv4 地址，使用系统栈和自动路由。
2. 分别检查 `2001:db8::1`、`9000::1` 的路由。两次查询都应指向当前会话报告的同一个 utun。回环网关应完成 12 次 TCP 传输与 10 次 UDP 往返。
3. 在隔离来宾把测试配置的 `route_address` 换为 `["0.0.0.0/0"]` 后复测。确认两条 IPv4 半默认路由、两条 IPv6 半默认路由均生效，utun 带有临时 `fd77:bf::2/128`。本用例只查询 IPv6 路由，业务回环使用 IPv4。
4. 断开后用 `netstat -rn` 和 `ifconfig` 确认测试路由和临时地址已释放。按原启动方式恢复已有 VPN，核对连接状态、私网地址和配置校验值。
