# 多节点和规则热更新

使用本地构建的 Bifrost、独立临时数据目录和回环网关。不要在宿主机安装路由或导入生产身份。测试程序使用真实加密监听器、管理接口和 CLI。会话测试仅替换虚拟网卡的包输入输出。

1. **入口后分发**。运行 `test_vpn_chains.py`。用入口的真实策略发布命令绑定 3 比 2 的出口池。核对两台下游的流量记录，5 条 TCP、5 个 UDP 会话各分为 3 和 2，双向字节数相符。
2. **双跳**。继续检查同一次运行的 16 种协议组合。每种在两个独立网关注册临时身份，导入包含 `detour` 的配置，检查 `preview` 得到 15 个规则集且 `probe` 私网 DNS 成功。
3. **刷新**。同一次运行在前台会话使用 CLI 读取状态。首次连接一次加载，手动刷新、关闭和开启规则各推进一个版本。停用必经节点后保留旧版，重新启用后恢复下载。退出后临时目录被清理。
4. **工具箱与 CLI**。运行 `node e2e-tests/tests/test_toolbox_vpn_client.cjs`，在真实浏览器检查独立入口、导入与 CLI 列表一致，连接失败时不更改宿主机网络。

运行前三项前设置 `BIFROST_BIN` 为 CLI 路径，`BIFROST_VPN_TEST_BIN` 为 `cargo test -p bifrost-vpn --lib --no-run` 生成的测试程序路径。运行 `python3 e2e-tests/tests/test_vpn_chains.py`。测试需要本机回环监听权限。

5. **地址改写和三跳回滚**。运行 `python3 e2e-tests/tests/test_vpn_routing_acceptance.py`。Trojan 与 Shadowsocks 各做 40 次 TCP 和 40 次 UDP，核对原目标地址、端口及完整载荷。验证三跳身份和收发计数，拒绝中间跳后目标不能收到数据，回滚后恢复。
6. **分发与撤权**。同一次运行分别建立 100 条 TCP 和 100 条 UDP，3 比 2 的池各分到 60 和 40。最少连接模式下保留长连接并检查短连接流向。排空原节点后旧 TCP 仍可发送，发布账户拒绝后对端收到关闭，所有节点排空时禁止绕行。

7. **HY2 会话回收**。设置 `SING_BOX_BIN` 指向 sing-box 1.14.11。运行 `python3 e2e-tests/tests/test_hy2_udp_capacity.py`。两轮分别新建 1200 和 10000 个 UDP 会话，核对每个回包和常驻会话的上游端口。检查回收计数增加、容量丢弃和队列溢出均为零。在设置的 QUIC 连接详情中核对这三个计数，检查亮暗主题。
8. **多网卡与回滚**。在有 iproute2、unshare、nsenter 的 Linux 测试虚拟机中，使用管理员权限设置 `BIFROST_BIN` 并运行 `python3 e2e-tests/tests/test_vpn_tun_routes.py`。用两个独立网络命名空间核对 1380 和 1400 的实际 MTU、地址、IPv4 和 IPv6 包含及排除路由、两条路径的 TCP 和 UDP 回显。关闭自动路由后验证手动添加路由。第二张网卡名称冲突时，第一张网卡及新增路由均应撤销。

9. **出站与匹配**。在独立 Ubuntu 来宾中设置 BIFROST_BIN，管理员执行 `python3 e2e-tests/tests/test_vpn_tun_routes.py`。需要 iproute2、unshare、nsenter 和 OpenSSL。分别检查空出站与显式直连、源地址、IP 版本、端口范围端点、改写后的 8080 和返回元组。域名和正则各有命中和未命中。比较分段 HTTP、TLS 与超时首包的完整字节。
10. **DNS 实际传输**。同一脚本在隔离挂载空间内设置解析器主机名，核对 UDP、TCP、DoT 与 DoH 的问题、应答、SNI 以及自定义路径。错误证书必须失败。hosts 静态命中和拒绝规则不访问上游，未命中继续解析。检查 198.19.0.0/16 分配结果和退出后的路由。
11. **DoQ 和 HTTP/3 出口**。在隔离的 Linux 来宾中，设置 `BIFROST_VPN_TEST_BIN` 为同一版本的 VPN 单元测试可执行文件，在已确认的隔离来宾中设置 `BIFROST_ISOLATED_GUEST=1`，运行 `test_vpn_tun_routes.py`。必须看到 quic、h3 各两条 PASS。解析器核对直连源 192.0.2.2 与代理源 192.0.2.1，校验 DoQ 的零编号和返回原编号、HTTP/3 的请求路径、域名、端口及分块响应。任何 SKIP 均不算通过。
12. **TUIC 拥塞控制**。以本次构建的 CLI 和 VPN 测试程序运行 `test_vpn_chains.py`，入口 TUIC 配置 cubic，出口 TUIC 配置 bbr。检查 16 种组合各自的 preview 和 probe，确认规则集数为 15 且私网 DNS 成功。用不带该选项的原始导出配置复测。
13. **WireGuard 握手与 MTU**。在独立 Linux 网络命名空间启用 lo，运行 VPN 测试二进制的 `--ignored --exact tests::platform_adapter_round_trip --nocapture`。对比默认 1280 无预共享密钥和 1400 有预共享密钥时的系统 MTU、满长度 UDP 回显和 Ping。退出后路由应恢复。另运行 `preshared_key_controls_authenticated_dns`，确认错误密钥无法建立已认证会话。
14. **解析后分流**。在隔离 Linux 虚拟机运行 `test_vpn_tun_routes.py`。为 hit.test 和 miss.test 配置返回相反结果的两个 hosts 解析器，路由指定其中一个。检查后续 CIDR 选中不同出口，服务端始终为原来的 203.0.113.40，核对 HTTP 数据逐字节返回。
15. **前台 CLI 与工具箱共用会话**。用本次构建的嵌入式 WebUI、CLI 和 VPN 测试程序，按前三项设置两个路径，再执行 `BIFROST_VPN_WEB_TEST=1 python3 e2e-tests/tests/test_vpn_chains.py`。使用两个真实本地网关及内存网卡。启动前台会话后，工具箱必须显示命令行来源和 v5，不能出现无关配置选择器或配置读取失败。浏览器立即刷新到 v6，关闭再启用同一条规则后到 v8，CLI 确认 v8 且规则已启用。过程中不启动额外管理器。随后运行 `node e2e-tests/tests/test_toolbox_vpn_client.cjs` 回归导入与系统服务界面。
16. **本机代理入站**。设置本次构建的 BIFROST_BIN，运行 `python3 e2e-tests/tests/test_vpn_local_inbounds.py`。核对独立 HTTP、SOCKS5 和 mixed 端口上的 70 KB 请求体、CONNECT 首包、每路 20 次 UDP 回显、错误凭据、入站标签拒绝、断开释放端口。确认状态为 loopback，保留正在运行的 VPN。
17. **第三方二进制规则集**。在临时数据目录启动回环 Trojan 测试网关，使用导出的 gateway 出站，最终走 gateway。添加一个 binary 远端规则集，地址为 `https://raw.githubusercontent.com/SagerNet/sing-geoip/rule-set/geoip-us.srs`，唯一规则是命中该集合即拒绝。导入后用 `vpn preview` 分别查询 8.8.8.8:443 和 223.5.5.5:443。核对一个集合已加载，前者 Reject、后者 Gateway。若上游数据变化，先用同一文件核实样本的归属。
18. **原生客户端与独立 TLS 服务端互通**。设置 BIFROST_BIN 和 SING_BOX_BIN（1.14.11），运行 `python3 e2e-tests/tests/test_vpn_tls_transport.py`。用临时证书启动四个独立入口。Trojan、Trojan WebSocket、HY2 和 TUIC 均须完整返回 70 KB TCP 数据及 5 个 UDP 包，TLS 轮换列表中包含正确公钥时允许连接，只配置错误公钥时预检失败。WebSocket 路径错误必须失败。重复验证 HY2，确认响应头的变长消息和填充不会混入 TCP 正文。
19. **同一目标按进程分流**。设置 BIFROST_BIN 并运行 `python3 e2e-tests/tests/test_vpn_process_rules.py`。让 Python 和 curl 通过同一个 HTTP 入站发往同一目标。进程名规则命中 curl 时仅 Python 收到 200 和原始正文，curl 收到 502。反转进程条件后，结果必须互换。另用 `process_name_matches_live_tcp_and_udp_and_rejects_missing_owners` 对照 TCP、UDP 套接字及缺失来源，检查拒绝无归属连接。 在第 11 项的隔离 Ubuntu 环境运行同一 TUN 脚本，按 TCP 和 UDP 回显端的真实源地址核实进程名命中走网关、未命中走直连。
20. **Clash HTTP 控制与 CLI 联动**。设置 BIFROST_BIN 后运行 `python3 e2e-tests/tests/test_vpn_clash.py`。错误令牌返回 401，错误 Host 和跨站请求返回 403。检查 API 和 CLI 双向切换同一选择器。通过 Trojan 传输真实数据并核对活动连接、累计字节和实时下行计数，验证网关测速命中测试目标。断开后控制端口应释放。
21. **QUIC 出站**。设置本次 BIFROST_BIN 和独立 SING_BOX_BIN（1.14.11），运行 `python3 e2e-tests/tests/test_vpn_datagram_options.py`。核对 HY2 Salamander、跳端口、两者组合和 TUIC 早期握手选项的 TCP/UDP 回显。混淆口令不符时预检必须失败。两项跳端口用例各在同一 TCP 流观察到两个切换周期，断开后再连并回显。另运行 `cargo test -p bifrost-proxy --lib tuic_ticket`，确认首连没有早期数据、第二次连接收到早期心跳，第三次拒绝早期数据后仍只收到一次业务请求。
22. **流式传输选项**。设置相同的环境变量，运行 `python3 e2e-tests/tests/test_vpn_stream_options.py`。四路并发 TCP 和 UDP 经 sing-box 回显，Trojan 只建立一次 TLS 探测与一个 H2Mux 载体。Shadowsocks 用本地 HTTP 封装测试端对接 sing-box，校验 4 次首包头，UDP 直接走 SS。两项测试都不改变系统路由。
23. **WireGuard 跨网段回程**。在支持内核 WireGuard 的 Ubuntu 虚拟机内运行 `sudo env BIFROST_BIN=/path/to/bifrost WG_BIN=/path/to/wg timeout 60 unshare --net python3 e2e-tests/tests/vpn_wireguard_address.py`。测试在隔离的网络命名空间中运行原生客户端与两个独立内核对端。多 Peer 和全局模式的额外断言见 [原生 VPN 路由与 ECH](./vpn-system-ech.md)。确认两次从 `10.88.0.3/32` 接入 `10.77.0.0/24` 均收到私网 DNS 回复，通过 Ping、双向 TCP 和 UDP 回显。每次断开后检查路由恢复，原命名空间的接口和路由应保持不变。
