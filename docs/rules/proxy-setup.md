> **中文** | [English](../../docs-en/rules/proxy-setup.md)

# 代理协议、账号与证书配置

先在服务端启用需要的监听端口，再给客户端配置对应的凭据和信任信息。以下示例使用 Bash 和回环地址，不接管系统代理，也无需安装系统证书。

| 连接方式 | 示例端口 | 客户端凭据 | 证书 |
| --- | --- | --- | --- |
| HTTP 代理或 HTTPS CONNECT | 9900 | 访问控制中的代理账号，按访问策略认证 | 透传 CONNECT 时由应用验证目标站点 |
| SOCKS5 TCP 或 UDP | 9900 | 与 HTTP 共用代理账号和访问策略 | 无 |
| HTTPS 代理 | 8443 | 必须使用已启用的代理账号 | HTTPS 监听端口的 CA |
| Shadowsocks TCP 或 UDP | 8388 | 加密方法与口令，或 2022 密钥 | 无 |
| Trojan TCP 或 UDP | 8444 | 单独的共享密码或用户密码 | Trojan 监听端口的 CA |
| Hysteria 2 | 8445/UDP | 共享密码或用户密码 | Hysteria 2 独立 CA |
| TUIC v5 | 8446/UDP | UUID 与密码 | TUIC 独立 CA |
| WireGuard | 51820/UDP | 客户端私钥与服务端公钥 | 无 |

## 一次启动和修改端口

下列命令任选一条。示例只监听本机。远程部署时将 `--vpn-bind` 改为服务器可用的接口地址，并用防火墙限制允许访问的来源。省略时首次默认绑定 `0.0.0.0`。主代理和管理端口在这两种模式下默认监听回环地址。

```bash
bifrost start --vpn --vpn-bind 127.0.0.1 --vpn-name localhost
bifrost start --vpn --vpn-bind 127.0.0.1 --https 9443 --ss-port 9388 --trojan-port 9444 --hysteria2-port 9445 --tuic-port 9446 --wireguard-port 51821
bifrost start --https --vpn-bind 127.0.0.1
bifrost start --https 9443 --vpn-bind 127.0.0.1
```

- `--vpn` 启动表中的六种额外入口。首次使用表中端口。`--https` 单独启动 HTTPS 代理，首次默认 8443。证书名称首次默认 `bifrost.local`，客户端填写相同的名称。
- 在 **设置 → 访问控制 → 代理监听端口** 修改并应用。端口保存在数据目录的 `config.toml` 的 `[vpn]` 表中。命令行指定值优先，省略端口会复用保存值。端口冲突时原监听和配置继续有效。成功后更新对应客户端，已连接的会话可能断开。
- 首次生成的 `vpn/credentials.json` 仅供服务器管理员读取。HTTPS 使用已有代理账号，未配置时使用 `vpn` 和 `https_password`。Shadowsocks 默认使用多用户 `2022-blake3-aes-256-gcm`。`ss_password` 是启动账号的组合密钥（服务器身份密钥和用户密钥用冒号连接）。旧的单口令不能直接用于此模式。升级前请先备份凭据，仅将 `ss_password` 换成两个独立的 32 字节随机密钥的标准 Base64 编码，用冒号连接，并更新 Shadowsocks 客户端。Trojan、Hysteria 2 与 TUIC 分别使用 `trojan_password`、`hysteria2_password` 与 `tuic_users`。WireGuard 单设备示例使用 `client_private_key` 和 `wireguard_public_key`，地址 `10.31.0.2/32`。为每台设备单独保管凭据，切勿传输整份文件或服务端私钥。显式设置的协议凭据优先。不要同时设置托管端口对应的 `BIFROST_*_LISTEN`。
- 不带上述启动参数时，仍按下面的环境变量模式工作。保存端口本身不会在普通启动时开放端口。

<a id="hy2-http3"></a>

### 可选的 Hysteria 2 静态页面

默认关闭。启用 Hysteria 2 后，可以在启动前设置一份公开的 UTF-8 HTML（非空，最多 64 KiB）。修改或取消该变量后重启服务。页面只适合公开文字和内联样式，请勿放入凭据。

```bash
export BIFROST_HYSTERIA2_WEB_HTML='<!doctype html><meta charset="utf-8"><title>Welcome</title><p>Welcome</p>'
```

服务端在现有 UDP 端口用 HTTP/3 响应 `GET` 和 `HEAD`。网址须使用监听器证书上的名称和实际端口，路径限 `/` 和 `/index.html`。查询参数、其他域名、Cookie、认证头和管理路径都得不到页面。服务不读取磁盘目录，也不向上游转发请求。浏览连接不能再转为隧道。代理仍需在新连接首个请求中完成原有认证。

客户端需要信任该监听器的 CA 并校验证书名称。普通浏览器通常需要 HTTPS DNS 记录或已有 HTTPS 服务发出的 `Alt-Svc` 来发现 h3。此选项只使用 UDP，不会增开 TCP 站点。若已配置本机示例（名称为 `127.0.0.1`，端口为 `8445`），可用支持 HTTP/3 的 curl 和核对过的公开 CA 验证。

```bash
curl --http3-only --cacert hysteria2/ca.crt https://127.0.0.1:8445/
```

### Hysteria 2 与 TUIC 传输参数

两个入口监听（`hysteria2`、`tuic`）以及对应的上游客户端（`upstream_hysteria2`、`upstream_tuic`）均保存在数据目录的 `config.toml` 中，与既有 `[vpn]` 端口和绑定设置同处一个配置文件。缺省字段采用默认值。直接编辑 `config.toml` 后，运行中的实例会按 2 秒节流自动热重载并校验合法字段（非法或越界编辑会被忽略并保留当前运行值），仅保存配置不会打开监听端口。

自动模式会向支持 ACK_FREQUENCY 的对端请求最多 5 ms 的确认延迟。对端不支持时沿用常规确认机制。已显式保存的窗口与丢包阈值保持原值。

```toml
[vpn.quic.hysteria2]
congestion_control = "auto"
auto_cubic_max_rtt_ms = 5
bbr_initial_window_bytes = 131072
send_window_bytes = 16777216
stream_receive_window_bytes = 4194304
receive_window_bytes = 16777216
initial_rtt_ms = 100
initial_mtu = 1350
mtu_upper_bound = 1380
max_udp_payload_size = 1380
udp_socket_buffer_bytes = 4194304
packet_threshold = 8
time_threshold_permille = 1250
persistent_congestion_threshold = 3
segmentation_offload = false
max_idle_timeout_secs = 90
keep_alive_interval_secs = 15
hysteria_cc_rx_bps = 0

[vpn.quic.tuic]
congestion_control = "auto"

[vpn.quic.upstream_hysteria2]
congestion_control = "auto"

[vpn.quic.upstream_tuic]
congestion_control = "auto"
```

| 字段 | 含义与有效范围 |
| --- | --- |
| `congestion_control` | 发送侧拥塞控制算法，可选 `auto`、`bbr`、`cubic`、`newreno` |
| `auto_cubic_max_rtt_ms` | 自动模式下首次确认的往返时延上限，1–5000 毫秒。未发生拥塞且时延不超过上限时选择 Cubic，其余情况保留 BBR。每条连接只选一次 |
| `bbr_initial_window_bytes` | BBR 的初始拥塞窗口，12000–1048576 字节（默认 131072，128 KiB） |
| `send_window_bytes` | 每条连接可缓存的未确认流数据上限，16384–67108864 字节（默认 16 MiB） |
| `stream_receive_window_bytes` | 单条 QUIC 流的接收流控窗口，65536–33554432 字节（默认 4 MiB） |
| `receive_window_bytes` | 连接级接收流控窗口，262144–134217728 字节且不小于 `stream_receive_window_bytes`（默认 16 MiB） |
| `initial_rtt_ms` | 实测往返时延前使用的初始估计，1–5000 毫秒（默认 100 ms） |
| `initial_mtu` | 初始 QUIC 路径 MTU，1200–1452 字节（默认 1350） |
| `mtu_upper_bound` | PLPMTUD 探测上限，1200–1452 字节且不小于 `initial_mtu`（默认 1380） |
| `max_udp_payload_size` | 向对端宣告的 QUIC `max_udp_payload_size` 上限，1200–1472 字节（默认 1380，避免对端探测过大 UDP 包在公网 NAT/GRO 路径触发校验和丢包，入站监听器需重启或重绑端口生效，上游客户端新建连接即生效） |
| `udp_socket_buffer_bytes` | UDP 套接字 `SO_RCVBUF` / `SO_SNDBUF` 申请大小，65536–67108864 字节（默认 4 MiB，受操作系统 sysctl 上限约束，入站监听器需重启或重绑端口生效，上游客户端新建连接即生效） |
| `packet_threshold` | 判定丢包的乱序包数阈值，3–64（默认 8） |
| `time_threshold_permille` | 判定丢包的时间阈值，1001–4000，单位为 RTT 的千分之一（默认 1250，即 1.25 倍 RTT） |
| `persistent_congestion_threshold` | 持续拥塞阈值，1–16 个探测超时周期 |
| `segmentation_offload` | 是否启用 UDP 分段卸载（GSO），可选 `true`、`false`。默认 `false` 以避免云主机 `virtio_net` 软件 GSO 突发丢包，物理机支持硬件 UDP GSO 时可手动开启 |
| `max_idle_timeout_secs` | QUIC 空闲超时秒数，10–600（默认 90） |
| `keep_alive_interval_secs` | QUIC 心跳保活间隔秒数，0 表示关闭，否则为 1–300 且小于 `max_idle_timeout_secs`（默认 15） |
| `hysteria_cc_rx_bps` | Hysteria 2 鉴权响应 `hysteria-cc-rx` 接收速率宣告（单位 B/s），0 表示 `auto`，非零范围为 125000–1250000000（默认 0） |

### 通用隧道与 UDP 中继调优参数

`[vpn.tunnel]` 同样保存在数据目录的 `config.toml` 中，用于动态调节 UDP 中继缓冲、流控队列、空闲超时、上行建连超时、WireGuard 监听缓冲与直连 IPv4 优先策略。

```toml
[vpn.tunnel]
udp_relay_socket_buffer_bytes = 2097152
udp_relay_idle_timeout_secs = 90
udp_relay_loopback_idle_timeout_secs = 300
udp_flow_channel_capacity = 256
udp_reply_queue_capacity = 1024
udp_max_flows = 256
upstream_connect_timeout_secs = 10
wireguard_socket_buffer_bytes = 4194304
prefer_ipv4_direct = true
```

| 字段 | 含义与有效范围 | 生效时机 |
| --- | --- | --- |
| `udp_relay_socket_buffer_bytes` | 出站直连 UDP 中继套接字 `SO_RCVBUF` / `SO_SNDBUF` 大小，65536–67108864 字节（默认 2 MiB，受宿主机 sysctl 上限约束） | 新建 UDP 流即时生效 |
| `udp_relay_idle_timeout_secs` | 普通直连 UDP 中继流空闲回收超时，15–3600 秒（默认 90） | 新建 UDP 流即时生效 |
| `udp_relay_loopback_idle_timeout_secs` | 指向 `127.0.0.1`/`::1` 的回环中继（如 `via_proxy` 嵌套 WireGuard）空闲超时，30–3600 秒且不小于 `udp_relay_idle_timeout_secs`（默认 300） | 新建 UDP 流即时生效 |
| `udp_flow_channel_capacity` | 单条 UDP 流出站缓冲通道容量，32–4096（默认 256） | 新建隧道会话即时生效 |
| `udp_reply_queue_capacity` | UDP 回包发送队列容量，64–16384（默认 1024） | 新建隧道会话即时生效 |
| `udp_max_flows` | 单会话并发 UDP 流上限，16–2048（默认 256） | 新建隧道会话即时生效 |
| `upstream_connect_timeout_secs` | 隧道上行 TCP/代理建连超时，2–120 秒（默认 10） | 下一次建连即时生效 |
| `wireguard_socket_buffer_bytes` | WireGuard 监听 UDP 套接字 `SO_RCVBUF` / `SO_SNDBUF` 大小，262144–67108864 字节（默认 4 MiB） | 重启或重绑 WireGuard 监听生效 |
| `prefer_ipv4_direct` | 双栈解析直连竞速时是否优先尝试 IPv4 并保留 IPv6 回退，`true` 或 `false`（默认 `true`） | 下一次直连拨号即时生效 |

#### 在线调整方式（API、CLI 与文件热重载）

可以通过三种方式动态调整 `[vpn.quic.*]` 与 `[vpn.tunnel]`，修改都会原子写回 `<data_dir>/config.toml` 并按上述边界生效。

1. **CLI 操作**（直接对接本机运行实例管理端口，自定义端口时在 `config` 前加 `--port <端口>`）
   ```bash
   bifrost config show --section vpn
   bifrost config get vpn.tunnel.udp-relay-socket-buffer-bytes
   bifrost config set vpn.tunnel.udp-relay-socket-buffer-bytes 4MB
   bifrost config set vpn.tunnel.prefer-ipv4-direct true
   bifrost config get vpn.quic.hysteria2.max-idle-timeout-secs
   bifrost config set vpn.quic.hysteria2.max-idle-timeout-secs 120
   bifrost config set vpn.quic.hysteria2.hysteria-cc-rx-bps 12500000
   bifrost config reset vpn.tunnel.udp-relay-socket-buffer-bytes -y
   bifrost config reset vpn.quic.hysteria2 -y
   ```
2. **Admin API 操作**
   - QUIC 参数通过 `GET /_bifrost/api/config/vpn/quic` 读取后发送 JSON `PUT`，请求体包含 `protocol`（`hysteria2`、`tuic`、`upstream_hysteria2` 或 `upstream_tuic`）、`expected`（刚读到的该协议完整配置）和 `changes`（只传要修改的字段）。
   - 通用隧道参数通过 `GET /_bifrost/api/config/vpn/tunnel` 读取后发送 JSON `PUT`，请求体包含 `expected`（刚读到的完整配置）和 `changes`（只传要修改的字段）。
   - 浏览器或远程管理会话需携带 `GET /_bifrost/api/security/csrf` 返回的 `csrf_token` 到 `X-Bifrost-CSRF` 请求头。无效参数返回 400，遇到 409 需重新读取最新配置。
3. **直接编辑 `config.toml` 热重载**
   - 修改并保存 `<data_dir>/config.toml` 中的 `[vpn.quic.*]` 或 `[vpn.tunnel]`，运行中的实例会在约 2 秒内自动校验并刷新内存配置。
   - 传输层与运行期参数对后续新连接、新 UDP 流与新拨号立即生效（上游 QUIC 连接池会按参数指纹自动隔离并建立新连接）。入站 QUIC 的 `max_udp_payload_size`、`udp_socket_buffer_bytes` 与 `wireguard_socket_buffer_bytes` 属于套接字绑定参数，会在下次重启或重绑对应端口时生效。已有隧道继续使用建连时协商的 QUIC 传输参数。QUIC 会恢复丢失的可靠流数据，普通 DATAGRAM 数据报不补发。

### 在手机上调试自己的应用

让客户端将待调试流量转发到五种隧道入口之一，在 Bifrost 的 TLS 设置打开解码，或只包含需要调试的域名。测试设备还需信任当前实例通过 `bifrost ca export` 导出的抓包 CA。入口证书只用于验证代理服务。结束后撤销测试设备对抓包 CA 的信任。

HTTP、HTTPS 和原生 HTTP/3 请求复用现有流量记录、拦截和请求／响应改写规则。HTTP/3 在代理入口直接处理 QUIC，出站协议由转发规则决定。规则示例见[路由规则](./routing.md)。普通 UDP、应用层加密的内容、无法识别的主机名以及显式直通流量保留原有转发行为。证书固定的 App 可能拒绝连接，请将相关域名加入直通列表。关闭解码或切换策略后，必要时重新建立连接。手机端直连的流量不会进入服务器。

## 1. 启动本机服务端

只使用 HTTP 和 SOCKS5 时运行最后一行即可。需要其他协议时，在启动前设置对应变量。单用户示例从终端读取两个不同的密码，输入时不会回显。请勿开启 shell 命令跟踪。需要多用户时，先按第 3 步替换单用户配置。不要把真实凭据写入规则、命令历史、日志或仓库。

```bash
export BIFROST_HTTPS_LISTEN=127.0.0.1:8443
export BIFROST_HTTPS_NAME=127.0.0.1
export BIFROST_TROJAN_LISTEN=127.0.0.1:8444
export BIFROST_TROJAN_NAME=127.0.0.1
export BIFROST_SS_LISTEN=127.0.0.1:8388
export BIFROST_SS_METHOD=aes-256-gcm
read -rs -p 'Shadowsocks: ' BIFROST_SS_PASSWORD && echo
read -rs -p 'Trojan: ' BIFROST_TROJAN_PASSWORD && echo
export BIFROST_SS_PASSWORD BIFROST_TROJAN_PASSWORD
bifrost start -H 127.0.0.1 -p 9900 --access-mode local_only --no-system-proxy --no-intercept --skip-cert-check
```

主端口默认同时接收 HTTP 和 SOCKS5。应用中选择 HTTP 代理或 SOCKS5，地址填 `127.0.0.1:9900`。SOCKS5 客户端要支持 `UDP ASSOCIATE` 才能发送数据报。普通 HTTP 和 SOCKS5 连接不提供代理链路加密，仅在可信网络使用。HTTPS 代理的 TLS 保护客户端与代理之间的连接，访问 HTTPS 站点时还会独立验证站点证书。

其他设备无法连接回环地址。需要跨设备连接时，保持管理端口在回环地址，将独立监听端口绑定到受控的服务端地址，并限制允许访问的来源。将 `BIFROST_HTTPS_NAME` 和 `BIFROST_TROJAN_NAME` 分别设为客户端实际连接的 DNS 名或 IP。不要将通配监听地址用作证书名称。

## 2. 管理 HTTP、SOCKS5 和 HTTPS 代理账号

在服务端打开 **设置 → 访问控制**，启用账号密码认证，添加每个用户并保存。也可以另开终端运行以下命令。HTTPS 代理端口始终要求账号认证。主端口是否要求认证取决于访问策略，若本机也需认证，可运行 `bifrost -p 9900 account set-loopback-auth true`。

```bash
read -rs -p 'Alice: ' alice_pw && echo
printf '%s' "$alice_pw" | bifrost -p 9900 account add alice --password-stdin --enable-auth
unset alice_pw
read -rs -p 'Bob: ' bob_pw && echo
printf '%s' "$bob_pw" | bifrost -p 9900 account add bob --password-stdin
unset bob_pw
bifrost -p 9900 account list --json
```

每个用户使用独立密码。列表仅显示密码是否已设置。以下命令依次演示修改密码、停用、恢复和删除账号，按需选择。若使用重复的 `--proxy-user USER:PASS` 启动参数，它会覆盖该次启动使用的已保存账号，且命令行可能暴露密码。优先使用标准输入或 Web UI。

```bash
read -rs -p 'Bob: ' new_pw && echo
printf '%s' "$new_pw" | bifrost -p 9900 account update bob --password-stdin
unset new_pw
bifrost -p 9900 account update bob --disable
bifrost -p 9900 account update bob --enable
bifrost -p 9900 account remove bob
```

## 3. 为 Shadowsocks 和 Trojan 配置多个用户

这两种协议各自管理凭据，不读取上面的账号列表。以下是配置模板，请通过受保护的启动环境注入真实值。先停止原实例，更新环境，再用第 1 步最后一行启动。删除对应用户或更换凭据后也要重启。

```bash
export BIFROST_SS_METHOD=2022-blake3-aes-128-gcm
export BIFROST_SS_PASSWORD='<server-key>'
export BIFROST_SS_USERS='{"alice":"<alice-key>","bob":"<bob-key>"}'
unset BIFROST_TROJAN_PASSWORD
export BIFROST_TROJAN_USERS='{"alice":"<alice-password>","bob":"<bob-password>"}'
```

- **Shadowsocks** 使用 2022 系列的 AES-128 或 AES-256。AES-128 的服务端密钥与每个用户的密钥均由 16 个随机字节经 Base64 编码得到，AES-256 使用 32 个字节。为每项单独运行 `openssl rand -base64 16` 或 `openssl rand -base64 32`，将输出直接交给受保护的密钥存储。客户端按 `服务端密钥:用户密钥` 填写密码。传统 AEAD 和 2022 ChaCha20 只支持单用户。
- **Trojan** 多用户模式必须取消 `BIFROST_TROJAN_PASSWORD`。Alice 客户端只填写自己的密码，不需要用户名或服务端密钥。每个 JSON 对象中的名字和凭据都应非空且唯一。

## 4. 获取并核对公开证书

在服务端 **设置 → 访问控制 → 代理证书** 中，按协议核对监听地址和证书名称。可复制完整的 `ca-sha256=` 值、展开 PEM 或下载对应的公开 CA。每个端口的所有用户共用该端口的 CA。单独修改用户密码无需换证。

```bash
bifrost -p 9900 account certificates
bifrost -p 9900 account certificates --protocol https --pin-only
bifrost -p 9900 account certificates --protocol trojan --pin-only
bifrost -p 9900 account certificates --protocol https --output ./https-ca.crt
bifrost -p 9900 account certificates --protocol trojan --output ./trojan-ca.crt
openssl x509 -in ./trojan-ca.crt -outform DER | openssl dgst -sha256
```

### 首次验证 HTTPS WebUI

先核对 SSH 主机身份。可以通过 SSH 转发访问回环管理页面下载 HTTPS 根证书，也可在本机运行第一条命令直接保存证书。下方的 9900 是服务器的主端口。请按实际配置替换。

```bash
ssh user@server 'bifrost -p 9900 account certificates --protocol https --output -' > bifrost-https-ca.crt
ssh user@server 'bifrost -p 9900 account certificates --protocol https --pin-only'
openssl x509 -in bifrost-https-ca.crt -outform DER | openssl dgst -sha256
```

核对后两条命令中的 64 位十六进制指纹。仅在一致时，将此 CA 导入专用浏览器配置的证书库并信任其签发的网站证书。根证书可为其他网站签名，仅信任自己管理的服务器。打开 `https://<BIFROST_HTTPS_NAME>:<HTTPS 端口>/_bifrost/`，使用证书中的 IP 或域名。远程管理仍需启用并登录。保留数据目录后，重启或自动续签无需重新导入。更换 CA 时移除旧信任并重新核对。

`--output -` 向标准输出写入 PEM。指定路径时，`--output` 仅创建新文件，`--json` 可读取完整列表及公开 PEM。离线时，在数据目录（默认 `~/.bifrost`，可用 `BIFROST_DATA_DIR` 指定）下分别读取 `https-proxy/ca.crt` 和 `trojan/ca.crt`。不要发送 `ca.key`。通过可信渠道核对 DER 证书的 SHA-256 指纹，确保其 64 位十六进制值与 CLI 输出一致。第三方客户端可在对应代理配置中信任该 CA。不要把代理 CA 安装为系统根证书。抓包用的 `bifrost ca export` 是另一套证书。

服务端首次启动自动生成独立 CA，之后每 24 小时轮换叶证书和私钥。使用 CA 指纹的客户端无需随叶证书轮换更新。更换 CA 后需重新分发对应指纹。使用固定叶证书指纹 `pin-sha256=` 时，每次换证都要重新核对。

## UDP 传输入口与 sing-box 客户端

三种入口均默认关闭，可同时承载 TCP 和 UDP。按需在第 1 节的服务端启动命令前设置下列变量。替换占位值，通过受保护的环境文件提供密码与私钥。跨设备连接时修改监听地址和证书名称，限制入站 UDP 端口的来源，管理端口保持本机可用。新协议仅用于入口，第 5 节的上游类型保持不变。

```bash
export BIFROST_HYSTERIA2_LISTEN=127.0.0.1:8445
export BIFROST_HYSTERIA2_NAME=127.0.0.1
export BIFROST_HYSTERIA2_USERS='{"phone":"<unique-password>"}'

export BIFROST_TUIC_LISTEN=127.0.0.1:8446
export BIFROST_TUIC_NAME=127.0.0.1
export BIFROST_TUIC_USERS='{"<uuid>":"<another-password>"}'

export BIFROST_WIREGUARD_LISTEN=127.0.0.1:51820
export BIFROST_WIREGUARD_PRIVATE_KEY='<server-private-key>'
export BIFROST_WIREGUARD_PEER_PUBLIC_KEY='<client-public-key>'
export BIFROST_WIREGUARD_PEER_IPS=10.31.0.2
```

- **Hysteria 2** 使用 `hysteria2` 出站，填写对应密码。单密码模式用 `BIFROST_HYSTERIA2_PASSWORD` 替换 `BIFROST_HYSTERIA2_USERS`。两者互斥。需要单独分流时使用具名用户，如 `phone`。
- **TUIC v5** 使用 `tuic` 出站，填写 `uuid` 和 `password`。`udp_relay_mode` 可选 `native` 或 `quic`。策略绑定使用小写、带连字符的 UUID。
- **WireGuard** 在两端分别执行 `sing-box generate wg-keypair`，只交换公钥。客户端在 `endpoints` 中配置 `wireguard`，填写本端私钥、`address: ["10.31.0.2/32"]` 和 `mtu: 1280`。在 `peers` 中填写服务端地址、端口、公钥和所需的 `allowed_ips`。服务端仅接受一个对端，`BIFROST_WIREGUARD_PEER_IPS` 为逗号分隔的隧道源 IP，不能填 CIDR。可选 `BIFROST_WIREGUARD_PRESHARED_KEY` 须两端一致。`BIFROST_WIREGUARD_USER` 默认为 `peer`。用户态网络栈仅转发 TCP 和 UDP，不能用 ping 判定连通性。

开启解码时，Hysteria 2 客户端需要在等待连接确认前发送 HTTP 请求或 TLS 握手的首批数据。先等确认再发送数据的客户端会走普通透传。命中解码规则时，Bifrost 由本机 HTTP 处理器接收连接，可以直接返回拦截响应。

**Hysteria 2 的域名分流。** 需要按域名选出口时，请让客户端在连接请求中传递目标域名。例如，curl 通过本地 SOCKS5 入口连接时可以使用 `socks5h`。透传时，Bifrost 在选定的上游连接成功后才发送一次成功的 `TCPResponse`。上游失败或超时、设备拒绝、所选出口不可用或缺少必需的订阅时，连接失败，不会改用直连。

如果请求只提供 IP，显式 IP 选路优先。开启名称探测时（默认在 80、443 端口），提前到达的 HTTP Host 或 TLS SNI 可以帮助选路。若客户端等待成功状态后才发送数据，且未提前提供可用名称，Bifrost 仍按原来的 IP 规则和设备策略连接，即使配置了其他域名规则。成功后才收到的域名不能切换已建连接的出口。仅配置域名规则无法保证这类 IP 请求经过指定出口。需要强制指定出口时，请同时约束 IP 选路或绑定设备出口。

Hysteria 2 和 TUIC 客户端都要设置 `server`、`server_port`，开启 TLS，设置 `alpn` 为 `["h3"]`，`server_name` 与相应的 `_NAME` 一致。启动后导出各自的公开 CA，按第 4 节用对应协议的 `--pin-only` 核对指纹，将文件传给客户端并在对应 TLS 配置中填写 `certificate_path`。在策略中心的设备授权中，选择入口协议和上述用户标识绑定出口。

```bash
bifrost -p 9900 account certificates --protocol hysteria2 --output ./hysteria2-ca.crt
bifrost -p 9900 account certificates --protocol tuic --output ./tuic-ca.crt
```

## 5. 配置 Bifrost 客户端和转发规则

在另一个终端设置下方环境变量。示例对应第 1 步的单用户模式。将占位符替换为实际值，用第 4 步得到的两个完整指纹分别填写 `PIN`，不要重复添加前缀。同机运行时，客户端使用独立数据目录和端口。跨设备时请将所有示例地址同步改为服务端地址。

```bash
export BIFROST_PROXY_EDGE_ENDPOINT=https://127.0.0.1:8443
export BIFROST_PROXY_EDGE_USERNAME=alice
export BIFROST_PROXY_EDGE_PASSWORD='<alice-proxy-password>'
export BIFROST_PROXY_EDGE_PIN='ca-sha256=<https-ca-digest>'

export BIFROST_PROXY_SS_ENDPOINT=shadowsocks://127.0.0.1:8388
export BIFROST_PROXY_SS_METHOD=aes-256-gcm
export BIFROST_PROXY_SS_PASSWORD='<shadowsocks-password>'

export BIFROST_PROXY_TR_ENDPOINT=trojan://127.0.0.1:8444
export BIFROST_PROXY_TR_PASSWORD='<trojan-password>'
export BIFROST_PROXY_TR_PIN='ca-sha256=<trojan-ca-digest>'
```

多用户模式下，将 `BIFROST_PROXY_SS_METHOD` 改为服务端的 2022 方法，将 `BIFROST_PROXY_SS_PASSWORD` 设为 `<server-key>:<alice-key>`，将 `BIFROST_PROXY_TR_PASSWORD` 设为 Alice 的 Trojan 密码。将下面内容保存为 `proxy-rules.txt`，用你有权访问的实际目标域名替换示例域名。

```txt
api.example.com proxy-https://127.0.0.1:8443?env=EDGE
files.example.com shadowsocks://127.0.0.1:8388?env=SS
media.example.com trojan://127.0.0.1:8444?env=TR
```

```bash
BIFROST_DATA_DIR="$HOME/.bifrost-client" bifrost start -H 127.0.0.1 -p 9901 --rules-file ./proxy-rules.txt --no-system-proxy --no-intercept --skip-cert-check
```

将应用的 HTTP 或 SOCKS5 代理指向 `127.0.0.1:9901`，访问匹配的目标。在客户端流量列表核对目标和命中规则。对于 UDP，检查同一会话的请求次数和上行、下行有效载荷字节数。

### 在加密入口按域名选择下一跳

在运行 Trojan 或 Shadowsocks 入口的机器上加载普通文本规则。下面两行将两个域名分给不同的出口。替换示例地址，并按上一节设置对应的 EAST、WEST 环境变量。

```text
east.example trojan://192.0.2.10:8444?env=EAST
west.example shadowsocks://192.0.2.20:8388?env=WEST
```

未指定端口的通配域名规则也匹配带端口的请求，例如 `**.example.com` 匹配 `api.v1.example.com:443`。只转发特定端口时写成 `**.example.com:443`。

入口先匹配客户端提供的地址。只有 IP 且没有匹配 host 或上游时，TCP 80 和 443 最多等 500 毫秒读取 HTTP Host 或 TLS SNI。UDP 443 尝试从 QUIC v1/v2 Initial 获取可见的 SNI。识别出的名称只用于选规则。除非显式指定 host，否则保留原目的地址。ECH 隐藏的内部名称无法恢复，建议让客户端传递域名。

生效的 host 规则优先。未命中规则时直连。域名走代理时留给出口解析，直连时支持 dns:// 规则。显式指定的 DNS 全部失败时停止该次转发。同一进程的规则如果指向已经到达的同一协议、本机地址和端口，该跳视为已完成。跨机器配置仍需避免循环。

TCP 支持 HTTP、HTTPS、Shadowsocks 和 Trojan 上游。UDP 请选 Shadowsocks 或 Trojan。HTTP CONNECT 不能传送 UDP，入口会丢弃匹配包并记录警告。上游连接失败不会改为直连。

### 排查分流

临时在启动命令前设置 `RUST_LOG=warn,bifrost_proxy::proxy::encrypted=trace,bifrost_proxy::proxy::socks::udp=debug`。查看 `encrypted ingress` 的识别来源和 `encrypted route` 的目标、上游协议、TCP 建连耗时与结果。建连成功只说明本地连接阶段完成。再核对出口日志、返回状态及 `encrypted relay finished` 上下行字节数。检查 dns、connect、udp_associate 阶段的错误。详细日志包含访问目标，排查后请关闭。

## 常见问题

- **证书列表为空**。确认查询的是服务端管理端口，且 HTTPS、Trojan、Hysteria 2 或 TUIC 端口已成功启动。仅启用 Shadowsocks 或 WireGuard 时列表为空是正常现象。
- **代理返回 407**。检查账号认证开关、账号是否启用和客户端密码。Web UI 登录密码与代理密码用途不同。
- **证书校验失败**。核对协议、访问主机名、系统时间和 CA 指纹。HTTPS 与 Trojan 的指纹不能互换。目标站点证书也要单独验证。
- **规则未生效**。`?env=` 后的配置名只用大写字母、数字和下划线。`ENDPOINT` 必须匹配代理协议、主机和端口，不带查询参数。修改环境后重启客户端。更多细节见[路由与转发规则](./routing.md)。

### WireGuard 私有设备网络（试验性，默认关闭）

在已启用 WireGuard 监听器的服务器上，可通过启动环境变量
`BIFROST_WIREGUARD_PRIVATE_NETWORK_ACL` 显式启用 10.77.0.0/24 私有组网。
先在策略中心分别创建 WireGuard 设备账号，再把实际账号 UUID 写为 ACL 的
`from` / `to`，按端口授权。例如仅允许手机访问 Mac 的 Sill TCP 7455：

```bash
export BIFROST_WIREGUARD_PRIVATE_NETWORK_ACL='{"rules":[{"from":"00000000-0000-0000-0000-000000000001","to":"00000000-0000-0000-0000-000000000002","tcp":[7455]}]}'
```

以上 UUID 仅为示例，必须替换为真实、独立的设备账号 UUID；`udp` 可选。
未授权、离线或非法目标直接丢弃，不经普通代理出站。空规则列表表示拒绝全部。
启用后重新导出 WireGuard 客户端配置，私网路由会优先于普通内网直连。
Mac 上接受本地应用连接需要系统 WireGuard 隧道；手机应在同一个 SFM 配置内
按私网 CIDR 分流，不要求更改 Sill 或将其端口暴露到公网。此初版仅支持 IPv4
管理账号之间的 TCP/UDP，不保证 ICMP、跨网关组网或公网 NAT 穿透。
见 [私有网络设计](https://github.com/bifrost-proxy/bifrost/blob/main/design/wireguard-private-network.md)。


私网访问可选择两种客户端方式：

- **同一 sing-box 配置中的 WireGuard endpoint**：导出代理账号时选择同一设备的 WireGuard 账号，私网 CIDR 单独走 WireGuard，其他站点继续使用原出口策略。手机不需要同时启用两个 VPN。
- **代理协议入口访问私网**：在设备账号中显式关联 HY2、TUIC、Trojan 或 Shadowsocks 托管账号和实际私有 WireGuard 设备身份，再导出该代理账号。私网目标经服务器桥接，ACL 仍按关联设备 UUID 和目标端口执行，不会变成可被其他设备主动连接的三层客户端。解除关联、停用或重置凭据会阻止旧会话。私网身份关联本身不授予端口权限。

设备可使用 `device-<UUID>.bifrost.internal` 或唯一的简单 ASCII 设备名称访问；私网 DNS 仅通过虚拟网关 `10.77.0.1:53`，不会转发至公网 DNS。私网 UDP 当前限单包 1252 字节；支持的服务仍需实际测试。高可用控制面尚在验证阶段，不应将独立部署多个服务器等同于跨网关组网。注意不要向公网开放待访问的 Sill 端口。
