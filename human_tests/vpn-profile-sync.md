# 原生 VPN 全量配置同步

使用包含本次 WebUI 的真实 Bifrost CLI。宿主机只进行回环浏览器验证。Linux 客机需要 Python 3、iproute2、unshare 和 TUN 权限，使用独立测试目录和新签发的临时身份。每个协议只在自己的网络命名空间内安装路由。禁止在宿主机执行客机命令。

## TC-01 策略中心发布

在仓库根目录运行 `BIFROST_BIN="$PWD/target/debug/bifrost" node e2e-tests/tests/test_toolbox_vpn_client.cjs`。从工具箱打开策略中心，在设备与账号的拉取证据页选全量配置并设置 120 秒。在 1400 像素亮色和 390 像素暗色下确认控件无溢出，发布后回读策略，应返回 full 和 120。

## TC-02 五协议全量同步与恢复

在客机同一目录准备 Linux 版 bifrost 和 e2e-tests/tests。执行以下命令。

```sh
sudo env BIFROST_BIN="$PWD/bifrost" BIFROST_ISOLATED_GUEST=1 BIFROST_LIVE_UPDATE=1 python3 e2e-tests/tests/test_vpn_profile_sync.py
```

检查 TUIC、Hysteria 2、Shadowsocks、Trojan 和私网 WireGuard 分别签发、导入、创建 TUN 和回报新版本。代理配置两次遇到无效 DNS 引用都应保留旧版。全部协议切到关闭的端口都应自动回退。关闭和仅规则模式应保留确认版本，代理规则更新后再关闭应保留规则缓存。发布修复版后保持同一客户端进程在线，等待下个周期自动切换。四种代理的实际 DNS 响应应从空应答变为合成地址，WireGuard 应有私网 DNS 响应并保存新保活值。重连版本不变，原件字节不变，删除配置后同步文件消失。

## TC-03 组合连接

```sh
sudo env BIFROST_BIN="$PWD/bifrost" BIFROST_ISOLATED_GUEST=1 BIFROST_PAIRED=1 python3 e2e-tests/tests/test_vpn_profile_sync.py
```

分别在四种代理上搭配 WireGuard。先修改代理端口，再单独修改私网端口使其失效。两次都应收到回滚回执，确认版本不变，原代理 DNS 和私网目录恢复。最后发布有效配置，版本应前进。

## TC-04 原有规则与私网联通

```sh
sudo env BIFROST_BIN="$PWD/bifrost" unshare -n sh -c 'ip link set lo up && python3 e2e-tests/tests/test_native_vpn.py'
```

验证经四种代理的 WireGuard 握手、15 个规则源、私网查询、授权和撤销，确认旧导入和重复导入保护仍生效。
