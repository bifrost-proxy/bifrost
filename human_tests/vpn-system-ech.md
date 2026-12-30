# 原生 VPN 路由与 ECH

使用隔离虚拟机、临时密钥及空数据目录。将 `BIFROST_BIN` 和 `SING_BOX_BIN` 设为客户端和 sing-box 1.14.11 的绝对路径。下列脚本在 `e2e-tests/tests` 内。Windows 需要 Wintun 和管理员会话。执行前后核对接口、路由及既有 VPN。禁止直接在工作用的宿主机上跑全局路由测试。

1. **系统栈** 在 macOS、Ubuntu、Windows 上以管理员权限运行 `python3 vpn_system_stack.py`。用独立 sing-box 端将测试地址 `198.18.235.19` 转至回环回显服务。四路并发共完成 12 次 TCP 和 10 次 UDP，逐字节验证。断开后临时路由消失，Windows ActiveStore 不残留 `Bifrost-TUN-*` 规则。
2. **严格路由** 在 Ubuntu 使用全新网络命名空间并启动 lo，执行 `python3 vpn_system_stack.py --strict`。检查 IPv6 测试目的地进入 TUN、IPv4 回显正常，退出后两族路由恢复。Windows 在有独立 TUN 的测试机将 `BIFROST_TEST_TUN` 设为网卡别名，运行 VPN 测试二进制的 `--ignored filter_expires_with_dynamic_session`，用随机空闲端口验证动态 WFP 规则生效前可连、存续时拒绝其他接口、释放后恢复。
3. **WireGuard 分流** 在支持内核 WireGuard 的 Ubuntu 虚拟机设置 `WG_BIN`，执行 `sudo -E unshare --net python3 vpn_wireguard_address.py`。先验证两次原始私网连接，随后检查两把独立对端密钥分别接收两个子网的流量。第二个对端退出后，主对端仍能 Ping、双向 TCP 和 UDP 通信。
4. **WireGuard 全局模式** 同一脚本的 wide 场景先以 private 模式连接，预期拒绝并保持路由不变。改为 global 后确认两个 /1 和远端测试地址 `192.0.2.212` 的回包，断开后核对完整路由表。
5. **ECH 与错误边界** 三平台执行 `python3 test_vpn_ech.py`，检查 Trojan、HY2、TUIC 的正向 TCP 和 UDP 回显以及错误 ECH 密钥的拒绝结果。Ubuntu 另在全新网络和私有挂载命名空间中启动 lo，仅在此命名空间把指向 `127.0.0.1` 的 resolv.conf 文件绑定挂载至 `/etc/resolv.conf`，设置 `BIFROST_TEST_ECH_DNS=1` 重跑，验证 HTTPS 记录查询和连接。另用 CLI 分别导入含 `tls.insecure=true` 和 `tls.utls.enabled=true` 的 HY2 样本，错误需指出对应字段。
