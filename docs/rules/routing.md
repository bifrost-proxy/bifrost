> **中文** | [English](../../docs-en/rules/routing.md)

# 路由与转发规则

本章介绍控制请求目标地址和转发方式的规则。

[代理协议、账号与证书配置](./proxy-setup.md)提供完整的服务端和客户端操作步骤。

[策略中心](policy-center.md)支持按加密入口账号绑定路由、生成客户端订阅和回滚发布。

---

## 无匹配器开关与动态出口

把开关单独写在一行。逗号和竖线都可分隔多个能力。同一能力以最后一条有效声明为准。删除声明恢复默认值。配置按实例生效，保存后影响新请求。

```text
disable://processInfo
enable://sniff,subscription,autoSelect
```

| 能力 | 默认行为 | 关闭时 |
| --- | --- | --- |
| `processInfo` | 记录客户端进程，可用规则覆盖环境变量 `BIFROST_PROCESS_ATTRIBUTION` | 跳过仅用于展示的查询，保留应用 TLS 策略必要的查询 |
| `sniff` | Trojan 和 Shadowsocks 的 IP 目标默认识别 TCP 80、443 和 UDP 443。开启后扩展到其他端口 | 不根据 HTTP Host、TLS 或 QUIC 的 SNI 补充分流。显式 IP 路由始终优先 |
| `subscription` | 自动拉取并更新已声明的集合 | 停止拉取。保留同名同源的有效快照 |
| `autoSelect` | 按节点 TCP 建连耗时选择可达出口 | 固定使用组内第一项，停止探测 |

### 用独立指令控制进程识别

在 WebUI 的 **规则** 中选择已启用的文件，粘贴以下任意一个完整示例并保存。开关作用于当前实例的所有新请求，无需匹配器。不能添加域名、`*` 或过滤器。单独的 `enable://` 和 `disable://` 缺少能力名，校验会报错。常规转发规则仍需匹配器。

打开可选进程识别，适合要查流量来源的场景。

```text
enable://processInfo
```

减少可选查询，保留 TLS 应用策略所需的识别。

```text
disable://processInfo
```

同一能力按生效顺序取最后一条声明。先读启动时提供的规则，再读按顺序启用的已保存规则。例如以下配置会关闭进程识别，保留嗅探。

```text
enable://sniff,processInfo
disable://processInfo
```

把下面两行按顺序写入同一个文件，最终为开启。交换两行，最终为关闭。

```text
disable://processInfo
enable://processInfo
```

跨文件时，按规则列表的手动排序从前往后处理，跳过停用的文件。全局 Default 文件排在其他已保存文件之前。调整顺序会影响最终结果。后面的指令只覆盖点名的能力。

删除最后一行会恢复上一条声明。移除全部 `processInfo` 声明后依次回退到 `--process-attribution`、`BIFROST_PROCESS_ATTRIBUTION`、[CLI 或 WebUI 保存的最新默认值](../cli.md)。可在 **设置 → 性能** 核对来源。默认开启时关闭规则对应 `policy-only`，默认关闭时开启规则对应 `full`。

关闭后跳过可选的进程查询和后台回填。TLS 应用策略仍可要求查询，同一隧道已取得的信息可能保留，历史记录不重写。PID 仅供诊断，不能用于认证。此开关与[超级性能模式](../cli.md)相互独立。超级性能模式仍在内存中保留请求元数据和实时流量统计。未解密的 VPN 转发可在 **Network** 用 TCP、UDP、客户端 IP、账号、设备、主机与上下行字节筛选，无需启用进程识别。

临时端口沿用同一实例的启动参数、环境变量和最新默认设置。每个端口按自己加载的规则决定是否识别进程。设置页显示主监听器的生效状态。

### 动态出口示例

HTTP 和 HTTPS 节点可以指定一份绑定到该端点的[环境配置](#从环境变量读取代理配置)，例如 `hk node://https://proxy.example.net:443?env=HK`。节点 URL 不接受内联凭据或其他查询参数。HTTPS 配置还需要提供证书指纹。

下面是两台机器各自的规则文件。必须把示例地址改为已有代理地址，并按[加密上游配置](./proxy-setup.md)准备对应的环境变量。地址必须与环境变量中的端点一致。节点组应只包含期望地区的出口。没有匹配转发规则时从当前机器直连。

本地客户端只把海外集合送到香港。集合里也要包含需要第二跳的域名。

```text
overseas subscribe://https://rules.example.net/overseas.txt|3600
hk node://trojan://hk1.example.net:443?env=HK1
hk node://trojan://hk2.example.net:443?env=HK2
set://overseas select://hk
```

香港实例只把业务集合送到新加坡。其他流量从香港出站。

```text
ai subscribe://https://rules.example.net/ai.txt|1800
sg node://shadowsocks://sg.example.net:8388?env=SG
set://ai select://sg
```

- 订阅源是 UTF-8 纯文本。每行可写精确域名 `api.example.net`、仅子域 `*.example.net`、含根域 `.example.net`、单个 IP 或 IPv4、IPv6 网段。空行和以 `#` 开头的行忽略。按请求携带的域名或 IP 匹配，网段匹配不会预先解析域名。集合优先于 `*`，普通域名和域名通配优先于集合。可在同一集合上单独写 `set://overseas dns://192.0.2.53`。
- 订阅直接用 HTTPS 拉取，不跟随重定向。默认 3600 秒，可设 60 到 86400 秒。仅回环 IP 可以用 HTTP 和最短 2 秒。每份上限 4 MiB、10 万条，非法行或空集合会使整次更新失败。失败保留上一版，日志中记录集合名、版本和条目数。首次成功前或引用未定义集合时，该实例拒绝需要路由的请求，避免误直连。主监听器在数据目录的 `route-sets/` 保存上一次校验通过的集合。重启时按集合名和完整订阅 URL 读取，校验摘要并重新解析。改名、换源或文件损坏时不复用。停用拉取仍可读取快照。首次加载需要能直接访问订阅源。没有快照时从 5 秒开始指数退避重试，最长 60 秒，且不会超过配置的刷新间隔。有快照后恢复配置间隔。独立临时端口只保留内存快照。
- 组名和集合名允许 1 至 64 个英文字母、数字、下划线或连字符。自动模式每组最多 32 个节点，每轮并发建立 TCP 连接，超时 2 秒，正常轮询间隔 5 秒。差距不超过 10 毫秒时保留当前节点。日志记录组名、节点序号和建连耗时。该检查无法确认凭据、目标站点或 UDP 可用性。全部失效时匹配请求失败，恢复后新连接自动使用可用节点。既有连接不迁移。HTTP 和 HTTPS 上游仅用于 TCP，UDP 会被拒绝。
- 自动模式下，连接代理节点失败或与节点的 TLS 握手失败时（含 Trojan 的 UDP 关联），该请求返回错误，不重放。节点冷却 5 秒，同时触发新一轮探测。后续连接优先使用上次探测可用的其他节点。目标站点错误、代理返回的 CONNECT 拒绝和本机资源不足不触发这次切换。

组名、去重后的节点顺序和自动模式不变时，热更新保留当前出口、探测结果和冷却时间。改动节点后会重新选择。探测不能保证远端应用可用。快照没有自动过期时间，长期离线时请核对最后一次更新日志。移除订阅不会自动删除磁盘文件。

**协议与出口优先级**

- 普通 HTTP、SOCKS5、Shadowsocks 和 Trojan 请求采用有效的主机改写时，无需等待同一目标匹配的代理组就绪。若实际使用的组不可用或必需的订阅缺少快照，请求仍会失败。
- CONNECT 先合并 HTTPS 和隧道规则，再检查最终出口。针对该目标的 `tunnel://` 出口优先。如果最终选中的组不可用，请求失败。
- WebSocket 优先使用 WS 或 WSS 的出口，未指定时沿用 HTTP 或 HTTPS 规则。代理不可用时拒绝连接。已建立的连接保持原出口。
- SOCKS5 TCP 优先使用生效的主机改写。没有改写时先检查 HTTP 或 HTTPS 规则中的出口，再考虑 SOCKS5 出口。最终选中的组不可用时拒绝请求。必需的订阅未就绪时也拒绝请求。
- SOCKS5 UDP 先应用有效的 `host://` 改写。如果实际选中的代理只支持 HTTP CONNECT，数据报会被拒绝。
- Shadowsocks 和 Trojan 入口改写目标时，显式端口优先。`http://`、`ws://` 默认 80，`https://`、`wss://` 默认 443，`host://` 沿用原端口。

主监听器开启热更新时，规则管理接口确认新规则快照发布后才返回保存成功。保存后 5 秒内无法确认发布时返回 HTTP 503，文件已保存。请检查激活状态后再决定是否重试。自动选择的首次探测和额外监听端口的更新可能稍晚完成。

### 指定最终出口的 DNS

```text
one.example dns://192.0.2.53:5353,tcp://[2001:db8::53]:53
two.example dns://tls://192.0.2.53:853?name=dns.example.net
three.example dns://https://dns.example.net/dns-query?ip=192.0.2.53
four.example dns://quic://192.0.2.53?name=dns.example.net
five.example dns://h3://dns.example.net/dns-query?ip=192.0.2.53
```

裸 IP 和 `udp://` 使用 UDP。加密解析校验证书。按 IP 连接时可用 `name` 指定证书名称，HTTPS 和 HTTP/3 的域名端点须用 `ip` 指定引导地址。DoQ 和 HTTP/3 需要启用 `http3` 编译特性。按列表顺序尝试，全部失败时不改用系统解析。解析结果遵守返回的 TTL 和本机上限，TCP 在同一批地址之间回退，UDP 只发送一次。目标经过代理时域名交给下一跳，DNS 规则应写在实际直出节点。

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

> 本节的 HTTPS 代理、Shadowsocks 和 Trojan 功能需要包含 [PR #580](https://github.com/bifrost-proxy/bifrost/pull/580) 的构建。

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

## 原生 Shadowsocks 和 Trojan

Bifrost 可以在独立端口接收 Shadowsocks 或 Trojan 连接，也可以把 HTTP、CONNECT 和 SOCKS5 流量转发到这两种上游。

- 客户端通过 CONNECT 建立隧道时，原有的 TLS 会话会透传到目标站点。
- 如果客户端直接发送带完整 HTTPS 地址的请求，例如 `GET https://api.example/status HTTP/1.1`，Bifrost 会在隧道内与目标站点建立 TLS 连接。默认使用 443 端口，地址中指定的端口优先。Bifrost 按目标域名发送 SNI，并校验证书和主机名。上游代理的证书指纹只用于验证代理。
- SOCKS5 客户端通过 `UDP ASSOCIATE` 转发数据报。可在管理界面的流量列表查看会话、请求次数以及成功转发的上行和下行数据量。字节统计只包含有效载荷。

### 服务端

启动 Bifrost 前，按需设置以下一组或两组环境变量。各监听端口使用独立凭据，与 `--proxy-user` 分开。示例仅接受本机连接，请将管理端口也绑定到回环地址。

```sh
export BIFROST_SS_LISTEN=127.0.0.1:8388
export BIFROST_SS_METHOD=aes-256-gcm
export BIFROST_SS_PASSWORD='<shared secret>'

export BIFROST_TROJAN_LISTEN=127.0.0.1:8444
export BIFROST_TROJAN_NAME=127.0.0.1
export BIFROST_TROJAN_PASSWORD='<separate shared secret>'
```

Shadowsocks 在同一端口监听 TCP 和 UDP。单用户客户端使用与服务端相同的加密方法和密码。Bifrost 客户端在建立连接时发送目标地址，所有支持的加密方法（包括 Shadowsocks 2022）均允许应用先接收服务端的欢迎消息。

| 加密方法 | 密码格式 |
| --- | --- |
| `aes-128-gcm`, `aes-256-gcm`, `chacha20-ietf-poly1305`, `xchacha20-ietf-poly1305` | 双方约定的口令 |
| `2022-blake3-aes-128-gcm` | 16 个随机字节的 Base64 编码 |
| `2022-blake3-aes-256-gcm`, `2022-blake3-chacha20-poly1305` | 32 个随机字节的 Base64 编码 |

Trojan 通过 TLS 1.3 连接传输 TCP 和 UDP 流量。将 `BIFROST_TROJAN_NAME` 设为客户端连接时使用的主机名或 IP。服务端在数据目录的 `trojan/` 下保存独立的 CA，每 24 小时轮换一次叶证书和私钥。请通过可信渠道将公开证书 `trojan/ca.crt` 交给 sing-box 客户端，妥善保管 `ca.key`。

### 同一端口配置多个用户

用 JSON 对象将账号名映射到各自的凭据。每个账号的凭据都必须非空且唯一。Bifrost 会拒绝空对象、重名账号和重复凭据。账号名仅用于服务端标识，客户端只需证明自己持有凭据，无需另传用户名。修改或撤销账号后，请重启 Bifrost 使配置生效。

Shadowsocks 2022 的 AES-128 和 AES-256 方法支持扩展身份头（EIH）。在 `BIFROST_SS_PASSWORD` 中保留服务端密钥，另为每个用户生成独立密钥。AES-128 使用 `openssl rand -base64 16`，AES-256 使用 `openssl rand -base64 32`。2022 系列的 ChaCha20 和传统 AEAD 方法仅支持单用户。

```sh
export BIFROST_SS_METHOD=2022-blake3-aes-128-gcm
export BIFROST_SS_PASSWORD='<server key>'
export BIFROST_SS_USERS='{"alice":"<alice key>","bob":"<bob key>"}'
```

Trojan 多用户模式使用账号列表替代单用户密码。同时设置两个变量会报错。修改用户密码不会影响 CA 和服务端证书轮换。

```sh
unset BIFROST_TROJAN_PASSWORD
export BIFROST_TROJAN_USERS='{"alice":"<alice password>","bob":"<bob password>"}'
```

### 客户端

在规则编辑器中选择 `shadowsocks://` 或 `trojan://` 补全，再将示例地址和端口改为实际监听地址和端口。以下规则对应上面的本机配置。

```txt
api.example shadowsocks://127.0.0.1:8388?env=SS
media.example trojan://127.0.0.1:8444?env=TR
```

启动客户端前，设置与规则中 `?env=SS` 或 `?env=TR` 对应的环境变量。

```sh
export BIFROST_PROXY_SS_ENDPOINT=shadowsocks://127.0.0.1:8388
export BIFROST_PROXY_SS_METHOD=aes-256-gcm
export BIFROST_PROXY_SS_PASSWORD='<shared secret>'

export BIFROST_PROXY_TR_ENDPOINT=trojan://127.0.0.1:8444
export BIFROST_PROXY_TR_PASSWORD='<separate shared secret>'
export BIFROST_PROXY_TR_PIN='ca-sha256=<64 hex digits>'
```

如果服务端采用上面的多用户配置，请相应调整客户端的加密方法和凭据。每个客户端只接收自己的用户凭据，Shadowsocks 客户端还需要共用的服务端密钥。关闭多路复用后，sing-box 也可以使用这些密码格式。

```sh
export BIFROST_PROXY_SS_METHOD=2022-blake3-aes-128-gcm
export BIFROST_PROXY_SS_PASSWORD='<server key>:<alice key>'
export BIFROST_PROXY_TR_PASSWORD='<alice password>'
```

两种规则都必须指定 `?env=PROFILE`。将 `ENDPOINT` 设为规则中去掉查询参数后的完整代理地址。规则内直接填写凭据会被拒绝。

连接 Bifrost Trojan 服务端时，在服务端数据目录执行 `openssl x509 -in trojan/ca.crt -outform DER | openssl dgst -sha256`。通过可信渠道核对指纹后，在客户端把 `PIN` 设为 `ca-sha256=` 加上该指纹。叶证书轮换时，CA 指纹仍然有效。若使用 `pin-sha256=` 固定叶证书指纹，每次换证后都需要更新客户端配置。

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
