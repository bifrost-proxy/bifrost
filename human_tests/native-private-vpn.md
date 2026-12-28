# 原生私网客户端

独立身份和临时目录只供本次测试使用。不要导入在用配置或修改生产路由。先构建 Bifrost 和安装 Web 端 Playwright 依赖。

## NPV-01 网关签发和授权

在回环地址启动独立 Bifrost 网关，分别签发代理转发和直连配置。新客户端必须拒绝代理转发、接受直连并拒绝覆盖。用空闲身份执行 probe，应完成 WireGuard 握手并收到私网 DNS 回答。未授权时结果为空，授权后能解析 studio 的私网地址，离线服务仍不可发现。撤权后名称查询不再返回地址。测试不启动 sing-box。

```sh
BIFROST_BIN="$PWD/target/debug/bifrost" python3 e2e-tests/tests/test_native_vpn.py
```

## NPV-02 桌面管理

用真实浏览器访问本机控制面板。测试使用回环 WireGuard 对端和内存网卡替身。匿名查询和跨来源断开请求必须被拒绝。核对英文亮色和中文暗色下的私网地址、Sill 服务及连接状态，确认窄屏无横向滚动。点击重连后重连计数递增，点击断开并确认后会话文件消失。

```sh
node e2e-tests/tests/test_native_vpn_ui.mjs
```

## NPV-03 系统网卡

仅在一次性 macOS、Windows 和 Linux 测试机运行 Native VPN adapter 工作流。Windows 使用校验过摘要的 Wintun。检查三个平台的 `platform_adapter_round_trip` 都实际执行一次。应创建独立网卡，核对私网路由，拒绝重复配置，系统 UDP 应用通过网卡和加密隧道收到原样回包，并通过系统 ping 工具收到回包。释放后地址应消失。查看各平台的测试输出和网卡名，不能用仅编译通过代替此步骤。

## NPV-04 双客户端在线切换

在仓库根目录构建 CLI，按以下方式指定测试二进制。测试在本机回环网关运行两个真实 WireGuard 会话，以内存接口代替系统网卡。两台设备不指定任何接收端口。先验证默认拒绝，再反向授予完全互通并撤销。重新在线授权后，两端应看到对方，授权的 Sill 服务记录应出现。检查任意端口的 TCP SYN、UDP 和 ICMP Echo 请求及应答。撤权后同一 UDP 流立即被拒绝，互通列表和服务记录在刷新后消失。

```sh
cargo test -p bifrost-vpn --lib --locked --no-run --message-format=json | python3 -c 'import json,sys; [exe] = [x["executable"] for x in map(json.loads, sys.stdin) if x.get("executable") and x["target"]["name"] == "bifrost_vpn"]; print(exe)' > target/native-vpn-test-path
BIFROST_BIN="$PWD/target/debug/bifrost" BIFROST_VPN_TEST_BIN="$(cat target/native-vpn-test-path)" python3 e2e-tests/tests/test_native_vpn.py
```

## NPV-05 管理端授权

在临时网关创建两个带私网身份的设备，单向放行 TCP 7455。在亮色和暗色下分别打开管理端「私有网络」，切换到「完全互通」，检查双向箭头和风险提示。应用并刷新，确认授权仍为双向，端口列表为空。改回「指定端口」填入 7455，确认后台只保存原方向的 TCP 端口。新建可信组，选中两个成员并开启组内双向互访，选择完全互通，应用并刷新。关闭组内互访再应用，确认组的完全互通标记也被清除。
