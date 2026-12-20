# 未解密 VPN 的 Network 列表

在 Mac 编译当前分支的 `bifrost`，安装 WebUI 依赖和 Microsoft Edge。设置 `BIFROST_BIN` 为构建结果的绝对路径，`SING_BOX_BIN` 为本地 sing-box 可执行文件路径。使用支持 TLS 1.3 的 Python 3。所有服务均为临时回环实例，管理端口自动分配。测试结束检查临时目录和进程已清理。

## VPN-NET-01 真实两跳与 Edge 列表

运行 `BIFROST_VPN_EDGE=1 python3 -B e2e-tests/tests/test_vpn_network_flows.py`。可用 `BIFROST_VPN_SCREENSHOTS` 保存页面截图。检查三个节点来自同一二进制。入口与出口各有一条发往 localhost 的 TCP 记录和一条发往 127.0.0.1 的 UDP 记录，账号与设备分跳归属。各行双向均为 40 B，本跳汇总各 80 B，数据库记录与详情均为空。Edge 中实时观察关闭和活动状态，亮暗主题均显示。检查 UDP 快捷筛选及 IP、账号、设备、主机、上行和下行字节六项条件的正反例。刷新保留筛选，点开剩余 TCP 行能看到连接摘要和已关闭状态。

## VPN-NET-02 同 IP、未绑定和清空

运行 `python3 -B e2e-tests/tests/test_super_performance_usage.py`。同 IP 两个 TCP 账号的设备和上下行独立，响应返回前已有上行量。未绑定 UDP 记录的设备为空，多包累加且不同目的端口分行。清空后旧流不会重建行，新增字节仍计入用量。检查闲置速率回零、设备撤销、SSE、WebSocket、失败请求和磁盘隔离。

## VPN-NET-03 五协议两种模式

分别设置 `BIFROST_TEST_SUPER_PERFORMANCE=1` 和 `BIFROST_TEST_SUPER_PERFORMANCE=0`，各运行一次 `python3 -B e2e-tests/tests/test_policy_devices.py`。sing-box 只作为终端客户端，逐项连接 Bifrost 的 TUIC、Hysteria 2、WireGuard、Trojan、Shadowsocks。核对 TCP 和 UDP 的转发、统计与撤销。仅性能模式新增未解密连接行。WireGuard 的入口 IP 应为回环地址，隧道内源地址应另存。

## VPN-NET-04 HTTP 回归

运行 `bash e2e-tests/tests/test_super_performance_mode.sh`，检查普通 HTTP 转发、规则、头部和增量推送、主机与 IP 统计、无正文缓存及 SQLite 中无本次记录。
