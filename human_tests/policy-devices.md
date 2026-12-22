# 策略中心设备账号

准备独立数据目录和随机回环端口。关闭系统代理接管，仅使用临时测试账号。在 Mac 的 Edge 和 sing-box 1.14 上执行，不向外发送二维码或文件。

1. 在浅色模式打开策略中心，核对五个已有启动账号只读。创建名为 Guest tablet 的 TUIC 账号，选择按策略分流。刷新页面，再打开扫码与下载，生成配置，确认二维码自动换帧，暂停后可单步。分别下载 BPF 与 JSON，解码内容应一致，JSON 应通过 sing-box check。关闭弹窗，编辑账号名并停用，确认不能导出。启用、重置，切换深色模式后重新加载，确认改名保留。删除该账号，其他账号应仍在。
2. 启用五种临时监听，逐一新建账号，用本机客户端读取配置。验证默认直连和五份共享规则及十份账号规则，替换测试入站为回环 SOCKS。核对 TCP 与 UDP 回显、最近 IP 和双向计数。验证 WireGuard 的 TUIC 规则账号无法转发业务流量。重置后旧配置应无法访问回显服务。可用 `e2e-tests/tests/test_policy_devices.py` 协助验证。
3. 在隔离目录启动默认 VPN 模式，确认生成的 Shadowsocks 2022 启动账号可传输数据，检查端口热切换和重启后凭据稳定。使用 `e2e-tests/tests/test_vpn_inspection.py` 执行该链路。
4. 在隔离实例中给现有 TUIC 启动账号发布同协议同 ID 的 auto 绑定。刷新设备列表，在只读行点击「扫码 / 下载」，生成配置并确认动态二维码、BPF 和 JSON。撤销绑定后确认按钮禁用。使用 test_policy_devices.py 验证具备凭据的四种启动账号导出后可加载规则并转发，且账号版本不变。
5. 在浅色和深色「设置 → 代理」查看六个协议的传输、监听地址与端口。对照独立测试实例的实际端口，验证端口冲突时保留原监听，成功切换和重启后只显示新端口。模拟状态接口失败应显示未知，恢复并刷新后只显示实际监听端口。使用 policy-center.spec.ts 和 test_vpn_inspection.py 复核。
6. `TC-PD-回归-01`（默认连接地址与点开即扫回归）：在临时数据目录以默认 `server_name = "bifrost.local"` 启动隔离实例并开启 TUIC 监听（携带 `--no-system-proxy`、`BIFROST_DISABLE_TRAY=1`、`BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT=1`），调用 `GET /_bifrost/api/policy/devices` 确认返回非空 `local_ips` 且 `listeners[tuic].host` 为首选局域网 IP（绝不为 `bifrost.local`）；新建 TUIC 设备账号后，验证 `POST /_bifrost/api/policy/devices`（`action: "export"`）对 `bifrost.local` / `mac.local` / `rules.bifrost.invalid` / `localhost` 返回 400 及明确提示，对本机局域网 IP 返回 200 且 `outbounds[1].server` 为该 IP、`outbounds[1].tls.server_name` 仍保留 `bifrost.local`；在浅色与深色模式下打开「策略中心 → 设备账号 → 扫码 / 下载」，确认输入框默认填入首选局域网 IP、无需点击按钮即自动生成动态二维码与 `.bpf`/`.json` 下载项、可一键切换其他检测到的 `local_ips` 并重生成二维码。
