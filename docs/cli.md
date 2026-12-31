> **中文** | [English](../docs-en/cli.md)

# CLI 详细命令

本文档集中说明 `bifrost` CLI 的所有顶层命令、主要子命令、环境变量和规则模板变量。若只想按使用场景快速上手，请先看 [CLI 快速开始](./cli-quick-start.md)。

## 帮助与文档入口

```bash
bifrost --help
bifrost <command> --help
bifrost <command> <subcommand> --help
```

顶层 `bifrost --help` 保持短输出：只展示常用示例、默认行为和关键文档链接，避免手写长参考与实际子命令参数漂移。详细参数以对应子命令 help 和本文档为准。

阅读原则：

- 本文档解释“这个命令做什么、何时使用、如何组合使用”；每个参数的最终解析以 `bifrost <command> --help` 为准。
- 会产生外部副作用的命令会明确标注，例如系统代理、shell rc 写入、远程 shell 执行、清空缓存、清除流量记录。
- `setting` 始终管理本机数据目录；`remote` 才会操作已连接的远端 Bifrost。不要把这两类命令混用。
- `--port` 在顶层和 `start` 中表示代理监听端口；在 `traffic list` 中 `--port` 表示 Admin API 端口，按流量入口端口过滤请用 `--listener-port` 或 `--proxy-port`。

关键文档：

- [CLI 快速开始](./cli-quick-start.md)：按使用场景选择命令路径
- [安装与启动](./getting-started.md)：安装方式与首次启动
- [规则语法](./rule.md)：规则整体结构、过滤器、优先级
- [匹配器](./pattern.md)：domain / wildcard / regex / path wildcard 等匹配逻辑
- [操作符说明](./operation.md)：`host://`、`reqHeaders://`、`file://` 等 operation 的值格式
- [规则协议手册](./rules/README.md)：按协议分类的完整能力说明

## 命令覆盖索引

| 命令 | 用途 | 本文档位置 |
| --- | --- | --- |
| `account` | 管理代理账号、更新密码、查看及导出 HTTPS 和 Trojan 公开 CA | [代理协议、账号与证书配置](./rules/proxy-setup.md) |
| `start` | 启动 HTTP/HTTPS/SOCKS5 代理，可配置 TLS 拦截、系统代理、规则、访问控制 | [`start` 命令](#start-命令) |
| `stop` / `restart` / `status` | 停止、重启、查看代理状态 | [服务管理](#服务管理) |
| `rule` | 管理本地规则：新增、更新、启停、排序、查看运行时 active 视图 | [规则管理](#规则管理) |
| `group` | 管理远端/共享 Group 与 Group 规则 | [Group 管理](#group-管理) |
| `port` | 绑定临时代理端口到显式规则集 | [临时端口规则绑定](#临时端口规则绑定) |
| `device` | 管理设备、导出配置、按方向授权私网端口 | [设备管理](#设备管理) |
| `vpn` | 使用本机虚拟网卡连接、查看和断开私网 | [原生私网客户端](#原生私网客户端) |
| `policy` | 管理加密入口的策略中心版本、设备账号绑定、校验与回滚 | [策略中心](./rules/policy-center.md) |
| `ca` | 生成、安装、导出、查看 Bifrost CA | [CA 证书管理](#ca-证书管理) |
| `whitelist` | 管理本机代理访问控制、待审批请求和临时放行 | [白名单管理](#白名单管理) |
| `system-proxy` | 启用、禁用、查看操作系统代理 | [系统代理管理](#系统代理管理) |
| `cli-proxy` | 向 shell profile 安装或移除 CLI 代理与 CA 环境变量 | [CLI 代理与 CA 环境](#cli-代理与-ca-环境) |
| `value` | 管理 `{VALUE_NAME}` 规则变量 | [Values 管理](#values-管理) |
| `script` | 管理请求、响应、decode 脚本 | [Scripts 管理](#scripts-管理) |
| `upgrade` / `update` / `version-check` | 检查新版本、升级二进制；`update` 是 `upgrade` 的别名 | [升级与版本检查](#升级与版本检查upgrade--update--version-check) |
| `app` | 安装、升级或卸载桌面端 App（`install` / `upgrade` / `uninstall`） | [桌面版安装与构建](./desktop.md) |
| `config` | 查看和修改运行时配置、连接、缓存、性能状态 | [配置项管理](#配置项管理) |
| `admin` | 管理 Admin 远程访问、密码、会话、审计日志 | [管理端远程访问与鉴权](#管理端远程访问与鉴权admin) |
| `client` | 通过目标 IP、端口或域名直连远端 Admin API | [Client 远程管理使用手册](./client-admin.md) |
| `capture` | 等待下一条匹配条件的流量记录，适合浏览器/桌面应用联调和 Agent 采证 | [等待捕获](#等待捕获capture-wait) |
| `traffic` / `search` | 查看、获取、搜索、导出、重放、诊断和清除流量记录 | [流量查看与搜索](#流量查看与搜索) |
| `install-skill` | 安装 Bifrost Agent Skill 文档到 AI coding tools | [安装 Skill](#安装-skillinstall-skill) |
| `completions` | 生成 shell 补全脚本 | [Shell 补全](#shell-补全completions) |
| `metrics` | 查看实时指标和历史指标 | [指标](#指标metrics) |
| `sync` | 登录、退出、触发、配置远端同步服务 | [同步](#同步sync) |
| `import` / `export` | 导入导出 `.bifrost` 规则、values、scripts 包 | [导入/导出](#导入导出import--export) |
| `setting` | 管理本机 Shell Access policy/profile 与本机 remote-invoke grant | [本机 remote-invoke 设置](#本机-remote-invoke-设置setting) |
| `remote` | 通过 relay 操作远端 Bifrost：连接、流量、文件、shell、keep-awake | [远程调用](#远程调用remote) |
| `keep-awake` | 管理本机 macOS 防睡眠 | [macOS 防睡眠](#macos-防睡眠keep-awake) |
| `im` | 管理 IM Gateway provider、target、route、schedule、消息历史 | [IM Gateway](#im-gatewayim) |
| `agent` | 管理本地 Agent 会话与运行器能力 | `bifrost agent --help` |

## 设备管理

在运行 Bifrost 的网关上执行命令。使用非默认管理端口时，在 `device` 前加 `--port 端口号`。管理页面位于「策略中心 → 设备与账号」。启用私网和对应的协议监听后，点击「新建账号」，勾选「同时分配 WireGuard 私网身份」，保存后核对服务器地址，扫码或下载一份 `.bpf`。在私网管理中按设备授予访问权限。

以下示例假设两种代理都能通过 UDP 访问网关回环地址上的 WireGuard 监听。请将域名替换成客户端可达的地址。若客户端能直接访问 WireGuard 端口，省略 `--via-proxy`。

```bash
bifrost device add phone --protocol hysteria2 --private --via-proxy --host vpn.example.com --export phone.bpf
bifrost device add studio --protocol tuic --private --via-proxy --listen-tcp 7455,8080
bifrost device export studio --host vpn.example.com -o studio.bpf
bifrost device allow phone studio --tcp 7455,8080
bifrost device list
bifrost device show studio
bifrost device acl list
bifrost device revoke phone studio --tcp 8080
```

- 使用唯一的设备名或 UUID。默认协议为 Hysteria 2。加 `--private` 自动分配私网 IP，首次分配也可用 `--ip` 指定池内的空闲地址。已有独立代理账号可用 `device update 名称 --private` 增加新身份。
- `device update studio --name desk --listen-tcp 7455 --listen-udp none` 替换接收端口。用 `--direct` 切回 WireGuard 直连。客户端需重新导出并导入。sing-box 用户态配置的接收端口留空时不转发入站连接。原生客户端的接收策略见下文。
- 两台可信设备在网关上执行 `bifrost device allow laptop studio --full` 即可完全互通，顺序不限。用 `bifrost device revoke laptop studio --full` 取消这项授权。该开关不能与端口参数混用，保留其他单独配置的端口规则。若可信组也授予完全互通，请先修改组策略。
- `allow` 和 `revoke` 按来源、目标和 TCP/UDP 端口热更新网关规则。`revoke` 省略端口时删除该方向所有单独授权。若互通组仍授权相同端口，先调整组策略。修改本机接收端口不会撤销网关授权。
- `disable`、`enable`、`rotate`、`delete` 后接设备名或 UUID。轮换会使旧配置失效，删除会清理配对身份及其关联授权。文件含密钥，请私下交付。命令不会覆盖已有文件。创建成功但导出失败时，按返回的 UUID 重试导出。

### 私网服务发现

在启用私网策略的单机网关上，用「设备 → 服务发现」查看设备在线状态、服务和获准访问的来源。以下示例沿用上面的设备。

```bash
bifrost device advertise studio http:tcp:8080 sill:tcp:7455
bifrost device services
bifrost device advertise studio --clear
```

第一条命令替换该设备的自动登记列表，最多 8 项。设备的 WireGuard 会话在线时，网关向具备对应协议和端口权限的设备提供记录。登记不会开放端口，也不检测应用是否正常。用户态设备需先配置接收端口。第二条命令显示管理端可见的在线记录，最后一条命令清空自动登记。要继续测试，请保留登记并确认已授权对应端口。

在已接入私网的 Mac 上运行 `bifrost device bonjour http`。另开终端执行 `dns-sd -lo -B _http._tcp local.`。每个进程镜像一种服务，默认 TCP，可用 `--transport udp`。仅在当前 Mac 发布，不向局域网广播。需要经同一 utun 接口访问私网 DNS 和服务。按 Ctrl+C 停止。应用需支持对应的 Bonjour 服务类型。

默认导出用户态配置。独立运行且有权限创建系统网卡的 sing-box 客户端可选用 `bifrost device add laptop --private --via-proxy --system-interface --host vpn.example.com --export laptop.bpf`。使用前先配置主机防火墙和应用认证。系统网卡与本地回环转发端口互斥。用 `bifrost device update laptop --userspace` 切回，按需指定接收端口。每次切换都要重新导出并导入。SFM 和 iOS 客户端请保留默认模式。

## 原生私网客户端

在 macOS、Windows 或 Linux 上使用 Bifrost 连接私网，无需运行 sing-box。默认私网配置只接管 `10.77.0.0/24`，不修改默认路由、系统代理和系统 DNS。网关端继续使用 `start --vpn`。

WireGuard 客户端也可在独立网卡上使用网段外的 RFC 1918 地址，例如 `10.88.0.3/32`。末段限 2 至 254，不能与已有接口的地址或直连网段冲突。默认首个 Peer 使用 `allowed_ips` 为 `["10.77.0.0/24"]`。对端须单独授权该客户端地址并配置回程。不会自动更改 SG 的地址分配或授权。这种用法不能与显式 TUN 入站共用网卡。

- 私网模式允许再添加最多 15 个独立公钥的直连 Peer，共计最多 128 个额外 RFC 1918 IPv4 前缀。排除管理子网和本机地址，重叠前缀按最长匹配。附加网段仅允许本机发起的会话回包。
- 如果首个 Peer 的 `allowed_ips` 是 `["0.0.0.0/0"]`，请明确执行 `bifrost vpn connect laptop --mode global`。IPv4 由 WireGuard 转发，原有更具体路由仍生效，IPv6 保持原状。扩展 Peer 和全局 WireGuard 均不支持 detour 或托管同步。
- TUN 的 `stack: "system"` 使用系统 TCP 和原生 UDP 转发，要求仅配置 IPv4 并保留可用的第二个地址。Windows 使用系统 PowerShell 为本程序、网卡、地址对和临时 TCP 端口建立会话防火墙规则。退出后删除。单个 `auto_route` 网卡可启用 `strict_route`，缺失 IPv6 时添加两条 IPv6 半网路由并丢弃所捕获的 IPv6 包。Windows 同时阻断其他接口的 53 端口连接。
- Trojan、HY2、TUIC 支持 `tls.ech.enabled`。可内嵌 PEM 格式的 `config`，或在启动时通过系统 DNS 查询 HTTPS 记录。缺失配置或握手被拒时连接失败。证书校验保持启用，拒绝 `insecure: true` 和 `utls` 配置。

1. 确认网关已启用私网，客户端能直接访问其 WireGuard UDP 端口。在网关上执行 `bifrost device add laptop --private --system-interface --host vpn.example.com --export laptop.bpf`，替换为可达的网关地址。每台设备使用独立身份。请通过安全渠道传输配置。经代理转发的 `--via-proxy` 配置和全局路由配置无法导入。
2. 在客户端使用同一系统账号、权限和数据目录执行以下命令。macOS 需要创建 utun 的权限。Linux 需要 TUN 设备和 CAP_NET_ADMIN。Windows 需以管理员身份运行，将[官方 Wintun](https://www.wintun.net/) 中与架构匹配的已签名 `wintun.dll` 放在受保护的 `bifrost.exe` 同目录。
3. `check` 只读校验。导入会在数据目录的 `vpn` 子目录保存一份私有副本，不覆盖同名文件。更新时使用新名称。不要把密钥、配置或管理链接发给别人。连接前先停用相同身份的其他客户端，包括使用该身份的 SFM。`probe` 会真实握手并查询私网 DNS，可能迁移原会话，但不创建网卡。

```bash
bifrost vpn check laptop.bpf
bifrost vpn import laptop.bpf --name laptop
bifrost vpn probe laptop --resolve studio
bifrost vpn connect laptop --mode private
```

使用仅含本机代理入站的配置时，运行 `bifrost vpn connect local --mode profile`，其中 `local` 是导入名称。HTTP、SOCKS5 和 mixed 必须显式指定回环地址和端口，最多 16 个。可以按入站标签分流，用 `users` 配置 HTTP Basic 或 SOCKS5 用户名和密码。未配置用户时，其他本机进程也能使用这些端口。没有 TUN 入站时不创建网卡或更改系统路由。托管 WireGuard 使用单独配置。

原生客户端可在回环 `socks` 或 `mixed` 入站中加 `"bifrost_hysteria2_fast_open": true`。默认关闭。仅当 SOCKS5 CONNECT 选中单跳 Hysteria2 时生效。网关认证通过后，客户端提前向本机应用报告 SOCKS 成功，把应用首包与目标地址一起发出，通常可省一次往返。此时 SOCKS 成功只代表本机接受请求，目标拒绝或超时会直接断开。需要准确判断远端连接结果时请保留默认值。此字段是 Bifrost 扩展，给 sing-box 使用的配置应省略它。

路由规则可按 `process_name` 匹配本机可执行文件名，例如 `"process_name": ["curl"]`。Windows 使用含 .exe 的文件名。TCP 按连接、UDP 按本地套接字、SOCKS5 UDP 按控制连接识别。找不到唯一归属进程时拒绝连接，请检查进程查看权限。此类配置用实际连接验证，离线预览没有来源进程。进程名不能替代认证。

在 profile 或公网会话中，可设置 `"experimental":{"clash_api":{"external_controller":"127.0.0.1:9090","secret":"替换为随机口令"}}`。控制器默认关闭，只接受回环 IP。请求带 `Authorization: Bearer <口令>`，Host 必须与监听地址一致。省略口令后本机进程可读取连接信息，不能切换或测速。支持 GET `/version`、`/connections`、`/traffic`（逐行 JSON）、`/proxies` 和 `/proxies/{组名}`。用 PUT `/proxies/{组名}` 提交 `{"name":"成员标签"}` 切换，用 GET `/proxies/{节点}/delay?url=...&timeout=5000` 测速。名称和 URL 应进行百分号编码。此接口不提供浏览器面板、WebSocket 或配置写入。

HY2、TUIC 和 Trojan 可以在 TLS 中用 `certificate_public_key_sha256` 固定叶证书的公钥。值为一个 Base64 编码的 SHA-256 SPKI 摘要或最多 32 个摘要的数组，仍需通过证书链和主机名校验。Trojan 的 `transport` 支持 `{"type":"ws","path":"/relay"}` 和可选的 `headers.Host`。仅接受二进制 WebSocket 数据。

原生客户端还支持以下出站选项。

- Hysteria 2 可配置 `"obfs":{"type":"salamander","password":"替换为服务端混淆口令"}`。使用 `"server_ports":["443:450"],"hop_interval":"30s"` 时省略 `server_port`，所有 UDP 端口须转发到同一服务。默认间隔 30 秒，最短 5 秒。跳端口需要直连 UDP，不能放在固定目标的 detour 后面。
- TUIC 可设置 `"zero_rtt_handshake":true`。首次使用正常握手，服务端允许时复用会话票据，只在早期发送心跳。业务流量和身份认证等待握手和公钥检查完成。
- Trojan 可配置 `"multiplex":{"enabled":true}`，服务端要启用对应的多路复用。当前支持默认的 H2Mux，无填充，TCP 与 UDP 共用载体。
- Shadowsocks 支持 `"plugin":"obfs-local","plugin_opts":"obfs=http;obfs-host=example.org"`，可省略 `obfs-host`。内置 HTTP 封装只用于 TCP，UDP 仍由 Shadowsocks 直接处理。不会运行外部插件。

自定义远端二进制规则集通过已认证的网关下载，要求 HTTPS 443、可信证书且无重定向。支持 SRS v1/v2 中域名、后缀、关键词、正则及目标 IP 范围的并集。格式错误或含未支持的条件时，刷新失败并保留当前规则。

在同一用户、同一数据目录下通过 `bifrost vpn connect` 前台连接后，可以在「工具箱 → VPN 客户端」查看状态、刷新规则、重连或断开。`bifrost vpn state` 以 `foreground: true` 标记此会话。前台连接不采用管理器上次保存的选择，切换配置前请先断开。

连接命令在前台运行，网关失联后会重试。另开终端执行以下命令。用 `ifconfig`、`ipconfig` 或 `ip addr` 检查本机私网地址。按 Ctrl+C 或使用 `disconnect` 释放网卡。

```bash
bifrost vpn status
bifrost vpn peers
bifrost vpn services
bifrost vpn dashboard
bifrost vpn reconnect
bifrost vpn disconnect
```

- `dashboard` 打印当前会话的本机管理链接，在浏览器中打开即可查看状态、重连或断开。链接包含临时授权，重新加载页面后请重新打开完整链接。
- `peers` 只列出此客户端通过私网 DNS、服务记录或最近入站通信观察到的设备。默认查询 HTTP、HTTPS、Sill、SSH。可用 `--service sill:tcp,http:tcp` 指定最多八种类型。每种类型最多返回四条获授权记录。用 `--resolve studio` 查询设备名。客户端在隧道内解析这些记录，其他应用可直接访问返回的私网 IP 和端口。
- **完全互通**。在单网关管理端打开「私有网络」，为两台设备选择「完全互通」，或在可信设备组开启「组内双向互访」并选择「完全互通」，再应用策略。也可以使用上文的 `--full`。请只对可信设备启用。所有成员都能主动访问彼此现在和以后开放的 TCP、UDP 端口，并可互相 Ping。
- 两端使用新版原生客户端，分别运行 `bifrost vpn connect laptop` 和 `bifrost vpn connect studio`。等待私网目录刷新后，通过 `bifrost vpn status` 的 `full_access` 或面板确认互通设备。无需为新端口修改网关或重启客户端。主机防火墙、服务监听地址和应用认证仍然生效。需要在 `services` 中展示的服务仍需发布。
- **指定端口**。默认拒绝未获授权的流量。单向端口规则仍要求接收端指定本机端口。例如网关执行 `bifrost device allow laptop studio --tcp 7455,8080`，接收端执行 `bifrost vpn connect studio --listen-tcp 7455,8080`。UDP 使用 `--udp` 和 `--listen-udp`。显式指定端口也会限制完全互通设备的入站访问，并关闭入站 Ping。使用 `--outbound-only` 可拒绝所有主动入站。
- 旧网关无法下发完全互通授权。旧客户端及 sing-box 仍按原有接收配置工作。仅支持 IPv4 Echo 请求和匹配的应答，不转发广播或组播。仅监听回环的服务无法直接访问。
- 如需自动启动，可将已验证的前台连接命令交给 macOS 的 launchd、Windows 任务计划程序或 Linux 的 systemd。使用受保护的可执行文件及同一服务账号和数据目录，避免重复启动。Bifrost 不会自动安装启动项。

### 在线刷新规则与切换节点

在工具箱的 VPN 客户端中打开当前会话，点击「立即刷新」。也可以在另一个终端操作。先用 `status` 确认当前索引，以下数字仅作示例。

```bash
bifrost vpn rules status
bifrost vpn rules refresh
bifrost vpn rules rule 0 false
bifrost vpn rules rule 0 true
bifrost vpn rules node 1 false
bifrost vpn rules node 1 true
bifrost vpn rules select 2 1
bifrost vpn rules test
```

`refresh` 提交刷新请求。查看 `status` 中的 `pending`、`loading`、`failed` 和 `applied` 确认结果。首次连接加载一次，之后每 900 秒刷新。重连、启停规则或协议节点、切换出口也会触发刷新。停用订阅所需的节点可能导致刷新失败，此时保留上一次完整规则。仅导入文件或打开页面不会下载订阅。

`rule` 和 `node` 的开关只影响这次会话。停用规则会改变后续选路，停用节点还会中断经过它的连接。拒绝规则和私网入站权限不能通过这些命令关闭。纯私网模式没有公网规则刷新面板。`select` 的两个参数分别是选择组和成员的出站索引。`test` 会立即对自动组测速。要经 A 转发到 B，在 B 出站设置 `"detour": "A"` 并将流量路由到 B。

## 全局参数

```txt
bifrost [OPTIONS] [COMMAND]
```

| 参数 | 说明 | 默认值 |
| --- | --- | --- |
| `-p, --port <PORT>` | HTTP 代理端口 | `9900` |
| `-H, --host <HOST>` | 监听地址 | `0.0.0.0` |
| `--socks5-port <PORT>` | SOCKS5 端口 | 无 |
| `-l, --log-level <LEVEL>` | 日志级别 | `info` |
| `--log-output <TARGETS>` | 日志输出目标：`file` / `console` / `console,file`；默认写文件，显式 `console` 会额外输出到终端且仍保留文件日志 | `file` |
| `--log-dir <DIR>` | 日志目录（默认：`<data_dir>/logs`） | 无 |
| `--log-retention-days <DAYS>` | 日志保留天数 | `7` |
| `-h, --help` | 显示帮助 | - |
| `-v, -V, --version` | 显示版本号 | - |

## 环境变量

这些变量会影响 CLI 或运行时行为。仅用于测试、构建或内部诊断的变量不应作为日常用户接口依赖。

| 变量 | 作用范围 | 说明 |
| --- | --- | --- |
| `BIFROST_DATA_DIR` | CLI 与服务运行时 | 覆盖数据目录。规则、values、scripts、证书、配置、日志和流量数据库都会写入该目录。日常使用优先复用默认数据目录和多端口隔离；自动化测试、并发实验或破坏性配置验证才建议设置临时目录。 |
| `RUST_LOG` | 日志 | 覆盖 `-l/--log-level`，支持模块过滤，例如 `RUST_LOG=bifrost_proxy=debug,info bifrost start`。 |
| `NO_COLOR` | CLI 输出 | 存在时禁用彩色输出，适合日志采集、CI、Agent 解析。 |
| `FORCE_COLOR` | CLI 输出 | 存在时强制彩色输出，优先级高于终端自动检测。 |
| `HTTP_PROXY` / `HTTPS_PROXY` / `ALL_PROXY` | CLI 发起的外部 HTTP 请求 | 影响升级检查、同步、远程 relay 等需要访问网络的 CLI 请求；也可能由 `--cli-proxy` 写入 shell rc 文件。 |
| `NO_PROXY` | CLI 发起的外部 HTTP 请求 | 配合代理环境变量使用，声明不走代理的 host 或域名后缀。 |
| `BIFROST_REMOTE_SSH_KEY` | `remote conn up --ssh-key` | 固定的 Remote Invoke SSH key 环境变量；当 `--ssh-key` 不带路径时读取该变量内容。 |
| `BIFROST_FORCE_UPDATE_CHECK` | 版本检查 | 强制执行更新检查；主要用于调试或测试更新提示。 |
| `BIFROST_INSTALL_SKILL_SOURCE` | `install-skill` | 选择 skill 安装源；正常用户通常无需设置。 |
| `BIFROST_INSTALL_SKILL_DIR` | `install-skill` | 未显式传 `--dir` / `--cwd` 时覆盖全局 skill 安装目录；主要用于升级/E2E 测试隔离，避免写入真实 AI tool 目录。 |
| `BIFROST_AGENT_HOME` | Agent 运行时 | Agent 配置和记忆目录的兼容覆盖项；默认优先使用 `$BIFROST_DATA_DIR/agent/`。 |
| `BIFROST_AGENT_MODEL` / `BIFROST_AGENT_PROVIDER` | Agent 运行时 | 覆盖 Agent 默认模型和 provider。只影响 Agent 能力，不影响代理核心规则。 |
| `BIFROST_AGENT_WORK_DIR` | Agent 运行时 | 覆盖 Agent 默认工作目录。 |

容易混淆的边界：

- `--system-proxy` 修改操作系统代理配置；`cli-proxy enable/disable` 持久管理 shell profile 中的代理和 CA 环境变量；`start --cli-proxy` 是兼容旧路径；`HTTP_PROXY` / `HTTPS_PROXY` 是当前进程继承到的环境变量。
- `BIFROST_DATA_DIR` 不只是配置目录，也决定当前 CLI 连接的 rules、values、scripts、certs、traffic DB 等状态来源。
- `RUST_LOG` 优先级高于命令行 `-l/--log-level`。如果你设置了 `RUST_LOG`，再改 `--log-level` 可能看起来“不生效”。

## 规则变量速查

Bifrost 规则里有两类常见变量，含义不同：

| 写法 | 来源 | 用途 |
| --- | --- | --- |
| `{NAME}` | 规则文件内嵌值，或少量确实需要全局共享的大型 Values | 在规则解析前展开。默认优先写内联 value 或规则文件内嵌值；特别大的 body/header/PAC 或跨很多规则复用时才放全局 Values |
| `${name}` / `${name.property}` | 当前请求/响应上下文或环境变量 | 在请求处理时展开，适合引用 URL、headers、cookies、query、状态码 |
| `$1` / `$2` | regex 或 wildcard 捕获组 | 在 pattern 命中后引用捕获结果 |
| `$${name}` | 转义 | 输出字面量 `${name}`，不展开 |

常用模板变量：

| 变量 | 含义 |
| --- | --- |
| `${url}` / `${host}` / `${hostname}` / `${port}` | 当前请求 URL、host、hostname、端口 |
| `${path}` / `${pathname}` / `${search}` / `${query}` / `${query.name}` | 路径、查询字符串、指定 query 参数 |
| `${method}` / `${statusCode}` / `${status}` | 请求方法、响应状态码 |
| `${reqHeaders.name}` / `${reqH.name}` | 请求头；不带 `.name` 时返回全部请求头文本 |
| `${resHeaders.name}` / `${resH.name}` | 响应头；仅在响应阶段有意义 |
| `${reqCookies.name}` / `${resCookies.name}` | 请求或响应 cookie |
| `${clientIp}` / `${clientPort}` / `${remoteAddress}` / `${remotePort}` | 客户端与远端连接信息 |
| `${realUrl}` / `${realHost}` / `${realPort}` | Bifrost 解析到的真实请求信息 |
| `${now}` / `${random}` / `${randomUUID}` / `${randomInt(n)}` / `${randomInt(a-b)}` | 时间和随机值 |
| `${version}` / `${id}` / `${reqId}` | Bifrost 版本与请求 ID |
| `${env.NAME}` | 读取当前 Bifrost 进程环境变量 `NAME` |

高级模板写法：

```txt
api.example.com reqHeaders://X-Path=${path}
api.example.com reqHeaders://X-Encoded=${{url}}
api.example.com reqHeaders://X-Host=${hostname.replace(example,test)}
api.example.com file://({"literal":"$${host}"})
```

更多变量、URL 编码、replace 语法和数据对象格式见 [操作符说明](./operation.md)。

## 设置客户端进程识别

默认的 `full` 会尝试记录发出请求的进程。想减少建连时的额外查询，可用 `bifrost start --process-attribution policy-only`。选项也接受 `full`。启动参数只影响本次运行。原有环境变量 `BIFROST_PROCESS_ATTRIBUTION=policy-only` 或 `full` 仍可使用，修改后需重启进程。

要修改长期默认值，请对正在运行的实例依次尝试以下命令。使用自定义端口时，在 `config` 前加 `--port <端口>`。

```bash
bifrost config get traffic.process-attribution
bifrost config set traffic.process-attribution policy-only
bifrost config show --section traffic --json
bifrost config set traffic.process-attribution full
bifrost config reset traffic.process-attribution --yes
```

`get` 读取保存的默认值，`set` 和 `reset` 写入本地配置，重启后保留。`reset` 恢复出厂值 `full`。在 WebUI 打开 **设置 → 性能 → 默认记录客户端进程**，开关对应同一默认值。下方的「当前生效」同时显示实际模式和来源。在 CLI 的 `show` 输出中，对照 `traffic` 下的三个字段即可排查。

| 字段 | 含义 |
| --- | --- |
| `process_attribution` | CLI 和 WebUI 共同保存的默认值 |
| `process_attribution_effective` | 新请求实际使用的 `full` 或 `policy-only` |
| `process_attribution_source` | 从高到低依次为规则 `rule`、启动参数 `startup`、环境变量 `environment`、默认设置 `settings` |

在 **规则** 中启用的规则文件里单独写一行 `enable://processInfo` 或 `disable://processInfo` 并保存即可[全局覆盖进程识别](./rules/routing.md)。规则和设置均可热更新。上层覆盖生效期间，修改默认值只会保存，移除覆盖后采用下一层的最新值。不支持进程查询的平台显示 `unsupported`，实际为 `policy-only`。

`policy-only` 跳过可选查询与后台回填。应用名称、PID、路径和脚本中的 `clientApp` 可能为空。依赖这些字段的脚本请使用 `full`。CONNECT 与 SOCKS5 仍会执行 TLS 应用策略需要的查询，包括默认浏览器列表。macOS 会核验近期进程与实时连接的对应关系。此设置与控制流量采集的 `--super-performance-mode` 相互独立。

## 超级性能模式与实时流量

运行 `bifrost start --super-performance-mode`，或打开 **设置 → 性能 → 超级性能模式**。开关会保存。要恢复新请求的完整采集，在同一位置关闭即可。

**Network** 在内存中保留最近的请求列表、请求头和响应头、耗时、流量大小、命中规则和错误。跳过仅用于查看内容的解码，不缓存正文和帧内容，这些记录不写入流量数据库。转发和改写规则照常执行。原有磁盘历史仍可查看。清空流量、到期、超过条数或约 32 MiB 的元数据预算，以及重启都会移除相应内存记录。请求头和响应头可能含有敏感信息。

开启后，新建的未解密 VPN 转发也会出现在 **Network**。每条 TCP 连接一行，UDP 按会话中的转发目标分行，同一目标的多个数据包累加。用工具栏的 **TCP** 或 **UDP** 缩小范围，再点 **添加筛选条件**，组合客户端 IP、账号、设备、主机、上行字节和下行字节。两个字节条件支持 ≥、=、≤，按原始字节数比较。例如选择 **UDP**，再添加“设备包含 phone”和“下行字节 ≥ 1024”。条件之间取交集。

列表显示本跳的入口 IP、连接建立时的账号与设备、可用的目标域名或 IP，以及连接状态和双向累计量。WireGuard 的入口 IP 为对端地址，悬停还可查看隧道内源地址。未绑定的设备显示“未绑定”。同一 UDP 转发端点复用时仅保留首次识别的目标名。未解密时无法看到网页路径或 HTTP 状态。切换模式只影响新流，清空后旧流不会重建列表记录。

两种模式都可打开 **设置 → 观测 → 流量分析**，按账号、设备、目标网站或 IP、客户端 IP 查看请求数、转发流数、上行和下行字节数及最近 3 秒平均速度。使用同一数据目录重启后保留累计值，速度重新采样。清空全部流量会重置统计，单独删除记录不会扣减。自动化可读取 `GET /_bifrost/api/metrics/usage`，速率字段的单位为字节/秒。

流量分析默认按设备展示，点击列头可按用量或速度排序。曲线只展示本页最近 60 秒内收到的样本。刷新失败会提示并保留上次快照，权限被拒绝时隐藏数据。点击名称或“查看连接”可带着临时条件打开 Network，和已有筛选叠加。使用“返回流量分析”恢复分组、排序和搜索。临时条件仅在当前页面会话有效，刷新 Network 或复制地址后需重新选择。过期或仅计入用量的流量没有可追溯的记录。

**协议与应用** 集中对比各协议的请求数、活跃连接和收发量，也可查看应用和代理主机统计。**运行状况** 显示代理请求与峰值、保留记录、规则和 CPU、内存趋势。运行状况和流量分析共用累计用量与网速。`GET /_bifrost/api/metrics` 的 `total_requests` 统计请求，`total_flows` 单列转发流。`bytes_sent` 与 `bytes_received` 分别表示客户端上传与下载，不包含整机网卡的其他流量。协议明细、QPS 和峰值按本次运行统计。

两种模式都在数据目录的 `usage-v1.json` 保存累计计数和分组名称，包括账号、设备名、目标主机与来源 IP。请保护这个文件。超级性能模式的流量采集只保存这些统计，不保存逐条连接、请求头、正文或帧。后台每 5 秒检查变化，正常停止时再写入。强制结束可能丢失最后一次成功写入之后的增量。首次升级从零开始，旧记录不会反向计入。每个实例须使用独立目录。若统计文件损坏或被占用，服务会记录错误并仅在内存计数，原文件保持不变。

设备名优先取自策略中心签发的设备账号，其次取自已发布的账号绑定。仅凭共享 IP 无法区分设备。转发流包含 SOCKS5 隧道、未解密的 CONNECT 和 VPN 转发，按 TCP 连接和 UDP 目标计数，仅有目标 IP 时就显示 IP。统计的是当前一跳转发的数据，跨节点相加会重复计算。每个维度最多保留 4,096 个名称，超出的归入“其他”。

## `start` 命令

启动前可通过 `BIFROST_HTTPS_LISTEN`、`BIFROST_SS_LISTEN` 和 `BIFROST_TROJAN_LISTEN` 分别启用独立的 HTTPS 代理、Shadowsocks 和 Trojan 监听端口。请同时配置相应的认证信息，详见[路由与转发规则](./rules/routing.md)。

常见示例：

```bash
bifrost start -d
bifrost start
bifrost restart
bifrost -p 9000 start
bifrost -p 9000 --socks5-port 1080 start
bifrost start --no-intercept
bifrost start --intercept-exclude "*.example.com,internal.corp.com"
bifrost start --intercept-include "*.api.local"
bifrost start --app-intercept-include "*Chrome,*curl"
bifrost start --app-intercept-exclude "*PinnedApp"
bifrost start --rules "example.com host://127.0.0.1:3000"
bifrost start --rules-file ./my-rules.txt
bifrost start --access-mode whitelist --whitelist "192.168.1.100,10.0.0.0/8"
bifrost start --allow-lan
bifrost start -H 127.0.0.1 -p 9900 --access-mode local_only --no-system-proxy
bifrost start --system-proxy
bifrost start --disable-badge-injection
bifrost start --enable-badge-injection
```

`bifrost start -d` 是普通用户推荐的后台启动方式；`bifrost start` 适合需要查看实时日志的前台模式。`bifrost start` 默认会启用系统代理，最快让浏览器和桌面应用流量进入 Bifrost。TLS 抓包不是默认建议，应按需通过规则级 `tlsIntercept://`、`--intercept-include` 或 `--app-intercept-include` 收窄到目标域名/应用；遇到 SSL pinning 应用时，用 `tlsPassthrough://`、`--intercept-exclude` 或 `--app-intercept-exclude` 排除。需要 TLS 抓包时，服务启动流程会自动生成并安装 Bifrost CA；`ca generate` / `ca install` 主要用于手动修复或诊断证书状态。默认访问控制模式为 `interactive`：本机 loopback 直接允许，非本机地址需要管理端审批、白名单或显式 `--allow-lan` / `--access-mode` 放行。`--no-system-proxy`、`--unsafe-ssl` 和 `--skip-cert-check` 是测试/诊断选项，不应作为普通启动路径。

当检测到已有 Bifrost 进程在运行时，`bifrost start` 会在终端提示是否重启：输入 `y/yes` 将停止旧进程并重新启动；输入 `n/no` 将取消本次启动。

如果需要在脚本/CI 中跳过交互，可以使用 `-y/--yes` 自动确认重启。

参数摘要：

| 参数 | 说明 |
| --- | --- |
| `-d, --daemon` | 守护进程模式 |
| `--skip-cert-check` | 跳过 CA 证书安装检查，仅用于你明确知道证书状态且需要继续测试的场景；普通启动会自动处理 CA |
| `--access-mode <MODE>` | `local_only` / `whitelist` / `interactive` / `allow_all` |
| `--whitelist <IPS>` | 客户端 IP 白名单，支持 CIDR |
| `--allow-lan` | 允许局域网访问 |
| `--proxy-user <USER:PASS>` | 代理认证账号（可重复指定） |
| `--intercept` | 启用全局 TLS 抓包；不要作为默认启动参数，优先使用域名/应用白名单或规则级 `tlsIntercept://` |
| `--no-intercept` | 禁用 TLS 拦截 |
| `--intercept-exclude <DOMAINS>` | TLS 拦截排除域名 |
| `--intercept-include <DOMAINS>` | TLS 拦截域名白名单（低于规则、高于应用和客户端 IP；全局关闭时仍生效） |
| `--app-intercept-exclude <APPS>` | TLS 拦截排除应用（进程名通配） |
| `--app-intercept-include <APPS>` | TLS 拦截应用白名单（低于规则和域名、高于客户端 IP） |
| `--unsafe-ssl` | 跳过上游证书校验，仅用于证书异常诊断或隔离测试；普通 HTTPS 调试应让启动流程自动处理 CA 并保持证书校验 |
| `--enable-badge-injection` | 强制启用 HTML 页面注入 Bifrost 小圆点（会持久化到配置） |
| `--disable-badge-injection` | 禁用 HTML 页面注入 Bifrost 小圆点（会持久化到配置） |
| `--no-disconnect-on-config-change` | TLS 配置变更时不自动断开受影响连接 |
| `--rules <RULE>` | 直接传入规则，可多次指定 |
| `--rules-file <PATH>` | 从文件加载规则 |
| `--system-proxy` | 启动后自动设置系统代理 |
| `--proxy-bypass <LIST>` | 系统代理绕过列表 |
| `--cli-proxy` | 运行期间写入命令行代理环境变量 |
| `--cli-proxy-no-proxy <LIST>` | 命令行代理 no-proxy 列表 |
| `-y, --yes` | 自动确认交互提示（如已运行进程的重启确认） |

## 常用命令

### 服务管理

```bash
bifrost status
bifrost status --tui
bifrost stop
bifrost restart
bifrost restart --port 9900 --host 127.0.0.1 --log-level debug
bifrost restart --force
```

`restart` 会停止当前代理并启动一个新的后台 daemon，常用于 `bifrost upgrade` 后让运行中的服务切到新二进制。该命令会把新进程与当前终端管道解耦，因此也适合通过 `bifrost remote exec` 远程触发。

### 临时端口规则绑定

```bash
bifrost port bind --port 18888 --rule local-dev
bifrost port bind --port 18889 --rule local-dev --group-rule 7152084678483132446/abc
bifrost port bind --port 0 --rule-file ./temp-rule.bifrost
bifrost port bind --port 18890 --rule-text "debug.test status://218 resBody://(debug)"
bifrost port list
bifrost port show 18888
bifrost port active 18888
bifrost port update 18888 --rule another-local-rule
bifrost port update 18888 --rule-file ./updated-temp-rule.bifrost
bifrost port destroy 18888
```

`port` 命令需要主代理正在运行。临时端口与主端口共享同一个 `BIFROST_DATA_DIR` 中的规则、values、scripts、证书、流量记录等数据；端口绑定只保存“这个端口选择哪些规则集”。临时端口 resolver 会先加载全局默认规则 `Default`，再加载 `port bind` / `port update` 显式绑定的本地规则或 Group 规则；它不继承主端口的其它 enabled 普通规则。

`--rule` 引用本地规则名；`--group-rule` 使用 `<group_id>/<rule_name>` 格式；`--rule-file` 直接绑定规则文件；`--rule-text` 直接绑定规则原文。不要把 `Default` 作为 `--rule` 显式绑定，它会自动应用到所有临时端口，`default`/`DEFAULT` 等大小写变体也会被拒绝。销毁临时端口只关闭该端口监听，不删除共享规则数据，也不影响主端口。

临时端口绑定状态只在当前运行进程内存里生效，不写入持久配置。Bifrost 重启后临时端口会被重置，不会自动重新监听，也不会恢复之前的规则绑定；需要时请重新执行 `bifrost port bind ...`。

Traffic 记录会带监听端口信息，即使请求没有命中任何规则也会记录来源端口：`traffic list` 的表格包含 `PORT` 列，JSON compact 字段为 `lp`，`traffic get` 详情字段为 `listener_port`。这用于区分同一数据目录内主端口和临时端口产生的流量。

多端口推荐工作流：

1. 先确认主代理已运行；默认用 `bifrost start`。如需 HTTPS 明文调试，优先在任务规则里使用 `tlsIntercept://`，或用 `--intercept-include` / `--app-intercept-include` 只放行目标域名/应用。
2. 保持主端口继续承载默认启用规则。
3. 如需所有端口共享兜底规则，编辑全局 `Default`；它会自动排在每个端口 active rules 的最前面。
4. 为临时调试场景按需再开多个端口：
   - `bifrost port bind --port 18888 --rule local-dev`
   - `bifrost port bind --port 18889 --group-rule 7152084678483132446/abc`
   - `bifrost port bind --port 0 --rule-file ./temp-debug.bifrost`
   - `bifrost port bind --port 18890 --rule-text "debug.test status://218 resBody://(debug)"`
5. 用 `bifrost port list` 查看当前所有临时端口；用 `bifrost port show <port>` 看绑定元信息；用 `bifrost port active <port>` 看这个端口当前真正生效的规则视图。
6. 当一个临时端口需要切换到另一组规则时，使用 `bifrost port update <port> ...` 传入新的完整规则引用集合。
7. 调试结束后执行 `bifrost port destroy <port>` 回收对应监听端口。

同一个 Bifrost 服务可以同时服务多个应用或开发任务。推荐做法是共享一个常驻主服务，让系统代理、CA、Web UI 和 traffic 存储保持统一；每个应用、任务或 Agent 分配一个独立入口端口，并只在该端口绑定对应规则：

```bash
bifrost port bind --port 18881 --rule-text "app-a.example.com tlsIntercept:// host://127.0.0.1:3001"
bifrost port bind --port 18882 --rule-text "app-b.example.com tlsIntercept:// host://127.0.0.1:3002"
bifrost traffic list --listener-port 18881 --limit 50
bifrost traffic list --listener-port 18882 --limit 50
```

给 Agent 排查或生成 skill 时，应在指令中明确入口端口，例如“只分析 `listener_port=18882` 的流量”。这能避免多个应用共享同一个 traffic 数据库时，把其他任务的请求混入协议理解。

规则来源选择建议：

| 方式 | 适用场景 | 示例 |
| --- | --- | --- |
| `--rule` | 复用已有本地规则 | `bifrost port bind --port 18888 --rule local-dev` |
| `--group-rule` | 复用已有 Group 规则 | `bifrost port bind --port 18889 --group-rule 7152084678483132446/abc` |
| `--rule-file` | 一次性加载本地规则文件，不写入共享规则目录 | `bifrost port bind --port 0 --rule-file ./temp-debug.bifrost` |
| `--rule-text` | 临时写一条短规则快速排障 | `bifrost port bind --port 18890 --rule-text "debug.test status://218 resBody://(debug)"` |

帮助文档检查点：

- `bifrost --help` 应能看到 `port` 顶层命令。
- `bifrost port --help` 应解释主端口与临时端口的职责差异。
- `bifrost port bind --help` / `bifrost port update --help` 应解释四类规则来源和 `--port 0` 自动分配行为。

### 流量查看与搜索

```bash
bifrost traffic list
bifrost traffic list --method GET --status-min 400 --limit 100
bifrost traffic list --listener-port 50831 --format json
bifrost traffic list --proxy-port 50831 --format json
bifrost traffic list --client-app Chrome --limit 50
bifrost capture wait --host api.example.com --method POST --path /v1/login --timeout 30s
bifrost capture wait --host api.example.com --timeout 10s --format json
bifrost traffic get <id> --request-body --response-body
bifrost traffic get --ids 1,2,3 --request-body --response-body --format ndjson
bifrost traffic get --ids 1,2,3 --request-body --response-body --max-body 32768
bifrost traffic auth-status <id>
bifrost traffic auth-status <id> --format json
bifrost traffic export <id> --as curl
bifrost traffic export <id> --as fetch
bifrost traffic export <id> --as har -o ./request.har
bifrost traffic replay <id>
bifrost traffic replay <id> --patch '/json/user/name="debug"'
bifrost traffic replay <id> --patch-json '[{"op":"replace","path":"/json/user/name","value":"debug"}]'
bifrost traffic search "keyword"
bifrost traffic search "keyword" --listener-port 50831
bifrost traffic search "keyword" --proxy-port 50831
bifrost search "keyword"
bifrost search "keyword" --method POST --host api.openai.com --path /v1/responses
bifrost search "keyword" --req-header
bifrost search "keyword" --res-body
bifrost search --host api.example.com --req-json '$.user.id=42' --include request-body,response-body --format json
bifrost search --host api.example.com --res-json '$.error.code=invalid_request' --latest 15m --format json
bifrost search "token" --req-header-eq authorization="Bearer ..." --since 2026-01-01T00:00:00Z --until 2026-01-01T01:00:00Z
```

`bifrost search` 与 `bifrost traffic search` 等价，支持关键词搜索、基础过滤器、结构化 JSONPath / Header 等值匹配、时间范围、返回内容 include 与搜索范围控制。

#### 排序、上限与分页

- list/search 默认按请求 `timestamp DESC, sequence DESC`，优先最新请求，不按写入顺序；时间相同按序号稳定排序。list 显式 `--direction forward` 按时间、序号升序。
- list 用 JSON 返回的 `next_cursor` / `prev_cursor` 配合 `--cursor <SEQ>`、`--direction backward|forward` 翻页，保持过滤条件不变。游标是记录序号，服务端据此定位时间边界；游标记录被删除后重新从首屏查询。
- list/search 的 `--limit` 默认 `50`；search 显式 `--max-results` 覆盖 `--limit`，而不是取两者较小值。`--max-scan` 默认 `10000`，独立限制候选扫描量。
- search 的 `has_more` 表示还有候选可扫描，不保证之后还有命中；`searched_range` 只描述已扫描范围。search CLI 没有 `--cursor` 参数，交互模式可续页，非交互时扩大预算或收窄时间窗。
- 无关键词时，仅终端 table 输出默认进入 TUI；过滤查询脚本显式使用 `--format json`。search 支持 `table|compact|json|json-pretty|ndjson`，list 不支持 ndjson，`--no-color` 可禁用彩色输出。
- `traffic get <id>` 默认 json-pretty；`--ids id1,id2,...` 最多 200 条，默认 ndjson，显式 json/json-pretty 返回 JSON 数组。需要正文时加 `--request-body` / `--response-body`，批量 `--max-body` 默认每侧 65536 字节。单条 ID 与 `--ids` 互斥。

```bash
bifrost traffic list --path '/v1/user_name' --limit 10 --format json
bifrost traffic list --cursor <next_cursor> --direction backward --path '/v1/user_name' --limit 10 --format json
bifrost search --path '/v1/user_name' --latest 30m --limit 5 --format json
bifrost search error --limit 20 --max-results 3 --max-scan 500 --format json
bifrost traffic get --ids 12,13 --request-body --response-body --format json-pretty
```

本期不做 Authorization、Cookie、JWT token 等敏感信息脱敏。`traffic get`、`traffic export`、`search --include` 输出均按捕获原文返回；完整脱敏方案会另开需求处理，当前不要把这些输出粘贴到低信任渠道或可复用文档。

基础过滤器：

| 参数 | 说明 |
| --- | --- |
| `--method <METHOD>` | 按 HTTP 方法过滤，如 `GET`、`POST` |
| `--host <TEXT>` | 按 Host 包含匹配过滤 |
| `--url <TEXT>` | 按完整 URL 包含匹配过滤，仅 `traffic list` 支持 |
| `--path <TEXT>` | 按 Path 包含匹配过滤 |
| `--status <FILTER>` | `traffic list` 中为精确状态码，如 `404`；`search` 中为状态段，如 `2xx`、`4xx`、`5xx`、`error` |
| `--status-min <CODE>` / `--status-max <CODE>` | 按状态码上下界过滤，仅 `traffic list` / `remote traffic list` 支持 |
| `--protocol <PROTO>` | `traffic list` 使用小写 `http` / `https` / `ws` / `wss` / `h3`；`search` 使用大写 `HTTP` / `HTTPS` / `WS` / `WSS` |
| `--domain <TEXT>` | 按域名子串过滤，仅 search 支持，不是 glob |
| `--content-type <TYPE>` | 按内容类型过滤，如 `json`、`html`、`form` |
| `--client-ip <IP>` | 按客户端 IP 过滤，仅 `traffic list` 支持 |
| `--client-app <APP>` | 按客户端应用或进程名过滤，仅 traffic list 支持，依赖记录中的进程信息 |
| `--listener-port <PORT>` / `--proxy-port <PORT>` | 按流量入口代理端口过滤；`traffic list` 中的 `--port` 仍表示 Admin API 端口 |
| `--req-json <PATH=VALUE>` / `--res-json <PATH=VALUE>` | 按请求体或响应体 JSONPath 值过滤；适合不用关键词、只按结构字段定位请求 |
| `--req-header-eq <NAME=VALUE>` / `--res-header-eq <NAME=VALUE>` | 按请求头或响应头精确值过滤 |
| `--since <TIME>` / `--until <TIME>` | 搜索时间窗：RFC3339、整数 epoch 毫秒或相对时长 ms/s/m/h/d/w，可带小数；当前时间写 `0s`，不是 `now` |
| `--latest <DURATION>` | 只搜索最近一段时间，例如 `15m`、`1h` |
| `--has-rule-hit <true|false>` | 按是否命中规则过滤，仅 `traffic list` 支持 |
| `--is-websocket <true|false>` / `--is-sse <true|false>` / `--is-tunnel <true|false>` | 按 WebSocket、SSE 或 CONNECT 隧道流量过滤，仅 `traffic list` 支持 |

入口端口过滤用于区分主代理端口、临时代理端口、远端代理端口产生的流量。例如临时端口 `50831` 的请求可以用 `traffic list --listener-port 50831` 或 `traffic search "keyword" --proxy-port 50831` 查询；顶层 `bifrost search` 与 `bifrost traffic search` 的过滤语义一致。

按应用过滤依赖 Bifrost 记录到的客户端进程信息。和 `start --app-intercept-include` 配合使用时，可以把某个浏览器或桌面应用的 HTTPS 明文请求收窄成可交给 Agent 分析的证据集；若记录里没有应用名，请改用 `--host`、`--path`、`--listener-port` 等过滤器。

`--host` / `--path`（以及 list 的 `--url`）按字面子串过滤，`_`、`%`、反斜杠不是通配符。多个过滤条件取 AND；list 布尔参数的 `false` 表示排除对应类型。

JSONPath 支持 `$` 根、`.member`、`[N]`、`[*]`，对象路径可省略 `$.` 前缀；不支持递归下降、切片和过滤表达式。重复条件取 AND，数组通配节点任一匹配即可。值按大小写不敏感的文本等值比较，不是严格 JSON 类型比较；`null` 区别于空字符串，值中可含 `=`。Header 等值过滤的名称和值同样大小写不敏感，`*` 是字面值，不能表达“存在/任意值”。

```bash
bifrost search --req-json '$.user.id=42' --res-json '$.error=null' --format json
bifrost search --res-json '$[0].id=42' --format json
bifrost search --res-json '$=null' --format json
bifrost search --req-json '$.items[*].name=alice' --format json
bifrost search --res-header-eq 'x-cache=HIT' --since 30m --until 5m --format json
```

`--latest` 表示相对时长，不是结果条数；无单位按秒。`--since/--until` 的整数则表示 epoch 毫秒，所以当前时间用 `0s` 而不是 `0`。时间窗在 SQL 候选扫描前生效，不消耗 `--max-scan` 预算。非法 JSONPath、缺失等号、空 header 名、无效时间或未知 include token 会在发请求前报错。

搜索范围与返回内容：

| 参数 | 说明 |
| --- | --- |
| `--url` | 仅搜索 URL / Path |
| `--req-header` | 仅搜索请求头 |
| `--res-header` | 仅搜索响应头 |
| `--req-body` | 仅搜索请求体 |
| `--res-body` | 仅搜索响应体 |
| `--headers` | 同时搜索请求头与响应头 |
| `--body` | 同时搜索请求体与响应体 |
| `--include <FIELDS>` | 在搜索结果里附加指定内容，支持 `request-body`、`response-body`、`request-headers`、`response-headers`，也可用 `req-body`、`res-body`、`req-headers`、`res-headers`、`bodies`、`headers` 等别名 |
| `--max-body <BYTES>` | 限制返回 body 的最大字节数，避免一次输出过大 |

常见组合示例：

```bash
# 在 OpenAI 请求里搜索 Authorization 请求头
bifrost search "Bearer " --method POST --host api.openai.com --req-header

# 搜索某个接口的请求体
bifrost search "user_123" --host api.example.com --path /v1/users --req-body

# 搜索响应头中的缓存标记
bifrost search "cache-control" --res-header

# 搜索响应体中的错误信息
bifrost search "invalid_request_error" --res-body

# 等待浏览器或桌面应用产生下一条目标请求；超时退出码为 124
bifrost capture wait --host api.example.com --method POST --path /v1/login --timeout 30s

# 一次读取多条详情给 Agent 分析；输出为捕获原文，注意不要扩散敏感信息
bifrost traffic get --ids 12,13,14 --request-body --response-body --format ndjson

# 按 JSON 字段和最近时间窗口定位失败响应，并附带响应体
bifrost search --host api.example.com --res-json '$.error.code=invalid_request' --latest 15m --format json --include response-body

# 诊断一条请求里的 JWT / Cookie 登录态是否过期
bifrost traffic auth-status 12

# 导出一条请求为可复现模板，或基于原始请求重放并局部改 body
bifrost traffic export 12 --as curl
bifrost traffic replay 12 --patch '/json/debug=true'
```

### 等待捕获（capture wait）

```bash
bifrost capture wait --host api.example.com --method POST --path /v1/login --timeout 30s
bifrost capture wait --host api.example.com --timeout 10s --format json
bifrost capture wait --path /healthz --timeout 5s --open "https://api.example.com/healthz"
```

`capture wait` 用于“先启动等待，再让浏览器、桌面应用或脚本发起请求”的场景。它会长轮询 Admin API，直到出现符合 `--host`、`--method`、`--path` 的下一条 traffic 记录，或等待超时。`--timeout` 默认 `60s`，最大 `600s`；超时时命令退出码为 `124`，适合脚本判断“没有抓到目标请求”。`--format json` 会输出服务端返回的结构化结果；`--open` 会在等待前尝试打开 URL，打开失败只打印 warning，不影响继续等待。

### CA 证书管理

```bash
bifrost ca generate
bifrost ca generate --force
bifrost ca install
bifrost ca export
bifrost ca export -o ca.crt
bifrost ca info
```

#### Linux：区分两条证书链路

- **客户端信任 Bifrost**：`bifrost ca info` 用当前 CA 的 DER 对比系统生成的 TLS 证书包。同名 CA、软链接或仅复制到锚点目录都不能证明已受信任。此状态不读取进程级覆盖，也不能代表浏览器、Java 或容器内的独立证书库。
- **Bifrost 验证上游**：Linux HTTPS/HTTP3 转发在原有 WebPKI 公共根上增加 native 根，排除当前数据目录的抓包 CA。它不是仅使用操作系统根的策略，不会因管理员删除系统中的某个公共根而从 WebPKI 集合删除它。设置 `SSL_CERT_FILE` 或 `SSL_CERT_DIR` 会替换 native 根的默认探测；修改证书后请重启代理，已有连接池和客户端可能保留旧配置。
- **系统安装**：`bifrost ca install` 会修改系统信任库，只在确认需要时执行。Debian、Ubuntu、Alpine 用 `/usr/local/share/ca-certificates`，SUSE 用 `/etc/pki/trust/anchors`，均由 `update-ca-certificates` 刷新。RHEL/Fedora 用 `/etc/pki/ca-trust/source/anchors`，Arch 用 `/etc/ca-certificates/trust-source/anchors`，均用 `update-ca-trust extract`。请先安装 ca-certificates 和系统工具；NixOS、OSTree 或未知布局请使用系统管理配置。若刷新失败，已复制的证书可能仍在锚点目录，应由管理员检查后再刷新。

### 规则管理

```bash
bifrost rule list
bifrost rule active
bifrost rule add <name> --content "rule"
bifrost rule add <name> --file rules.txt
bifrost rule add <name> --json --content "rule"
bifrost rule add <name> --allow-invalid --content "draft rule"
bifrost rule update <name> --content "new rule"
bifrost rule update <name> --file rules.txt
bifrost rule update <name> --json --content "new rule"
bifrost rule update <name> --allow-invalid --content "draft rule"
bifrost rule enable <name>
bifrost rule disable <name>
bifrost rule delete <name>
bifrost rule show <name>
bifrost rule get <name>
bifrost rule share <name> https://example.com/path
bifrost rule share <name> https://example.com/path --content "example.com bp://127.0.0.1:3000"
bifrost rule share <name> https://example.com/path --file rules.txt
bifrost rule sync
bifrost rule rename <name> <new_name>
bifrost rule reorder <name1> <name2> ...
```

- `rule active` 需要代理服务运行中（通过管理接口获取运行时已启用规则摘要）
- `rule share` 会生成带 `__bifrost_rule` query 的分享链接。目标 URL 支持完整 `http://` / `https://` 地址，也支持 `a.com`、`example.com/path`、`localhost:3000` 这类裸域名输入；裸域名会默认规范成 `http://...`，确保普通 HTTP 代理请求能在不依赖 TLS 拦截的情况下看到分享 query。显式输入 `https://...` 时会保持 HTTPS。未传 `--content` 或 `--file` 时读取同名本地规则；传入 `--content` 或 `--file` 时只生成链接，不把规则写入本地规则目录。
- 分享链接被 Bifrost 代理劫持后会先跳到本机确认页面，展示规则名、内容 hash、独占范围、返回目标和完整规则内容；content hash 用于完整性校验和人工核对，用户不需要手工输入。用户确认后才会导入到 `share/<规则名>` 命名空间并启用它，同时禁用其他个人规则；第一版固定 `exclusive_scope=my_rules`，不会修改 Group 规则。对已导入的 `share/...` 规则再次执行 `rule share` 时，协议 payload 会自动剥掉 `share/` 前缀，继续使用原始分享名。
- `rule add` / `rule update` 默认会在保存前执行语法检查。规则无效时命令退出码为 2，不写入规则文件；加 `--json` 可获得 `saved=false`、`syntax.errors[]` 和 `syntax.guidance` 结构化反馈，便于 Agent 按建议修复后重试。
- `--allow-invalid` 只用于显式保存临时草稿；命令仍会返回语法报告，且无效规则的 `syntax.valid` 保持为 `false`。

### 分享链接验证与错误反馈

生成方使用 `bifrost rule share <name> <target-url> --file rules.txt`。生成前验证规则语法，失败返回非零退出码并提示行号、原因、修复建议。CLI 和 Web/Admin 分享接口使用同一套 payload、hash 和语法检查。

生成后必须对最终 URL 执行 `bifrost rule verify '<share-url>' --json`。成功输出 `valid=true`、规则名、hash、clean target URL；失败输出 `valid=false`、`error`、`next_action` 并以非零退出码结束。verify 不访问目标、不应用规则，也不初始化本地规则目录；Client 模式仍执行相同的离线校验。重复 `__bifrost_rule`、非法 Base64/JSON、版本/算法错误、hash 不一致或语法错误均被拒绝。

HTTP 或 TLS 解包后的 HTTPS 分享请求校验失败时返回 HTTP 400 的可见错误页，展示原因及重新生成/verify 的指引，不转发给业务网站、不修改规则。普通业务 query 中仅出现这个字符串不受影响。确认页也展示相同错误页；Apply API 会重新校验，失败仍通过页面 status 显示错误。Admin 不可用时显示错误，避免消费方误以为应用成功。

校验不包含域名拼写的业务正确性、目标服务可达性、实际规则命中或消费方本地 `@规则引用` 的可用性。这些需要额外核对或真实链路验证；HTTPS 未被解包时无法读取 URL query。

### Group 管理

```bash
# 列出/搜索 groups
bifrost group list
bifrost group list --keyword "team" --limit 20

# 查看 group 详情
bifrost group show <group_id>

# 列出 group 下所有规则
bifrost group rule list <group_id>

# 查看 group 规则详情
bifrost group rule show <group_id> <rule_name>

# 添加 group 规则
bifrost group rule add <group_id> <name> --content "example.com host://127.0.0.1:3000"
bifrost group rule add <group_id> <name> --file rules.txt
bifrost group rule add <group_id> <name> --allow-invalid --content "@draft-shared"

# 更新 group 规则
bifrost group rule update <group_id> <name> --content "new rule"
bifrost group rule update <group_id> <name> --file rules.txt
bifrost group rule update <group_id> <name> --allow-invalid --content "@draft-shared"

# 启用/禁用 group 规则
bifrost group rule enable <group_id> <name>
bifrost group rule disable <group_id> <name>

# 删除 group 规则
bifrost group rule delete <group_id> <name>
```

- `group` 命令需要代理服务运行中（通过 admin API 通信）
- `group list` 支持 `--keyword` 模糊搜索和 `--limit` 限制结果数
- `group rule add/update` 通过 `--content` 或 `--file` 提供规则内容
- `group rule add/update` 调用管理接口保存，因此同样会触发保存前语法检查；后端拒绝保存时 CLI 会显示 HTTP 422、第一条语法错误和修复建议。`--allow-invalid` 会显式透传给后端，允许保存临时无效草稿。

### 白名单管理

```bash
bifrost whitelist list
bifrost whitelist add 192.168.1.100
bifrost whitelist add 10.0.0.0/8
bifrost whitelist remove 192.168.1.100
bifrost whitelist allow-lan true
bifrost whitelist allow-lan false
bifrost whitelist status
bifrost whitelist mode                         # 查看当前访问模式
bifrost whitelist mode whitelist               # 设置访问模式（local_only/whitelist/interactive/allow_all）
bifrost whitelist pending                      # 查看待处理的访问请求
bifrost whitelist approve <ip>                 # 批准待处理请求（按 IP）
bifrost whitelist reject <ip>                  # 拒绝待处理请求（按 IP）
bifrost whitelist clear-pending                # 清空待处理请求
bifrost whitelist add-temporary <ip>           # 临时放行（按 IP）
bifrost whitelist remove-temporary <ip>        # 移除临时放行（按 IP）
```

- `mode/pending/approve/reject/clear-pending/add-temporary/remove-temporary` 需要代理服务运行中（走管理接口）

### Values 管理

```bash
bifrost value list
bifrost value show <name>
bifrost value get <name>
bifrost value add <name> <value>
bifrost value set <name> <value>
bifrost value update <name> <value>
bifrost value delete <name>
bifrost value import <file>
```

`value` 管理的是规则里的 `{NAME}` 引用，不是 shell 环境变量。默认不要把普通 host、token 片段、短 header 或小 mock body 拆到全局 Values；优先直接写内联 value，或在规则文件里用内嵌值定义，让规则和依赖内容一起审查、导入、导出。只有特别大的 body/header/PAC，或确实需要被很多规则长期共享的内容，才建议使用 `bifrost value set`。`add` 和 `set` 等价；`show` 和 `get` 等价。

### Scripts 管理

```bash
bifrost script list
bifrost script list -t request
bifrost script add request demo --content 'log.info("hello")'
bifrost script update request demo --content 'log.info("updated")'
bifrost script show request demo
bifrost script show demo
bifrost script get demo
bifrost script run demo
bifrost script run request demo
bifrost script rename request demo demo-v2
bifrost script delete request demo
```

当前脚本运行时和管理端 API 支持 `request` / `response` / `decode` / `parser` 四类脚本；其中 `parser` 用于 `bp://... decode://bp` 的二进制协议解析。CLI 的 `script list -t`、`add`、`update`、`delete`、`rename` 参数校验仍只暴露 `request` / `response` / `decode`，不适合用来新建 parser 脚本；parser 脚本请通过 WebUI Scripts 页面、Admin API `/_bifrost/api/scripts/parser/<name>`，或直接按数据目录结构写入 `scripts/parser/<name>.js`。不带 `-t` 的 `script list` 与 `script show/run <name>` 会扫描 parser 脚本。

### 系统代理管理

```bash
bifrost system-proxy status
bifrost system-proxy enable
bifrost system-proxy enable --host 127.0.0.1 --port 9900
bifrost system-proxy enable --bypass "localhost,127.0.0.1,*.local"
bifrost system-proxy disable
```

### CLI 代理与 CA 环境

`cli-proxy` 用于只让终端程序通过 Bifrost，并让 Node.js、Python、Go/cURL、Git、Cargo、Deno、AWS SDK、gRPC 等工具信任 Bifrost CA，不修改操作系统代理：

```bash
bifrost cli-proxy enable
bifrost cli-proxy enable --shell zsh --host 127.0.0.1 --port 9900
bifrost cli-proxy enable --no-proxy "localhost,127.0.0.1,::1,*.local"
bifrost cli-proxy enable --ca-file /path/to/company-and-bifrost.pem --ca-dir /path/to/certs
bifrost cli-proxy disable
bifrost cli-proxy disable --shell zsh
```

未指定 `--shell` 时，命令优先识别当前 Bash、Zsh、Fish 或 PowerShell；无法识别时使用 `--shell bash|zsh|fish|powershell`。配置文件如下：

| Shell | 管理的 profile |
| --- | --- |
| Bash | `~/.bashrc` 和 Bash 实际读取的首个登录 profile：`.bash_profile` → `.bash_login` → `.profile`；都不存在时才创建 `.bash_profile` |
| Zsh | `~/.zshrc`、`~/.zprofile` |
| Fish | `~/.config/fish/config.fish` |
| PowerShell | Unix 的 `~/.config/powershell/Microsoft.PowerShell_profile.ps1`；Windows Documents 下的 Windows PowerShell 与 PowerShell profile |

安装内容包含大小写 `HTTP_PROXY` / `HTTPS_PROXY` / `ALL_PROXY` / `NO_PROXY`，以及 `NODE_EXTRA_CA_CERTS`、`SSL_CERT_FILE`、`SSL_CERT_DIR`、`REQUESTS_CA_BUNDLE`、`CURL_CA_BUNDLE`、`PIP_CERT`、`NPM_CONFIG_CAFILE`、`GIT_SSL_CAINFO`、`AWS_CA_BUNDLE`、`GRPC_DEFAULT_SSL_ROOTS_FILE_PATH`、`CARGO_HTTP_CAINFO`、`CARGO_HTTP_PROXY_CAINFO`、`COMPOSER_CAFILE`、`DENO_CERT` 等 CA 变量。`SSL_CERT_FILE` 等覆盖型变量指向“系统 root + Bifrost CA”合并 bundle，不会用单个 Bifrost CA 替换系统信任。命令不写入关闭 TLS 校验的变量。

Enable/Disable 幂等地只管理完整 marker 块，不删除其他用户配置。执行后需新开 shell 或 reload 输出中列出的 profile；Disable 不能反向修改已经启动的当前 shell 进程环境。自动写入/移除失败时，CLI 会打印完整可复制的环境变量块、目标 profile 和手工删除 marker 指引。

Bifrost 正常 `stop`、前台退出或崩溃后，lifecycle helper 会幂等移除所有支持 shell 的管理块，避免新终端继续指向已停止的代理。`restart` 交接期间保留配置，由新进程接管；如新进程启动失败，退出保护仍会清理。

### 配置项管理

```bash
bifrost config show --section traffic
bifrost config show --json
bifrost config get tls.enabled
bifrost config get tls.enabled --json
bifrost config set traffic.max-records 10000
bifrost config add tls.exclude '*.example.com'
bifrost config remove tls.exclude '*.example.com'
bifrost config reset tls.enabled -y
bifrost config clear-cache -y
bifrost config disconnect example.com
bifrost config disconnect-by-app Chrome
bifrost config export -o ./config.toml --format toml
bifrost config export --format json
bifrost config performance
bifrost config websocket
bifrost config set traffic.max-db-size 2GB
bifrost config set traffic.max-body-size 1MB
bifrost config set traffic.max-buffer-size 20MB
bifrost config set traffic.retention-days 3
bifrost config set traffic.sse-stream-flush-bytes 64KB
bifrost config set traffic.sse-stream-flush-interval-ms 200
bifrost config set traffic.ws-payload-flush-bytes 256KB
bifrost config set traffic.ws-payload-flush-interval-ms 200
bifrost config set traffic.ws-payload-max-open-files 128
bifrost config show --section vpn
bifrost config get vpn.tunnel.udp-relay-socket-buffer-bytes
bifrost config set vpn.tunnel.udp-relay-socket-buffer-bytes 4MB
bifrost config set vpn.quic.hysteria2.max-idle-timeout-secs 120
bifrost config reset vpn.tunnel.udp-relay-socket-buffer-bytes -y
bifrost config connections
bifrost config memory
```

配置命令的使用边界：

| 命令 | 做什么 | 常见用途 |
| --- | --- | --- |
| `show` / `get` | 读取配置 | 排查当前 TLS、traffic、access、sync 等配置 |
| `set` | 设置标量配置 | 修改 `traffic.max-records`、`tls.enabled` 等单值 |
| `add` / `remove` | 修改列表配置 | 增减 TLS include/exclude、访问控制列表等 |
| `reset` | 恢复默认值 | 回滚某个 key 或 `all` |
| `clear-cache` | 清理 body、traffic、frame 缓存 | 释放磁盘或清除调试残留；会影响后续流量查询 |
| `disconnect` / `disconnect-by-app` | 主动断开匹配连接 | TLS 或规则配置变更后让连接重新建立 |
| `performance` / `websocket` / `connections` / `memory` | 查看运行时状态 | 诊断性能、连接和资源占用 |

配置 key 的完整可用范围以 `bifrost config show --json` 的结构为准。写自动化脚本时建议先 `get` 再 `set`，避免把布尔、数字、大小单位字符串写错。

## 其他命令（与当前 CLI 对齐）

### 管理端远程访问与鉴权（admin）

```bash
bifrost admin remote status
bifrost admin remote enable
bifrost admin remote disable

bifrost admin passwd
bifrost admin passwd --username admin
printf '%s\n' 'new_password' | bifrost admin passwd --password-stdin

bifrost admin revoke-all

bifrost admin audit
bifrost admin audit --limit 100 --offset 0
bifrost admin audit --json
```

| 子命令 | 说明 | 注意事项 |
| --- | --- | --- |
| `remote enable/disable/status` | 控制管理端远程访问开关 | 只影响 Admin UI/API 远程访问，不等同于 `remote` relay 调用 |
| `passwd` | 设置或修改 admin 密码 | 交互式隐藏输入；脚本可用 `--password-stdin` |
| `revoke-all` | 注销所有 admin session | 会让已登录管理端重新登录 |
| `audit` | 查看登录审计日志 | `--json` 适合 Agent 或脚本读取 |

目标机启用远程 Admin 后，可以从另一台机器使用 `bifrost client` 直连管理。Client 使用 Admin 用户名、密码和 JWT，与基于 Relay、pairing 和 grant 的 `bifrost remote` 相互独立。完整设置步骤、支持命令、安全边界与故障排查见 [Client 远程管理使用手册](./client-admin.md)。

### traffic 清理（clear）

```bash
bifrost traffic clear
bifrost traffic clear --ids 1,2,3 -y
```

### 全文搜索（search）

```bash
bifrost search "keyword" --host example.com --req-header
bifrost search --interactive
```

### 升级与版本检查（upgrade / update / version-check）

```bash
bifrost version-check
bifrost upgrade
bifrost update
```

`update` 是 `upgrade` 的等价别名，两者接受相同参数并进入同一升级流程。升级默认无交互执行，会自动识别 Homebrew、npm、pnpm、官方安装脚本或手动二进制来源；Homebrew/npm/pnpm 会沿原包管理器升级，脚本与手动安装使用 Bifrost 固定版本 release 的原子替换路径。如果检测到当前有代理在运行，会在升级成功后停止并重新拉起代理，让运行中的服务切换到新二进制。Windows 手动安装路径下，CLI 会先 stage 新的 `bifrost.exe`，等待当前 upgrade 进程退出后再替换自身，并用新的 exe 启动 daemon。

Linux systemd 托管安装可由管理员按 [部署说明](https://github.com/bifrost-proxy/bifrost/tree/main/scripts/systemd) 一次性启用。随后用服务账号运行 `/opt/bifrost/current/bifrost upgrade`，或点击 WebUI 状态栏版本号 → **立即更新**。仅支持官方最新稳定版。更新会短暂重启 Bifrost 服务，启动检查失败会尝试切回原版本。

### 同步（sync）

```bash
bifrost sync status
bifrost login
bifrost login --token "$BIFROST_SYNC_TOKEN"
bifrost login --token "$BIFROST_SYNC_TOKEN" --url https://sync.example.com
bifrost sync login
bifrost sync login --token "$BIFROST_SYNC_TOKEN"
bifrost sync login --token "$BIFROST_SYNC_TOKEN" --url https://sync.example.com
bifrost sync logout
bifrost sync run
bifrost sync config --enabled true --auto-sync true --remote-url https://example.com
```

`bifrost login` 与 `bifrost sync login` 等价，用于更直接地表达登录动作。运行 `bifrost login --help` 可查看当前内置 Provider 的 Headless/CI token 获取地址；省略 `--url` 时使用当前同步配置的远端 URL，默认是内置 Bifrost Provider。

### 本机 remote-invoke 设置（setting）

`setting` 总是管理当前机器的数据目录，不会直接操作远端设备。若要配置远端机器，需要通过 `bifrost remote exec -- bifrost setting ...` 在远端执行。

```bash
bifrost setting shell list
bifrost setting shell show --json
bifrost setting shell profile add --id default --name Default --cwd "$HOME" --env PATH --env HOME --timeout-ms 30000
bifrost setting shell policy add --id allow-bifrost-cli --name "Allow Bifrost CLI" --mode shell_text --pattern '^bifrost\\s+' --shell /bin/zsh --profile default
bifrost setting shell policy enable allow-bifrost-cli

bifrost setting grant list
bifrost setting grant list --json
bifrost setting grant update <grant-id> --scope remote_shell_exec --file-access read
bifrost setting grant revoke --grant-id <grant-id>

bifrost setting ssh-key create --label "dev-mac" --output ./bifrost-device.key
bifrost setting ssh-key export --output ./bifrost-device.key --force
bifrost setting ssh-key status
bifrost setting ssh-key revoke
```

| 子命令 | 说明 | 适用场景 |
| --- | --- | --- |
| `setting shell list/show/apply` | 查看或整体应用 Shell Access 配置 | 审计当前本机允许哪些远程 shell 能力 |
| `setting shell profile add/delete/enable/disable` | 管理 shell 执行 profile | 约束 cwd、env、timeout 等执行环境 |
| `setting shell policy add/update/delete/enable/disable` | 管理 shell 命令匹配策略 | 控制哪些 shell text 或 argv 可以被远程 grant 使用 |
| `setting grant list/update/revoke` | 管理本机 remote-invoke grant | 调整或撤销远端调用本机的授权 |
| `setting ssh-key create/export/status/revoke` | 管理本机 reusable remote-invoke SSH key | 在 target 机器上快速生成 key 文件并交给 caller 使用 |

Shell Access policy 是远程执行的最后一道本机策略，不是普通 CLI alias。放宽 policy 前要确认 grant 的来源和 file access 范围。

### 远程调用（remote）

`remote` 通过 relay 对另一台已授权的 Bifrost 实例执行操作。全局参数 `--relay-url` 的优先级为：命令行显式值 > 当前运行服务的 sync 配置 > 本地配置文件 > 内置默认值；`--client-id` 用于在多个已保存连接中选择目标 client id 或 label 前缀，必须放在 `remote` 后、具体子命令前。也可以用 `BIFROST_REMOTE_CLIENT_ID` 固定默认目标。

```bash
bifrost setting ssh-key create --label "dev-mac" --output ./bifrost-device.key
bifrost remote conn up <pair-code>
bifrost remote conn up --ssh-key ./bifrost-device.key --label "dev-mac"
export BIFROST_REMOTE_SSH_KEY="$(cat ./bifrost-device.key)"
bifrost remote conn up --ssh-key --label "ci-agent"
bifrost remote conn status
bifrost remote conn down
bifrost remote conn down --grant-id <grant-id>
bifrost remote conn down --all

bifrost remote exec --shell-text "pwd && ls"
bifrost remote exec -- /bin/zsh -lc 'bifrost status'
bifrost remote run --script-file ./q.py --interpreter python3 --cwd /path/to/repo -- --limit 5
bifrost remote run --script-file ./check-status.js --interpreter node --detach --cwd /path/to/repo -- --wait

bifrost remote file read README.md --cwd /path/to/repo
bifrost remote file list src --depth 2 --cwd /path/to/repo
bifrost remote file stat Cargo.toml --cwd /path/to/repo
bifrost remote file glob "src/**/*.rs" --cwd /path/to/repo
bifrost remote file find "TODO" --path src --cwd /path/to/repo
bifrost remote file hash Cargo.toml --cwd /path/to/repo
printf 'hello\n' | bifrost remote file write notes.txt --content-file - --cwd /tmp
bifrost remote file write notes.txt --from-local ./notes.txt --cwd /tmp
bifrost remote file edit README.md --edits '[{"start_line":1,"end_line":1,"replacement":"# Title\n"}]' --cwd /path/to/repo
bifrost remote file edit README.md --from-local ./edits.json --cwd /path/to/repo
bifrost remote file mkdir notes --parents --cwd /tmp
bifrost remote file move old.txt new.txt --cwd /tmp
bifrost remote file delete stale.txt --cwd /tmp
bifrost remote file patch --from-local ./change.diff --cwd /path/to/repo

bifrost remote traffic list --limit 20
bifrost remote traffic list --listener-port 50831
bifrost remote traffic get <id> --request-body --response-body
bifrost remote traffic search "keyword" --listener-port 50831 --req-body

bifrost remote keep-awake status
bifrost remote keep-awake on
bifrost remote keep-awake off
bifrost remote keep-awake mode set force_on
bifrost remote keep-awake mode get
```

`remote traffic list/search` 共享最新请求优先的排序和核心过滤语义。remote search 同样以 `--limit`（默认 50）为结果上限，显式 `--max-results` 覆盖它，`--max-scan` 默认 10000；支持无关键词过滤查询。

```bash
bifrost remote traffic search --path '/v1/user_name' --latest 30m --limit 5 --format json
bifrost remote traffic search error --limit 20 --max-results 3 --max-scan 500 --format json
```

Relay `remote traffic` 尚不支持 search `--include` / `--max-body`、批量 `get --ids`、导出、重放或捕获。已授权 Admin Client 可使用相应本机命令；已有独立 shell 授权时也可通过 `remote exec` 在目标机执行。不得因 wrapper 不支持而自动切换模式、读取本机数据或扩大授权；重放会真实发请求。

`--ssh-key` 带路径时读取指定 key 文件；不带值时读取固定环境变量 `BIFROST_REMOTE_SSH_KEY`。环境变量名称固定，不支持自定义名称。

多远端编排时，固定把目标选择放在父命令位置：

```bash
export BIFROST_REMOTE_CLIENT_ID=devbox
bifrost remote file read Cargo.toml --cwd /repo
bifrost remote --client-id macbook exec --detach --shell-text "python3 check.py"
bifrost remote --client-id macbook job watch <call_id> --output-file ./check.log
```

### 统一本机/远端 MCP 与 CUA/BUA 自动化

```bash
# 默认启动精简 8 工具 MCP（list_devices / automation_repl / automation_docs / computer_status / browser_status / remote_file / remote_exec / remote_job）
bifrost mcp
bifrost mcp --device macbook             # 指定默认远端设备（别名 --target / --client-id）
bifrost mcp --mode full                  # 全量原子工具模式
bifrost install-mcp                      # 一键注册到本机 Coding Agents

# CLI 统一支持 --device（别名 --target / --client-id）与防误点/自动坐标换算参数
bifrost computer --device macbook state --interactive-only
bifrost computer click --element-index 4 --snapshot-id cs_1 --prefer-ax true
bifrost browser --device macbook state --interactive-only
bifrost browser click --x 320 --y 240 --coordinate-space image --screenshot-id bs_1
bifrost browser handle-dialog --accept false
```

`remote run` 是“远端跑本地脚本”的一等公民入口：CLI 会先用 `remote file scratch-dir` 与 `remote file write` 把本地脚本上传到授权目录，再通过 `remote exec` 以 argv 方式执行，避免 heredoc、反引号、管道符和 `/tmp` symlink escape 等问题。前台执行默认在结束后删除上传脚本；`--detach` 会保留脚本以便远端 job 后续读取。

普通 `remote exec` / streaming exec 的调用事件订阅有 300 秒无事件 idle timeout。长时间静默的构建、轮询、迁移或 `--wait` 命令应使用 `remote exec --detach` 或 `remote run --detach`，再通过 `remote job watch <call_id> --output-file <log>` 获取真实远端退出码，不要在 caller 侧用 `sleep` 轮询。

远程文件操作受远端 grant 的 file access policy 约束；`remote exec` 是最高权限路径，能运行任意 shell 命令，实际允许范围由远端 Shell Access policy 决定。

| 子命令 | 做什么 | 何时使用 |
| --- | --- | --- |
| `remote conn up/down/status` | 建立、撤销、检查远端连接授权 | 首次 pairing、授权过期、切换目标设备 |
| `remote traffic list/get/search` | 查询远端 Bifrost 的流量记录 | 远端机器才有真实流量证据时 |
| `remote file read/list/stat/glob/find/hash` | 远端只读文件操作 | 读取日志、配置、源码片段，受 file policy 限制 |
| `remote file write/edit/mkdir/move/delete/patch` | 远端写文件操作 | 需要 policy 允许写入；优先于 `remote exec` 做结构化文件修改 |
| `remote run` | 上传本地脚本到远端 scratch-dir 并执行 | 需要先传一段本地 py/js/sh 等诊断脚本到远端运行时 |
| `remote exec` | 在远端执行 shell | 最高权限路径，适合执行已有 CLI、测试、诊断命令 |
| `remote keep-awake` | 管理远端 macOS 防睡眠 | 需要远端 grant 包含 `remote_power_mgmt` |

`--relay-url` 的优先级为：命令行显式值 > 当前运行服务的 sync 配置 > 本地配置文件 > 内置默认值。`--client-id` 用于从多个已保存连接中选择目标设备前缀；显式参数优先于 `BIFROST_REMOTE_CLIENT_ID`。

### macOS 防睡眠（keep-awake）

```bash
bifrost keep-awake status
bifrost keep-awake on
bifrost keep-awake off
bifrost keep-awake mode set force_on
bifrost keep-awake mode set auto
bifrost keep-awake mode get
```

该命令通过本机 Admin API 管理 macOS IOKit power assertion；非 macOS 平台会返回不支持。

### IM Gateway（im）

```bash
bifrost im
bifrost im provider list
bifrost im provider add feishu-main --type feishu --runner traex
bifrost im provider add weixin-main --type weixin --runner codex
bifrost im provider update feishu-main --mode manager --manager-max-concurrency 8 --show-worker-progress-card true
bifrost im provider get feishu-main
bifrost im provider update feishu-main --non-owner-dm-policy create_group
bifrost im provider add feishu-main --type feishu --app-id cli_xxx --secret env:FEISHU_APP_SECRET --owner-open-id ou_xxx --enabled true
bifrost im target add oncall --receive-id-type chat_id --receive-id oc_xxx
bifrost im send --text "hello owner"
bifrost im send --chat-id oc_xxx --post "**阶段更新**：已完成 `cargo test`"
bifrost im send --target oncall --text "hello group"
bifrost im send --image-file ./alert.png --file ./report.pdf
bifrost im send --card-title "Deploy report" --card-text "**Done**" --card-image-file ./chart.png
bifrost im route add deploy --event message.receive --regex '^/deploy' --script-file ./deploy.sh
bifrost im schedule add health --target oncall --cron '*/5 * * * *' --script-file ./check.sh
bifrost im schedule add agent-daily --target oncall --cron '0 9 * * *' --agent-prompt 'Summarize traffic' --agent-runner-id codex --agent-model gpt-5 --agent-reasoning-effort high --agent-enable web_search
bifrost im schedule preview agent-daily --provider feishu-main --target oncall --target-mode configured_target --cron '0 9 * * 1-5' --timezone Asia/Shanghai --agent-prompt 'Summarize traffic' --agent-runner-id traex --idempotency-key im:event-digest --format json-pretty
bifrost im messages list --direction inbound
```

`provider add` 支持两种配置方式：

- 交互式配置：Feishu / Weixin provider 只传 provider ID、`--type` 和 Runner 即可，例如 `bifrost im provider add feishu-main --type feishu --runner traex` 或 `bifrost im provider add weixin-main --type weixin --runner codex`。Feishu 会在终端打印授权 URL 和二维码，CLI 保持等待，用户完成授权后自动创建并连接 provider；Weixin 会在终端打印登录二维码，扫码确认后自动完成创建和连接。
- 手动凭据配置：已持有 App ID / Secret 时继续传 `--app-id`、`--secret env:NAME`、`--owner-open-id` 等字段。Feishu / Weixin / WeChat provider 仍必须绑定 Runner。

Runner 选择规则：交互式终端中未传 `--runner` 时会展示启用 Runner 列表，使用上下键和回车选择；stdin 非交互时必须显式传 `--runner`，否则命令会报错并列出可用 Runner。`--runner` 会校验是否存在且启用，支持常见别名如 `codex`、`traex` / `trae`、`Claude Code`；错误信息会同时提示当前可用 Runner 和内置默认 Runner 类型。Feishu / Weixin provider 的 `base_url` 由 provider 类型固定管理，CLI 不接受 `--base-url`，避免把不同平台的 OpenAPI 入口写错到 provider 配置中。

飞书 Provider 支持非 Owner 私聊策略（`non_owner_dm_policy`），可通过 CLI（`bifrost im provider add/update ... --non-owner-dm-policy <deny|allow|create_group>` 与 `bifrost im provider get <id>`）或 Web 设置页配置，默认为 `deny`（拒绝非管理员私聊并礼貌回复，不触发任务执行）；设为 `allow` 时允许非管理员在独立隔离会话中直接私聊并继续受 Owner 授权审批保护；设为 `create_group` 时会自动创建包含管理员、机器人与发起人的私有协作群并在新群直接发起隔离任务对话（需开通飞书 `im:chat:create` 或 `im:chat` 权限），若未配置 `owner_open_id` 或建群失败则严格 fail-closed 拒绝执行，管理员本人私聊始终直通不受影响。

需要 provider 的 IM 命令都支持 `--provider <id>` 显式指定。未提供 `--provider` 时，CLI 会复用统一选择逻辑：只有一个 enabled provider 时自动选择；多个 enabled provider 且处于交互式终端时展示列表让用户选择；多个 provider 且 stdin 非交互时会要求显式传 `--provider`。`bifrost im send` 未传 `--target` 时默认发送给所选 provider 的 owner，因此 provider 需要配置 `owner_open_id`（可在创建时用 `--owner-open-id`，或由后端连接飞书后自动检测）。

IM 通道建立后，Bifrost 会先推送上线通知和可用命令帮助。所有外部 Runner 都显示 `/help`、`/status`、`/pwd`、`/cwd`、`/runner`、`/q`、`/rq`、`/stop` 等 IM 通道命令；`/q` 不带参数列出当前线程队列，`/pwd` 输出当前线程工作目录，`/runner` 不带参数输出当前有效 Runner；飞书还显示 `/new <群名>`，仅当前 Provider 的 `owner_open_id` 可使用。执行 `/new 发布项目群` 会创建同名私有群，将命令发送者设为群主，并自动把当前应用机器人加入群、设为群管理员；同一飞书消息重投不会重复建群。飞书应用需开通创建群能力（`im:chat:create`），现有消息发送权限仍用于向新群发送欢迎消息。Codex / Traex / Claude Code 等 Runner 只在适配器支持时显示 `/models`、`/model`、`/efforts`、`/effort`。Codex Runner 额外支持 `/fast`、`/fast on`、`/fast off`、`/fast status`，用于按当前 IM session 切换或查询快速模式；其他 Runner 收到 `/fast` 会明确返回不支持。Bifrost 不会默认开启 Codex Fast：只有 Runner 显式配置 `service_tier` 或用户执行 `/fast` session 命令时才传入该配置；否则由 Codex 使用自身默认模式。

飞书机器人加入群聊后，每个群使用独立 Session Key、上下文游标、Runner 和工作目录。群内没有 @ 的 slash 命令由所有机器人广播消费；带明确 @ 时只有被提及的机器人消费，其他机器人不读引用、不改状态。普通群消息只写入各 Provider 自己的群上下文账本，不调用模型；`@机器人`、`/g`、`/q` 或现有 slash 指令才触发处理。模型触发时会收到从上一次执行之后到本次触发之前的有效多人对话，最后一条触发消息只出现一次。每行都采用 `<at id=发送者 open_id>显示名</at>：消息内容`，方便 Agent 准确 @ 原发送人；事件没有显示名时使用 `<at id=发送者 open_id></at>`，不把冗长 open_id 重复到可见文本中。第一次启动该群的模型 Session 时，Prompt 只额外带群名称和群 ID；后续不重复群信息，也不注入 provider、Session Key、消息 ID、序号、时间戳、mentions 等工程字段。没有累积消息时完全省略背景区域，只发送最后一条触发消息。可用工具由运行环境安装的 Skill 注入，Bifrost 不在业务 Prompt 中指定工具。群聊与单聊使用同一套 slash 命令；群内 `/cwd` 和 `/runner` 只修改当前群绑定。要接收未 @ 的普通群消息，飞书应用必须订阅 `im.message.receive_v1`，申请敏感权限 `im:message.group_msg` 并重新发布版本；只有 `im:message.group_at_msg:readonly` 时，飞书不会把普通群消息推送给 Bifrost，因此模型输入也不会出现未投递的群聊背景。若同时订阅 `im.chat.member.bot.added_v1` 并授予 `im:chat.members:bot_access`，Bifrost 会在机器人入群后自动检查 `im:message.group_msg`；缺失时在群内发送一次提示，附带 `https://open.larkoffice.com/app/<app_id>/auth` 直达申请页，已授权则保持静默。检查失败不会误报缺权限；功能上线前已存在的群在第一条可见群消息时懒检查。本地 `event_types` 不会替代飞书开放平台订阅。群名解析还需要“获取群组信息”（如 `im:chat:readonly`）能力。

回复引用消息时，Bifrost 通过飞书消息读取 API 获取文本或交互卡片可见内容，并校验消息仍属于当前群；不同机器上的机器人无需共享内存、JSON 或 SQLite。应用需具备 `im:message:readonly` 与 `im:message.group_msg`，权限变更后创建并发布新版本；缺权限时机器人会直接给出这组申请指引。Bifrost 生成的飞书卡片不再显示占空间的顶部标题栏。由群消息或单聊消息触发的回复使用飞书原生消息回复关系，因此客户端会在卡片上方显示简洁引用；任务计划、工具记录等卡片内部折叠区标题仍保留。上线通知、定时任务和管理端主动发送没有可引用的来源消息，仍直接发送到目标会话，但卡片同样保持无顶部标题。

`bifrost im schedule add/update` 创建 Agent schedule 时可用 `--agent-runner-id` 选择 Runner，并通过 `--agent-model`、`--agent-profile`、`--agent-profile-v2`、`--agent-sandbox`、`--agent-reasoning-effort`、`--agent-reasoning-summary`、`--agent-approval-policy`、`--agent-danger-full-access`、`--agent-bypass-hook-trust`、`--agent-skip-git-repo-check`、`--agent-ignore-user-config`、`--agent-ignore-rules`、`--agent-add-dir`、`--agent-config`、`--agent-enable`、`--agent-disable` 等参数写入 `agent.adapter_config`。这些 schedule 级参数会在运行时覆盖 Runner 默认 Codex adapter 配置；历史 `--agent-search` 仅作为兼容入口映射为 `--enable web_search`，不再生成当前 Codex CLI 不支持的 `--search`。

自然语言或自动化创建 schedule 时，先用 `schedule preview` 严格校验 cron、IANA timezone、Provider/Target 绑定并查看未来三次执行时间，取得用户确认后再用完全相同的参数执行 `schedule add`。`--idempotency-key` 防止消息重投造成重复创建；同 key 不同请求会返回冲突。创建默认启用，可用 `--disabled` 暂存。重叠运行通过 `--concurrency-policy forbid|skip_if_running|queue_one` 控制，失败重试通过 `--retry-max` 和 `--retry-delay-ms` 控制。Codex、Traex、Claude Code 都复用同一控制面和 External Runner 运行时。

IM Gateway 子命令按对象划分：

| 对象 | 说明 | 常见动作 |
| --- | --- | --- |
| `provider` | IM 平台连接配置，例如 Feishu、WeChat、Webhook | `list/add/update/delete/test` |
| `target` | 消息接收目标，例如群、用户、owner | `list/add/update/delete` |
| `send` | 主动发送消息（不再基于回复文本路径字符串自动上传文件） | `--text`、`--post`、`--post-file`、`--markdown`、`--markdown-file`、`--image-file`、`--image-key`、`--file`、`--file-key`、`--card-file`、`--card-json`、`--card-title`、`--card-text`、`--target`、`--chat-id`、`--provider` |
| `route` | 把收到的事件路由到脚本 | 按 event、regex、script 触发 |
| `schedule` | 定时执行脚本并发送结果 | cron 表达式、目标、脚本文件 |
| `history` / `messages` | 查看事件、任务、消息历史 | 排查路由和发送结果 |

涉及密钥的参数支持 `env:NAME` 形式，例如 `--secret env:FEISHU_APP_SECRET`，避免把 secret 写进 shell history 或文档。

### Agent Manager 控制面（agent）

IM Provider 默认以 **Agent Manager（管家模式）** 运行（可通过 `--mode manager|direct` 或聊天内 `/mode` 独立切换），支持隔离工作区、异步后台 Worker 进度卡、卡片话题优先上下文、Git Worktree 隔离、本地 CLI 会话接管与跨设备派发。完整工作流与配置见 [IM Agent Manager 使用手册](./agent-manager.md)。

```bash
bifrost agent spawn "修复并发测试偶发超时" --name "fix-flaky-test" --provider feishu-main --cwd /path/to/repo --worktree --json
bifrost agent list --provider feishu-main --json                           # 默认 compact 精简视图（不含大段 prompt/summary）
bifrost agent list --provider feishu-main --status active --status-only --json
bifrost agent list --provider feishu-main --runner codex --search feat --limit 10 --offset 0 --json
bifrost agent list --provider feishu-main --full --json                    # 需要完整 prompt/summary 时显式指定
bifrost agent status <task_id> --json
bifrost agent logs <task_id> --json
# 按 Codex 管家回调中的 worker 和 resultId 读取该轮原文
bifrost agent result <worker> --run <resultId>
bifrost agent guide "先补充复现单测" --task <task_id> --json
bifrost agent send <task_id> "顺便检查 Windows 路径兼容" --json
bifrost agent stop <task_id>
bifrost agent archive <task_id> --cleanup-worktree
bifrost agent sessions --json
bifrost agent adopt <session_id> --adapter codex --provider feishu-main --json
bifrost agent devices --json
```

### 导入/导出（import / export）

```bash
bifrost import ./backup.bifrost
bifrost import --detect-only ./backup.bifrost

bifrost export rules demo -o ./rules.bifrost
bifrost export values -o ./values.bifrost
bifrost export scripts request/demo -o ./scripts.bifrost
```

### 指标（metrics）

```bash
bifrost metrics summary
bifrost metrics apps
bifrost metrics hosts
bifrost metrics history --limit 200
```

### Shell 补全（completions）

```bash
bifrost completions bash
bifrost completions zsh
bifrost completions fish
bifrost completions elvish
bifrost completions powershell
```

### 安装 Skill（install-skill）

```bash
bifrost install-skill -y
bifrost install-skill -t universal -y
bifrost install-skill -t claude-code -y
bifrost install-skill -t all -y
bifrost install-skill --cwd -y
```

`install-skill` 只安装 Bifrost Agent Skill 文档，让 Agent 知道如何调用本机或远端 Bifrost CLI。它不会启动代理、不会开启系统代理、不会导入规则，也不会授予远端 shell 权限。默认目标为 `all`，会覆盖安装到标准 `.agents/skills` 与 Claude Code 的 `.claude/skills`；`--cwd` 安装到当前项目目录，`--dir` 可指定自定义目录，二者互斥。`BIFROST_INSTALL_SKILL_SOURCE` 可覆盖安装源，`BIFROST_INSTALL_SKILL_DIR` 可在测试中覆盖默认安装目录，普通用户通常不需要设置。历史 vendor target（`codex`、`trae`、`cursor`、`github-copilot`）不再接受，请使用 `universal`。

安装内容包含通用 `bifrost` skill 和专用 `bifrost-remote` skill。用户只是在本机启动代理、写规则、查本机流量时使用通用 skill；如果要连接另一台机器、使用 pair code / SSH key、远程查询流量、上传脚本执行或通过授权 shell 操作目标设备，应切换到 `bifrost-remote` skill 的完整流程。

和 Agent 协作沉淀业务 skill 时，推荐先执行 `bifrost install-skill -t universal -y`，Claude Code 用户也可使用 `-t claude-code`，再用 `capture wait`、`traffic list/get/search` 给 Agent 提供真实流量证据；流量详情当前按捕获原文输出，沉淀可复用 skill 前必须手动移除 token、cookie、手机号、邮箱等敏感信息。
