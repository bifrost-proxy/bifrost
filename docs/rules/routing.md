# 路由与转发规则

本章介绍控制请求目标地址和转发方式的规则。

---

## host

将请求重定向到指定主机，是最常用的路由规则。

### 语法

```
pattern host://target[:port]
```

### 参数说明

| 参数     | 说明            | 示例                           |
| -------- | --------------- | ------------------------------ |
| `target` | 目标主机名或 IP | `127.0.0.1`, `api.backend.com` |
| `port`   | 可选，目标端口  | `8080`, `3000`                 |

### 基础示例

```bash
# 域名重定向到本地
www.example.com host://127.0.0.1

# 域名重定向到指定端口
www.example.com host://127.0.0.1:8080

# 域名重定向到另一域名
www.example.com host://api.backend.com

# 带端口的目标
www.example.com host://api.backend.com:3000
```

### HTTPS CONNECT 行为

`host://` 会改变请求的上游目标地址。对 HTTPS `CONNECT` 或 SOCKS5 建立的 TLS 隧道，命中具备明确域名/IP 作用域的 `host://` 规则时，即使 pattern 没有 `https://` 前缀，Bifrost 也会自动开启 TLS 解包，让内层 HTTPS 请求继续按 path、过滤器和优先级匹配。

如果希望按 HTTPS path、请求/响应头或 body 做处理，可以使用明确域名/IP pattern 的路径级路由或内容类规则；这类规则同样可自动触发 TLS 解包，不要求 matcher 前写 `https://`。例如 `www.example.com/api https://127.0.0.1:8443` 会先根据 `www.example.com` 识别需要解包，再在内层请求中按 `/api` 精确匹配。

### 通配符匹配

```bash
# 单级子域名通配（匹配 a.example.com, b.example.com）
*.example.com host://backend.local

# 多级子域名通配（匹配 a.b.example.com, x.y.z.example.com）
**.example.com host://backend.local
```

### 路径匹配

```bash
# 匹配特定路径
www.example.com/api host://api-server.local

# 路径通配
www.example.com/api/* host://api-server.local
```

### 测试用例

| 测试场景     | 规则                                    | 请求                            | 预期                   |
| ------------ | --------------------------------------- | ------------------------------- | ---------------------- |
| 基础重定向   | `test.com host://127.0.0.1:MOCK_PORT`   | `GET http://test.com/`          | 请求到达 Mock 服务器   |
| 带端口重定向 | `test.com host://127.0.0.1:8888`        | `GET http://test.com/`          | 请求转发到 8888 端口   |
| 路径保留     | `test.com host://127.0.0.1:MOCK_PORT`   | `GET http://test.com/api/users` | 路径 `/api/users` 保留 |
| 通配符匹配   | `*.test.com host://127.0.0.1:MOCK_PORT` | `GET http://api.test.com/`      | 匹配成功               |

---

## xhost

与 `host` 类似，但即使请求被其他规则处理，`xhost` 仍然会执行。

### 语法

```
pattern xhost://target[:port]
```

### 示例

```bash
www.example.com xhost://127.0.0.1:8080
```

---

## http / https

`http://` 和 `https://` 是显式上游协议转发规则。它们和 `host://` 一样会保留原请求路径与查询参数，但会把上游协议固定为 HTTP 或 HTTPS。

### 语法

```txt
pattern http://target[:port]
pattern https://target[:port]
```

### 示例

```bash
# 强制走 HTTP 上游
api.example.com http://127.0.0.1:3000

# 强制走 HTTPS 上游
api.example.com https://backend.example.com

# 路径级 HTTPS 转发：HTTPS CONNECT 阶段会因具体域名作用域自动解包，
# matcher 前不需要额外写 https://
api.example.com/v1 https://10.0.0.10:8443
```

### 正则 / 路径通配命中后精确转发到指定资源

当 pattern 是正则（`/.../`）或以 `^` 开头的路径通配符，并且 `http://` / `https://` 目标 URL 明确包含非根路径时，该目标路径表示**完整的目标资源**。Bifrost 会把命中的请求内部转发到这个资源，不再拼接原请求的目录、文件名、hash 或 query。

```txt
/\/component-custom-mix-eu-fest-track-load-comp-index\.[^\/]*\.js/ http://127.0.0.1:9798/component-custom-mix-eu-fest-track-load-comp-index.js
```

例如下面的请求：

```txt
https://sf16-website-login.neutral.ttwstatic.com/obj/.../component-custom-mix-eu-fest-track-load-comp-index.9230df8f.1.0.1.6642.js?source=cdn
```

会直接请求：

```txt
http://127.0.0.1:9798/component-custom-mix-eu-fest-track-load-comp-index.js
```

这里是代理内部的上游目标改写，客户端会直接收到目标资源的响应，**不会返回 HTTP 301/302**。需要让客户端发生 3xx 跳转时，请使用 `redirect://`。

兼容边界：

- 正则或 `^` 路径通配规则只指定目标 origin（例如 `http://127.0.0.1:9798`）时，仍保留原请求 path 和 query。
- 普通域名、IP 和普通 wildcard 的路径转发继续使用原有前缀替换语义，不会因这项能力变成精确资源替换。
- 精确目标 URL 自己携带的 query 会被保留；原请求 query 不会追加到该精确目标。
- 多条路由同时匹配时，仍按既有优先级和 first-win 选择目标。

若目标是 WebSocket，请优先使用 [WebSocket 规则](./websocket.md) 中的 `ws://` / `wss://`。

### HTTPS CONNECT 行为

带具体域名/IP 作用域的 `http://` / `https://` 路径级路由会自动开启 TLS 解包，即使 pattern 没有协议前缀。Bifrost 在 CONNECT 阶段只能看到 host；当 matcher 的 host 作用域覆盖当前目标时，会先解包，让后续内层 HTTPS 请求按 path、过滤器和优先级正常选择最具体规则。

如果目标地址与 pattern 指向同一站点，例如 `example.com/app https://example.com/app`，parser 会把它规范为 `passthrough://`。`passthrough://` 与其他路由目标遵循 first-win：更高优先级的具体 `https://` / `http://` / `host://` 决策已经选中时，后续更宽泛 passthrough 不会覆盖它。

---

## http3

为命中的请求启用上游 HTTP/3 尝试。

### 语法

```txt
pattern http3://
pattern h3://
```

### 使用场景

- 默认保持现有的 HTTP/1.1 / HTTP/2 上游代理行为
- 只对指定域名显式启用上游 H3 探测与协商
- 验证目标服务是否支持 QUIC/HTTP/3

### 示例

```bash
# 对指定站点启用上游 H3 尝试
chatgpt.com http3://

# 使用别名
api.example.com h3://
```

### 行为说明

- 该规则只控制代理到目标服务的上游连接
- 不会因此自动开启下游 UDP/QUIC 监听
- 仅对 HTTPS 上游请求生效
- 若 QUIC 建连失败且尚未开始发送请求，会回退到 HTTP/1.1 / HTTP/2。开始发送后不做跨协议重试
- 普通响应默认流式转发，不对合法下载设置总大小上限。需要完整响应体的规则使用有限缓冲；可选捕获达上限后继续转发原始流，无法执行的显式完整响应体规则返回明确错误
- 对普通绝对 URI 请求可直接生效；对浏览器常见的 HTTPS `CONNECT` 流量，通常需要 TLS interception 后，代理才能在解密后的转发阶段尝试 H3

### 测试用例

| 测试场景  | 规则                 | 预期                                  |
| --------- | -------------------- | ------------------------------------- |
| 默认关闭  | 无                    | 访问 H3-only HTTPS 目标时不会主动走 H3 |
| 显式启用  | `test.com http3://`  | 代理优先尝试上游 H3，发送前失败可回退   |
| 别名启用  | `test.com h3://`     | 与 `http3://` 行为一致                |

---

## upstreamUnsafeSsl

为命中的单条规则允许不安全的上游 HTTPS 证书。适用于内网、自签名或测试环境上游，不需要通过启动参数全局开启 `--unsafe-ssl`。

### 语法

```
pattern https://host:port upstreamUnsafeSsl://true
```

`true` 可替换为 `1` / `yes` / `on`；裸 `upstreamUnsafeSsl://` 也视为启用。需要在组合规则中显式关闭时，可写 `upstreamUnsafeSsl://false`。

### 示例

```txt
qianchuan.jinritemai.com https://10.37.102.138:8080 upstreamUnsafeSsl://true
qianchuan.jinritemai.com https://10.37.102.138:8080 upstreamUnsafeSsl://true excludeFilter:///account excludeFilter:///api
```

### 行为说明

- 只影响 Bifrost 连接上游 HTTPS 服务时的证书校验。
- 只对命中该规则的请求生效；其他请求仍执行默认安全校验。
- 不改变客户端对 Bifrost CA 或目标站点证书的信任状态。
- 可以与 `https://`、`host://`、`tunnel://` 等上游路由规则组合；它不会单独改变请求目标。
- 对需要更精细匹配的路径应结合 `includeFilter`、`excludeFilter` 或正则过滤器使用。
- 如果未配置该协议且上游 TLS 证书不可信，Bifrost 返回的默认错误响应会提示在匹配规则上追加 `upstreamUnsafeSsl://true`。

### 测试用例

| 测试场景 | 规则 | 预期 |
| -------- | ---- | ---- |
| 单规则允许不安全证书 | `test.com https://127.0.0.1:8443 upstreamUnsafeSsl://true` | 自签名 HTTPS 上游可以成功转发 |
| 未命中规则仍保持安全校验 | `other.com https://127.0.0.1:8443` | 自签名 HTTPS 上游返回 TLS 校验失败 |
| 失败提示可操作 | 未配置 `upstreamUnsafeSsl` 且上游证书不可信 | 默认错误响应 body 包含 `upstreamUnsafeSsl://true` 建议 |

---

## proxy

通过 HTTP 或 HTTPS 代理转发请求。

### 语法

```
pattern proxy://proxy_host:proxy_port
```

### 参数说明

| 参数         | 说明           |
| ------------ | -------------- |
| `proxy_host` | 代理服务器地址 |
| `proxy_port` | 代理服务器端口 |

### 示例

```bash
# 通过代理转发所有请求
* proxy://proxy.company.com:8080

# 特定域名通过代理
*.internal.com proxy://proxy.internal:3128

# 带认证的代理（通过 URL）
example.com proxy://user:pass@proxy.com:8080
```

### HTTPS CONNECT 行为

使用 `proxy-https://` 选择 HTTPS 代理。以下规则保留目标站的 TLS 连接，并在向代理发送用户名和密码前校验代理证书。

```txt
example.com proxy-https://user:pass@proxy.example:443
```

省略 HTTPS 端口时使用 443。默认信任公共根证书。自签名代理可在地址末尾追加 `?pin-sha256=<64位十六进制指纹>`，从可信渠道取得代理叶证书 DER 内容的 SHA-256。指定指纹后仍校验主机名、有效期和握手签名。更换证书后需要同步更新指纹。规则文件中含明文密码，请勿分享或同步含有真实凭据的规则。

### 从环境变量读取代理配置

```txt
example.com proxy-https://proxy.example:443?env=SG
internal.example proxy://127.0.0.1:8080?env=LOCAL
```

```sh
export BIFROST_PROXY_SG_ENDPOINT=https://proxy.example:443
export BIFROST_PROXY_SG_USERNAME='demo'
export BIFROST_PROXY_SG_PASSWORD='<password>'
export BIFROST_PROXY_SG_PIN='ca-sha256=<64 hex digits>'

export BIFROST_PROXY_LOCAL_ENDPOINT=http://127.0.0.1:8080
export BIFROST_PROXY_LOCAL_USERNAME='demo'
export BIFROST_PROXY_LOCAL_PASSWORD='<password>'
```

在启动 Bifrost 客户端前设置以下环境变量。规则只保存配置名，允许大写英文字母、数字和下划线。进程在建立上游连接时读取变量，更改启动环境后需重启客户端。用户名和密码直接填写原值，无需 URL 编码。用户名不能含冒号。

`ENDPOINT` 必须与规则中的协议、主机和端口匹配。`proxy-https` 还要求设置 `PIN`，轮换证书使用 `ca-sha256=`，固定叶证书使用 `pin-sha256=`。不要混用行内凭据和 `?env=`。必填项缺失、为空或校验失败时连接失败。`proxy` 使用明文 HTTP，不读取指纹，凭据可被链路上的观察者读取，仅在可信网络使用。

### Bifrost 双端加密与证书轮换

在服务端配置代理账号并将主监听地址限定为回环地址。启动前设置 `BIFROST_HTTPS_LISTEN`（如 `127.0.0.1:8443`）和 `BIFROST_HTTPS_NAME`（客户端使用的域名或 IP）。只有独立 HTTPS 端口使用 TLS 1.3。它要求代理密码认证，管理后台沿用独立的访问设置。启用后更换主端口需重启进程。

首次启动在数据目录的 `https-proxy/` 中生成独立 CA。不要分发 `ca.key`。用 `openssl x509 -in ca.crt -outform DER | openssl dgst -sha256` 取得指纹，经可信渠道交给客户端，在规则末尾加 `?ca-sha256=<64位十六进制指纹>`。客户端在 TLS 握手中获取证书链，校验 CA 指纹、证书链、名称和有效期。不要通过未验证的首次连接获取信任依据。

使用 `ca-sha256=` 时，每次新连接都验证同一 CA 指纹。客户端即使离线跨过多轮换证，也能直接验证当前叶证书，无需保留旧连接。指纹不能用于派生会话密钥。更换 CA 或丢失服务端 CA 文件时，客户端会拒绝不匹配的证书链，需通过可信渠道重新配置。

服务端每 24 小时更换叶证书和私钥，证书有效期 48 小时。轮换失败会在 5 分钟后重试。活跃隧道保持连接。每次新 TLS 连接独立协商密钥。轮换 CA 时需要重新分发指纹。代理地址及流量特征仍可见。

`proxy://` 只选择下游代理出口。对 HTTPS `CONNECT` 或 SOCKS5 建立的 TLS 隧道，命中纯 `proxy://` 规则时，Bifrost 会向下游代理发送 `CONNECT original_host:original_port` 并透传原始 TLS 字节，不会因为这条规则自动解包。

这是严格边界：即使 proxy 规则 matcher 带具体域名或路径，例如 `example.com/app proxy://127.0.0.1:8080`，只要目标协议只有下游代理转发这一类，就不能因为这条 proxy 规则自动 TLS 解包。

仍会触发解包的情况：

- 全局 TLS 拦截已开启，或目标命中 TLS include / 应用 include。
- 规则显式配置了 `tlsIntercept://`。
- 同一目标命中需要读取/修改 HTTPS 内层 HTTP 的规则，并且该规则 pattern 有明确 host 作用域，例如 `api.example.com resHeaders://X-Debug=1`、`*.example.com reqHeaders://X-Env=test`、`192.168.1.10 resBody://...`。
- 同一目标命中路径级 `http://` / `https://` / `host://` / `xhost://` / `ws://` / `wss://` 路由，并且 matcher 有明确 host 作用域，例如 `api.example.com/v1 https://10.0.0.10:8443`。

不会单独触发自动解包的情况：

- 纯下游代理：`example.com proxy://127.0.0.1:8080`。
- 纯 wildcard / regex 内容规则：`* resHeaders://X-Debug=1`、`*/api/* resHeaders://X-Debug=1`、`/api\/v\d+/ resHeaders://X-Debug=1`。

### 测试用例

| 测试场景      | 规则                                              | 预期                   |
| ------------- | ------------------------------------------------- | ---------------------- |
| HTTP 代理转发 | `test.com proxy://127.0.0.1:PROXY_PORT`           | 请求通过代理服务器转发 |
| 代理认证      | `test.com proxy://user:pass@127.0.0.1:PROXY_PORT` | 代理收到认证信息       |

---

## Native Shadowsocks and Trojan

Bifrost can accept either protocol on a dedicated listener or use it as an upstream for HTTP, CONNECT and SOCKS5 traffic. SOCKS5 UDP ASSOCIATE carries datagrams. CONNECT preserves the destination TLS session.

### Server

Set one or both groups before starting Bifrost. Each listener has its own credentials, separate from `--proxy-user`. These examples accept only local clients. Keep the main management port on loopback.

```sh
export BIFROST_SS_LISTEN=127.0.0.1:8388
export BIFROST_SS_METHOD=aes-256-gcm
export BIFROST_SS_PASSWORD='<shared secret>'

export BIFROST_TROJAN_LISTEN=127.0.0.1:8444
export BIFROST_TROJAN_NAME=127.0.0.1
export BIFROST_TROJAN_PASSWORD='<separate shared secret>'
```

Shadowsocks binds TCP and UDP on the same port. Single-user clients use the server method and password. For 2022 methods the Bifrost client sends the target with the first application write, so choose a different method for protocols that wait for a server greeting.

| Methods | Password |
| --- | --- |
| `aes-128-gcm`, `aes-256-gcm`, `chacha20-ietf-poly1305`, `xchacha20-ietf-poly1305` | Shared passphrase |
| `2022-blake3-aes-128-gcm` | 16 random bytes encoded as Base64 |
| `2022-blake3-aes-256-gcm`, `2022-blake3-chacha20-poly1305` | 32 random bytes encoded as Base64 |

Trojan carries TCP and UDP over a TLS 1.3 connection. Set `BIFROST_TROJAN_NAME` to the hostname or IP clients use. The server keeps a separate CA under `trojan/` in its data directory and rotates the leaf certificate and private key every 24 hours. Give sing-box clients the public `trojan/ca.crt` through a trusted channel. Keep `ca.key` private.

### Multiple users on one listener

Use a JSON object mapping account names to secrets. Assign a unique, nonempty secret to every account. Bifrost rejects empty maps, duplicate names and repeated credentials. Names label the accounts on the server. A client sends proof of its credential without a separate username field. Restart Bifrost to apply changes, including revocation.

For Shadowsocks 2022, keep the server key in `BIFROST_SS_PASSWORD` and add a separate key for each user. The AES-128 and AES-256 methods support extensible identity headers (EIH). Generate each key independently with `openssl rand -base64 16` for AES-128 or `openssl rand -base64 32` for AES-256. The 2022 ChaCha20 and traditional AEAD methods use single-user authentication.

```sh
export BIFROST_SS_METHOD=2022-blake3-aes-128-gcm
export BIFROST_SS_PASSWORD='<server key>'
export BIFROST_SS_USERS='{"alice":"<alice key>","bob":"<bob key>"}'
```

For Trojan, replace the single password with the account list. Setting both variables is an error. The CA and rotating server identity are independent of user passwords.

```sh
unset BIFROST_TROJAN_PASSWORD
export BIFROST_TROJAN_USERS='{"alice":"<alice password>","bob":"<bob password>"}'
```

### Client

```txt
api.example shadowsocks://127.0.0.1:8388?env=SS
media.example trojan://127.0.0.1:8444?env=TR
```

```sh
export BIFROST_PROXY_SS_ENDPOINT=shadowsocks://127.0.0.1:8388
export BIFROST_PROXY_SS_METHOD=aes-256-gcm
export BIFROST_PROXY_SS_PASSWORD='<shared secret>'

export BIFROST_PROXY_TR_ENDPOINT=trojan://127.0.0.1:8444
export BIFROST_PROXY_TR_PASSWORD='<separate shared secret>'
export BIFROST_PROXY_TR_PIN='ca-sha256=<64 hex digits>'
```

For the multi-user examples above, change the client method and credentials as follows. Each client receives only its own user credential and, for Shadowsocks, the common server key. The same password formats work in sing-box with multiplexing disabled.

```sh
export BIFROST_PROXY_SS_METHOD=2022-blake3-aes-128-gcm
export BIFROST_PROXY_SS_PASSWORD='<server key>:<alice key>'
export BIFROST_PROXY_TR_PASSWORD='<alice password>'
```

Both rules require `?env=PROFILE`. Use the exact endpoint from the rule without its query. Inline credentials are rejected. For a Bifrost Trojan server, run `openssl x509 -in trojan/ca.crt -outform DER | openssl dgst -sha256` from the server data directory. Set the client pin to `ca-sha256=` followed by the verified digest. This pin survives leaf rotation. A fixed `pin-sha256=` leaf digest requires a client update when the leaf changes.

---

## pac

`pac://` 执行 PAC (Proxy Auto-Config) 脚本的 `FindProxyForURL(url, host)`，根据脚本返回值为当前请求选择直连或上游代理。PAC 脚本只在显式命中的 Bifrost 规则中生效；Bifrost 自身的 Sync、upgrade、remote relay、AI provider 等外部链路不会因此读取系统代理或系统 PAC。

支持的 PAC 来源：

- 规则文件内嵌值或全局 Values：`pac://{corp.pac}`
- 本地文件：`pac:///Users/me/proxy.pac`
- 远程 URL：`pac://https://example.com/proxy.pac`
- 短内联脚本：`pac://(function FindProxyForURL(url, host) { return "DIRECT"; })`

支持的返回值包括 `DIRECT`、`PROXY host:port`、`HTTP host:port` 和 `HTTPS host:port`。`DIRECT` 会清除当前请求已有的上游代理；`PROXY`/`HTTP`/`HTTPS` 会映射到 Bifrost 现有的上游代理转发链路。若返回多个候选，Bifrost 选择第一个当前支持的候选。

### 语法

```
pattern pac://value [filters...]
```

### 示例

````bash
# 内嵌 PAC 脚本
``` corp.pac
function FindProxyForURL(url, host) {
  if (dnsDomainIs(host, ".corp.example")) {
    return "PROXY 127.0.0.1:8080";
  }
  return "DIRECT";
}
```
*.corp.example pac://{corp.pac}

# 远程 PAC 脚本
* pac://https://example.com/proxy.pac
````

---

## tunnel

`tunnel://` 用于重定向 CONNECT 隧道目标，适合只想改隧道上游地址、不解密 HTTPS 内容的场景。CONNECT 隧道只是其主要用途：`tunnel://` 规则同样会为匹配的明文（非 CONNECT）HTTP 请求改写上游地址，对这类请求的行为与 `host://` 相同。若需要按 HTTPS path 匹配或改写明文内容，应使用 `tlsIntercept://` 让代理看到解密后的 HTTP 请求。

### 语法

```txt
pattern tunnel://target[:port]
```

### 示例

```bash
# 把 CONNECT 隧道转到指定主机
api.example.com tunnel://127.0.0.1:8443
```

---

## 规则组合

路由规则可以与其他规则组合使用：

```bash
# 路由 + 请求头修改
www.example.com host://backend.local reqHeaders://(X-Forwarded-Host:www.example.com)

# 路由 + 过滤器
www.example.com host://backend.local includeFilter://m:GET

# 路由 + 响应修改
www.example.com host://backend.local resCors://*
```

---

## 注意事项

1. **路径保留**：使用 `host` 时，原始请求的路径和查询参数会保留
2. **上游协议**：裸 `host:port` 会按 `host://` 路由，非 443/8443 端口默认使用明文 HTTP；如果目标服务在非标准端口上提供 HTTPS，必须显式写 `https://host:port`
3. **Host 头部**：默认情况下，`Host` 头部会更新为目标主机
4. **HTTPS 处理**：对于 HTTPS 请求，需要安装/信任 Bifrost CA 证书才能进行内容修改
5. **优先级**：当前文档仅覆盖仓库内已实现并稳定支持的路由协议；如需查看历史设计，请以代码支持集为准
