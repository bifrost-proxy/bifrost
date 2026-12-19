# 动态分流与解析真实场景

在支持 IPv6 回环的 Mac 上准备 OpenSSL 和带 h2、aioquic 的 Python 环境。使用同一份 `cargo build --locked --release -p bifrost-cli` 构建结果。代理、数据、临时证书、订阅源、目标服务均隔离。不要修改日常代理或信任库。

在仓库根目录执行以下命令，并检查终端记录和每项预期。也可追加表中的 `--case` 参数逐项复跑。测试实际运行 CLI、访问管理接口并收发网络数据。

```bash
BIFROST_BIN="$PWD/target/release/bifrost" python3 -Bu e2e-tests/tests/test_network_policy.py
```

| 用例 | 操作 | 预期 |
| --- | --- | --- |
| NP-01 | `--case dns` 让 UDP、TCP、DoT、HTTP/2 DoH 分别解析保留域名，切换双栈目标及 TTL 到期后的响应 | 直出、Trojan、Shadowsocks 的 SOCKS、CONNECT、UDP 均有解析查询及完整回包。任一地址族单独可用时 TCP 仍能到达。缓存过期后重查，拒绝不可信证书 |
| NP-02 | `--case quic` 在回环启用 DoQ 与 HTTP/3 DNS | 两类解析器均有真实查询和目标回包，不信任临时证书时没有应用查询 |
| NP-03 | `--case routing` 替换订阅，插入非法操作行，停止再重启上游 | 冷启动禁用订阅不下载，域名与网段选择同一组，坏版本不发布，更新后移除旧条目。节点逐一离线后无直连，恢复后能选回。关闭自动选择固定第一项 |
| NP-04 | `--case reload` 通过编辑器校验、保存和删除接口更改声明并查询进程诊断 | 错误声明被拒绝，已有实例无需重启即可切换。纯显示查询从关闭到开启再关闭，应用 TLS 策略必要的查询仍执行 |
| NP-05 | `--case three` 让三个 Bifrost 实例分别只识别自己的回显域名 | 本地直出、第一跳出站、第二跳出站的 SOCKS、CONNECT、UDP 共九条路径均有原字节回包。三个实例使用相同二进制 |
| NP-06 | `--case forwarding` 让 HTTP 上游接收 TCP 正例并发送 UDP 负例，改写 IPv6 地址，在非常用端口切换首包识别 | UDP 不回落到直连，IPv6 改写双向可用。HTTP Host 与 TLS ClientHello 在开启和关闭时到达不同目标，字节一致 |
