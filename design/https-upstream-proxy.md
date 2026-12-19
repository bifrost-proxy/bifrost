# HTTPS 上游代理

在 proxy 规则值中显式使用 https://，让 HTTP 转发、CONNECT 和 SOCKS5 的上游连接共用 TLS 建连逻辑。无协议和 http:// 仍走 TCP。先验证代理再发送含认证信息的请求。默认使用公共根证书，自签名场景允许在单条规则上指定叶证书 SHA-256，检查名称、有效期和握手签名。代理 TLS 与目标站的 TLS 互相独立。连接失败直接报错，禁止退回明文。

验证覆盖普通 HTTP 代理兼容、TLS 认证、错误指纹、无效参数和 HTTPS 目标透传。使用隔离目录及非默认端口验证真实 CLI，并检查日志没有输出上游密码。

## Bifrost 双端模式

客户端用 proxy-https:// 选择 HTTPS 上游。服务端启用独立 TLS 1.3 监听地址，普通管理端保留回环监听。握手用临时密钥协商会话密钥，禁用早期数据和会话票据。客户端验证链尾 CA 的 SHA-256 与规则匹配，再用该 CA 验证叶证书、时间和服务名。CA 从独立目录加载，不能复用目标站拦截的 CA。服务端定时每 24 小时签发新私钥和有效期 48 小时的叶证书。首次签发和轮换时，叶证书的颁发机构密钥标识（AKI）与签发 CA 的主体密钥标识（SKI）一致。已有连接保持，后续握手使用新证书。客户端只信任通过可信渠道预先确认的 CA。链路元数据仍可见。

## HTTPS 管理入口的首次信任

各监听端口按实际绑定的端口校验管理请求的 Host，沿用管理端的远程访问开关和身份验证。设置中的访问控制页与 CLI 使用同一份运行中监听器的公开 CA。CLI 支持把 PEM 写到标准输出，用户可以通过已核验的 SSH 连接在本地保存证书。客户端须独立核对指纹后再信任，避免从未经验证的页面同时获取证书和信任依据。

## Encrypted upstream regression checks

The client sends the target during connection setup. A Shadowsocks 2022 header without application data needs nonempty padding. Use the protocol library for encryption, identity keys and replay checks, and validate the echoed request salt before returning any payload. Origin TLS uses the resolved request policy after the encrypted tunnel opens. Proxy trust and credentials stay independent. Direct SOCKS5 UDP keeps separate relay sockets for each downstream address and destination address family.

First review the framing, nonce check, origin policy and UDP session key with the proxy library tests. Then run TC-EPI-11 and TC-EPI-12, the sing-box matrix and the rule suites, checking failed credentials and both address families. Update the routing references, run rust-project-validate and make coverage-changed, then check the 90% changed-line gate in CI.

## Encrypted ingress routing

Resolve the authenticated destination before looking it up locally. Use the same synthetic HTTP or HTTPS authority as SOCKS, with CONNECT for streams and GET for UDP packets. Port 443 selects HTTPS. An active host override takes priority over a proxy. Keep the destination domain for the next hop. No payload inspection or certificate interception is needed.

The TCP path shares the upstream CONNECT dialer. Each encrypted UDP association owns a bounded set of encrypted workers keyed by destination and upstream, plus a bounded reply queue. Only the association loop writes the downstream stream, preserving partially read frames when replies arrive. Dropping the association cancels its workers. A failed upstream never triggers a direct retry. HTTP CONNECT cannot carry datagrams, so discard UDP matching an HTTP upstream.

Use the loopback routing test to check selective forwarding, including a bad second-hop password and an unmatched direct destination. For IP-only TCP 80/443 buffer a bounded prefix for up to 500 ms, then replay every byte. IP-only UDP 443 uses the visible name in QUIC Initial packets. Reassemble CRYPTO fragments by destination and client DCID, cap pending destinations at eight per association, and release the original datagrams in arrival order. Incomplete handshakes expire on subsequent traffic after three seconds. The destination hint is scoped to the association and address. It cannot distinguish concurrent connections to the same address within a single association or recover ECH inner names.

Use the server DNS resolver only on a direct route with configured servers. Treat an upstream pointing to the listener itself as a completed hop. Record the protocol, route source, timing and relay counts without logging profile URLs or payloads.

## Listener routing and attribution

HTTP and HTTPS selection nodes carry an optional endpoint-bound environment profile to the existing connector. SOCKS TCP chooses an active host rewrite before a scheme-specific exit and then a SOCKS exit. A missing selection still counts as a candidate. A missing subscription snapshot blocks every route. Keep selection failures attached to their candidates through CONNECT and WebSocket rule merging. At the final check, an active, parseable host rewrite supersedes an unused selection. HTTP, encrypted ingress and SOCKS5 UDP share this check.

Encrypted listeners read the IPv6-only option on their wildcard socket once. Only dual-stack binds also match local IPv4 addresses on the same protocol and port. HTTPS traffic uses the bound listener port for recording. Temporary ports read live process attribution settings without publishing their rule overrides to the main listener's settings page.

Run [the listener regression](../e2e-tests/tests/test_listener_routing.py) for the CLI and traffic API. The Linux socket test checks both IPv6-only settings without accepting wildcard connections.
