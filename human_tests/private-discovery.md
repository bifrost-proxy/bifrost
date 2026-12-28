# 私网服务发现

用回环监听的本地网关和独立数据目录，在 Mac 上准备好已构建的 WebUI、Bifrost 和 sing-box 1.14.11。全程保留系统 VPN 和现用配置。系统网卡模式只校验导出配置，实际运行客户端用 SOCKS 入口替换系统 TUN。

## PD-01 服务登记和权限

用 CLI 为 HY2 和 TUIC 两个设备配置私网。为第一个设备导出系统网卡配置，用 sing-box check 校验并切回用户态。第二个设备配置了回环端口时，切换系统网卡应失败。给第二个设备登记 http，端口不在接收列表中应被拒绝。离线时目录应为空。两台设备上线并授权后，核对服务地址、PTR 实例、SRV 端口和 TXT 响应。清空自动登记应停止发现且原端口仍可访问。重新登记后撤销 TCP，应查不到三种记录，TCP 访问失败，UDP 仍可用。重启测试网关后登记仍存在，设备未连接时不发布，删除设备后登记消失。

## PD-02 设备页面

在浏览器中编辑带私网的 Studio desk，保留 TCP 443。在服务发现中确认离线，重复的 https 条目不可保存。保存单条 `https:tcp:443` 后确认未发布、未授权，再清空并确认条目消失。开启系统网卡时应显示主机防火墙提示，保留 443 不可保存，清空后可保存且列表展示系统网卡标识。

## PD-03 macOS 本机 Bonjour

用 Bifrost 的注册逻辑在 LocalOnly 接口发布测试类型 `_bfqa._tcp`，执行 `dns-sd -lo -t 2 -B _bfqa._tcp local.`。应在接口 -1 看到测试实例。撤下登记进程后再浏览一次，实例应消失。本用例只检查 Mac 发布与撤下，不连接该实例或修改系统路由。

## 复现

```sh
export BIFROST_BIN="$PWD/target/debug/bifrost"
export SING_BOX_BIN="$(command -v sing-box)"
python3 e2e-tests/tests/test_managed_devices.py
(cd web && BIFROST_UI_TEST_SERVE_BUILT_FRONTEND=1 BIFROST_UI_TEST_PREBUILT_BINARY="$BIFROST_BIN" pnpm exec playwright test tests/ui/managed-devices.spec.ts)
cargo test -p bifrost-cli --lib --all-features local_only_bonjour_lifecycle -- --ignored --nocapture
```
