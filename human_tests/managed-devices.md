# 设备管理与私网配置导出

使用独立临时数据目录、回环监听的 Bifrost 和两个 sing-box 1.14 客户端。构建 web/dist 和本地 bifrost 后执行。测试不使用现有设备和系统 VPN。

## MD-01 管理页面签发

在启用私网的策略中心新建 Studio desk，勾选私网身份，指定空闲 IP 和 TCP 7455、8080，经代理连接网关。保存后应直接进入下载窗口，下载文件具有 BPF 文件头。列表只显示一行，暗色模式下编辑时 IP 锁定，拒绝端口 0，保存 443 后后台仅记录 443。另建独立 TUIC 账号，检查扫码、下载、停用和删除。

## MD-02 CLI 创建与导出

使用 CLI 新建经代理连接的 phone 和直连的 studio，测试自动分配和手工指定私网地址。重复地址不创建账号，同名文件不被覆盖。用 sing-box check 检查两份 BPF 中的原始配置。

## MD-03 私网端口与热撤销

保留两份配置的网关、私网和路由规则，用本地 SOCKS 入口代替系统 TUN。授权 phone 到 studio 的测试 TCP 和 UDP 端口，应收到原样回包。网关允许但本机未勾选的另一端口不能接收数据。撤销 TCP 后该协议不能到达，UDP 仍能到达。撤销其余授权后单向规则为空。

## MD-04 凭据与持久化

停用 studio 后导出失败，启用并轮换后导出的私网密钥变化。重新授权后重启临时网关，设备 UUID 和授权仍存在。删除 studio 后相应授权消失，phone 保留。

## 复现

MD-01 使用真实浏览器，MD-02 至 MD-04 使用真实命令行和回环网络。

```sh
export BIFROST_BIN="$PWD/target/debug/bifrost"
export SING_BOX_BIN="$(command -v sing-box)"
python3 e2e-tests/tests/test_managed_devices.py
cd web
BIFROST_UI_TEST_SERVE_BUILT_FRONTEND=1 BIFROST_UI_TEST_PREBUILT_BINARY=target/debug/bifrost pnpm exec playwright test managed-devices.spec.ts policy-center.spec.ts -g 'create one paired|issue, download'
```
