---
title: "Client 远程管理"
description: "通过 Admin API 直连并管理另一台 Bifrost 的目标配置、登录、安全边界与常用工作流。"
editLink: false
---

> 此页面由 `docs/client-admin.md` 自动同步生成。
> **中文** | [English](../en/reference/client-admin)

# Client 远程管理使用手册

`bifrost client` 可以通过目标设备的 IP、端口或域名直连另一台正在运行的 Bifrost，并使用与远程 WebUI 相同的 Admin API 查询流量、管理规则和修改配置。它适合已知目标地址、希望像操作本机 CLI 一样管理远端 Bifrost 的场景。

## 适用场景

| 需求 | 推荐方式 |
| --- | --- |
| 已知目标 IP 或域名，查询流量、规则、配置、端口和运行状态 | `bifrost client` |
| 在浏览器中管理目标 Bifrost | 远程 WebUI |
| 读写目标机任意文件、修改仓库、执行 shell 或管理进程 | `bifrost remote` |
| 管理当前机器上的 Bifrost | 普通 `bifrost status`、`bifrost traffic ...` 等本机命令 |

Client 不使用 Relay、pair code、SSH key 或 Remote Invoke grant。Client 命令失败或不受支持时会直接报错，不会读取本机业务数据，也不会自动降级到 `bifrost remote`。

## 快速开始

### 1. 在目标机启用远程 Admin

在目标机本地设置 Admin 密码并选择入口。

> 首次使用普通 `remote enable` 会在主端口开放远程 HTTP 管理。只需 HTTPS 时，请跳过该命令并按下节操作。

```bash
bifrost admin passwd
bifrost admin remote enable
bifrost admin remote status
```

远程管理只开放远程 WebUI 和 Admin API，不等同于启用 Remote Invoke。为了避免未认证客户端自行扩大权限，不能通过 `bifrost client` 远程执行首次启用。

确认目标 Bifrost 的监听地址能被调用端访问。默认端口是 `9900`；如果目标使用其他端口，请在后续 URL 中填写实际端口。

### 可选的独立 HTTPS 管理端口

要直连 `https://admin.example.net:9443/_bifrost/`，先在目标机设置管理密码。直接使用下面的 `--https-only` 命令，跳过上一节的普通 `remote enable`。示例把普通代理留在回环。请替换为实际管理网卡 IP、证书名称及文件路径。

```bash
bifrost admin remote enable --https-only
bifrost admin remote status

BIFROST_ADMIN_HTTPS_LISTEN=192.0.2.10:9443 \
BIFROST_ADMIN_HTTPS_NAME=admin.example.net \
BIFROST_ADMIN_HTTPS_CERT="$HOME/.config/bifrost/admin-chain.pem" \
BIFROST_ADMIN_HTTPS_KEY="$HOME/.config/bifrost/admin.key" \
bifrost start --host 127.0.0.1 --port 9900 --no-system-proxy
```

- 四项全部省略时默认关闭。只绑定一个明确的 IP 和非零端口，拒绝 `0.0.0.0` 和 `[::]`。指定一个访问名称，Host 必须匹配该名称与端口。域名用 DNS SAN，证书应覆盖 `admin.example.net`。直接按 IP 访问时把 NAME 改成 `192.0.2.10`，证书必须包含对应的 **IP SAN**，再打开 `https://192.0.2.10:9443/_bifrost/`。IPv6 的 LISTEN 和 URL 加方括号，NAME 不加。
- 由部署方提供有效服务器证书。CERT 是 PEM 叶证书及按签发顺序排列的中间证书，省略根。KEY 是匹配的单个未加密 PEM 叶私钥。使用受保护目录的普通文件，两个文件各最多 1 MiB，末级文件不能是符号链接。仅 Linux 和 macOS 支持此入口。私钥必须归服务用户所有，模式为 0600 或 0400，仅有一个硬链接，且无扩展访问 ACL。无法核实权限时拒绝启动。
- 使用管理专用私有 CA 时，先通过可信渠道取得**公共根证书**，独立核对 SHA-256 指纹，按组织流程导入访问端使用的信任库。CA 私钥离线保管。也可使用客户端已经信任的 CA 签发的服务器证书。服务不会签发、分发或安装管理 CA。不要用拦截 CA 代替管理 CA，不要跳过证书验证。
- 浏览器直连无需设置代理。此端口使用 TLS 1.2/1.3 与 HTTP/1.1，只接受管理请求。回环访问也需要远程开关和密码，API、SSE、WSS 沿用远程登录会话。跨源、公开引导、分享、注入桥和正向代理请求会被拒绝。只有配置名称对应的同源网页可用。关远程开关后，新请求收到 403，要立即断开现有长连接请停服。
- **HTTPS-only 模式**只允许从专用 TLS 入口远程管理。主代理原有的回环管理、公开引导和转发功能保留。选择保存在本实例认证库中。关闭后重新开启远程访问仍沿用该选择，移除监听或启动失败不会自动回退到 HTTP。仅当确实需要恢复原有明文远程管理时，才在目标机执行 `bifrost admin remote enable --http`，此时专用入口拒绝新请求。请勿在不可信网络上使用明文管理。
- 证书和配置在启动时读取。缺项、端口占用、错误 PEM、私钥权限、有效期、密钥或 SAN 不匹配均导致启动失败。完整链信任由客户端核验。换证前先分发并核对新根（如变更），原子替换文件后重启并从客户端重新验证。出现证书警告应停止登录并检查名称、证书链和时钟。撤销入口时删除四项并重启。有额外监听期间更改主端口也需重启。

### 2. 在调用端保存目标

优先使用证书有效的 HTTPS 地址：

```bash
bifrost client target add devbox --url https://bifrost.example.com
```

在可信局域网内使用明文 HTTP 时，必须显式确认风险：

```bash
bifrost client target add devbox \
  --url http://10.0.0.8:9900 \
  --allow-insecure-http
```

明文 HTTP 会暴露 Admin 密码和 JWT 给能够观察网络流量的人。跨不可信网络时应使用 HTTPS、VPN 或 SSH tunnel。

### 3. 登录目标

交互式终端会隐藏密码输入：

```bash
bifrost client target login devbox --username admin
```

自动化场景应从标准输入读取密码，避免把密码放进命令行参数或 shell 历史：

```bash
printf '%s' "$BIFROST_ADMIN_PASSWORD" | \
  bifrost client target login devbox --username admin --password-stdin
```

Client 只保存登录成功后返回的 Admin JWT 和过期时间，不保存密码。

### 4. 执行远程管理命令

只有一个已保存目标时，可以省略 `--target`：

```bash
bifrost client status --format json
bifrost client traffic list --limit 20
```

有多个目标或希望明确操作对象时，显式选择目标：

```bash
bifrost client --target devbox status --format json
bifrost client --target devbox traffic list --format json
bifrost client --target devbox rule list
```

`--target` 必须放在业务命令之前。业务命令的参数和 stdout 格式与本机命令保持一致，因此现有 JSON/NDJSON 脚本通常只需增加 `client --target <name>` 前缀。

## 管理目标

```bash
bifrost client target list
bifrost client target show devbox
bifrost client target rename devbox lab
bifrost client target logout lab
bifrost client target remove lab
```

- `target add` 只保存地址和默认用户名，不接收密码。
- `target logout` 只删除调用端保存的 JWT，不会撤销其他浏览器或 CLI 的会话。
- `target remove` 会同时删除该目标及其本地会话。
- 如需让目标上的全部 Admin 会话失效，执行 `bifrost client --target lab admin revoke-all`。

目标地址可以是 IP、`host:port` 或完整 HTTP(S) URL。裸 host 默认使用 `http://<host>:9900`。URL 不能包含用户名密码、query、fragment 或业务路径；末尾的 `/_bifrost`、`/_bifrost/api` 会自动规范化为服务 origin。

## 目标选择

Client 按以下顺序选择目标：

1. 命令行 `--target <name-or-address>`；
2. 环境变量 `BIFROST_CLIENT_TARGET`；
3. 唯一保存的目标；
4. 多目标交互终端中的选择列表；
5. 多目标非交互环境中拒绝执行，并列出可用目标。

可以为脚本固定默认别名：

```bash
export BIFROST_CLIENT_TARGET=devbox
bifrost client status --format json
```

也可以临时直连未保存的地址。此时必须显式传入地址，并通过当前进程的 `BIFROST_ADMIN_TOKEN` 提供 JWT：

```bash
BIFROST_ADMIN_TOKEN="$TOKEN" \
  bifrost client --target https://bifrost.example.com status --format json
```

环境 token 不会在省略 `--target` 时自动绑定到某个已保存目标。

## 常用工作流

### 查询流量和等待请求

```bash
bifrost client --target devbox traffic list --limit 50
bifrost client --target devbox traffic get <id> --request-body --response-body
bifrost client --target devbox search "invalid_request" --res-body
bifrost client --target devbox capture wait \
  --host api.example.com \
  --method POST \
  --timeout 30s
```

流量详情可能包含 Authorization、Cookie、JWT 和业务数据。共享输出前应先删除敏感字段。

### 管理规则、Values 和 Scripts

```bash
bifrost client --target devbox rule list
bifrost client --target devbox rule add debug-api \
  -c "api.example.com reqHeaders://X-Debug=1"
bifrost client --target devbox rule enable debug-api

bifrost client --target devbox value list
bifrost client --target devbox script list
```

这些 mutation 直接作用于目标实例。连接中断、超时或服务端 5xx 后 Client 不会自动重试，以免重复执行有副作用的操作；再次执行前请先查询目标状态。

### 查询配置和运行状态

```bash
bifrost client --target devbox status --format json
bifrost client --target devbox config show --json
bifrost client --target devbox metrics summary
bifrost client --target devbox port list
bifrost client --target devbox whitelist list
```

Client V1 还支持目标上的 `group`、`account`、`admin`、`login`、`sync`、`import`、`export` 和 `version-check` 等 Admin API 能力。运行 `bifrost client --target devbox <command> --help` 可查看业务命令参数。

## 安全说明

- HTTPS 使用系统正常证书校验；Client 不提供跳过证书校验的选项。
- Client 请求忽略 `HTTP_PROXY`、`HTTPS_PROXY` 和 `ALL_PROXY`，避免请求回流当前 Bifrost。
- HTTP 重定向被禁用，Bearer token 不会被转发到其他 origin。
- JWT 保存在当前 `BIFROST_DATA_DIR` 下的 `cli/admin-credentials.toml`；目标信息保存在 `cli/admin-targets.toml`。
- Unix 上凭据目录权限为 `0700`、文件权限为 `0600`。V1 尚未接入系统 Keychain，同一操作系统用户权限下的恶意进程仍可能读取凭据。
- 高风险写操作沿用对应本机命令的确认语义。执行前始终确认当前 target。

## 不支持的命令

Client V1 会在发请求前拒绝下列本机或不同 transport 的能力：

- `start`、`stop`、`restart` 和 `status --tui`；
- 嵌套 `client`、全部 `remote` 命令；
- `rule sync`、`script run`；
- `cli-proxy`、`system-proxy`、`keep-awake`、`upgrade`、`completions`、`install-skill`、`app`、`ca`；
- `setting`、`ai`、`im`、`agent`。

这些命令被拒绝后不会在调用端本地执行。如果需要操作目标机文件、shell、进程或仓库，请明确切换到 [Remote Invoke](./cli#远程调用remote)。

## 故障排查

### 提示远程 Admin 未启用

如果使用专用 HTTPS 入口，请在目标机本地执行 `bifrost admin remote enable --https-only`。以下命令适用于原有 HTTP 入口。

```bash
bifrost admin remote enable
bifrost admin remote status
```

同时确认目标服务监听地址、防火墙和网络路由允许调用端访问。

### 提示未登录、token 过期或返回 401

Client 不缓存密码，也不会自动重登或自动重放原请求。请显式重新登录，再重新执行原命令：

```bash
bifrost client target login devbox --username admin
bifrost client --target devbox status
```

### 多目标环境拒绝执行

交互终端可从列表选择；脚本和管道中必须使用 `--target` 或 `BIFROST_CLIENT_TARGET`，避免误操作另一台设备。

### 命令显示不支持 Client 模式

该能力尚未迁移到 Admin API 或属于本机/Remote Invoke 边界。Client 不会自动 fallback。根据错误提示改用目标机本地命令或显式使用 `bifrost remote`。
