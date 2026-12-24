---
title: "策略中心"
description: "设备账号下发、按协议/账号分流、sing-box 规则集订阅、版本回滚与 QUIC 协议诊断。"
editLink: false
---

> 此页面由 `docs/rules/policy-center.md` 自动同步生成。
> **中文** | [English](../../en/reference/rules/policy-center)

# 策略中心

WebUI 打开「设置 → 策略中心」。CLI 和 WebUI 使用同一个管理接口 `/_bifrost/api/policy`。编辑器保存草稿时不会修改服务。点击「发布」后，新连接使用最新策略。策略文档只保存凭据引用。不要把密码、订阅令牌或带凭据的 URL 填进策略。

## 给设备分配账号

打开「设置 → 代理 → 协议监听」可查看主代理端口，以及 HTTPS、TUIC、Hysteria 2、WireGuard、Trojan 和 Shadowsocks 的监听状态、传输方式、端口和绑定地址。页面每 15 秒刷新一次。未监听的协议不显示预设端口，读取失败时状态为「未知」。监听成功只说明服务器已绑定端口，公网可达性还取决于防火墙和网络。

在已监听的 Hysteria 2 或 TUIC 行点击「运行诊断」。刷新列表只读取监听状态。诊断用服务器上的本机客户端检查回环可达性、QUIC/TLS、认证、TCP 回包和 UDP 回包。每层单独显示结果，通过的步骤会显示本机耗时。没有证据的层显示「未知」。其他设备能否到达服务器以及公网出口是否可用，仍需在对应设备上确认。

启动前可把 `BIFROST_HYSTERIA2_PROBE_USER` 设为一个已启用的独立测试账号 ID，把 `BIFROST_TUIC_PROBE_USER` 设为该协议独立测试账号的小写 UUID。两项分别生效。这里只填账号标识，切勿填写密码。未指定或找不到合适账号时，检查止于握手。只绑定非回环网卡的监听器无法做本机检查。

单口令启动的 Hysteria 2 账号没有 ID。需要完整诊断时，可在策略中心创建独立测试账号，或使用 `BIFROST_HYSTERIA2_USERS` 的具名账号。管理 API 为 `POST /_bifrost/api/config/vpn/quic/diagnose`，请求体只接受 `{"protocol":"hysteria2"}` 或 `{"protocol":"tuic"}`。浏览器请求需要同源 CSRF 令牌。监听器变动时请刷新列表再试，切勿提交目标或凭据。

诊断沿用该账号的权限和用量统计。TCP 和 UDP 只允许发往本次临时创建的本机回包端口。拒绝策略、地址改写或上游代理会阻止对应回包，不触发切换出口。每个监听器同时只运行一次，从开始计时至少间隔五秒。超时只能说明检查期限内没有收到回包。

已有账号可以在同一行反复点击「扫码 / 下载」。刷新页面或重启服务后仍可使用原凭据。启动账号保持只读。对于有账号 ID 和可用凭据的 TUIC、Hysteria 2、Trojan 和多用户 Shadowsocks 启动账号，需要在「策略绑定」按协议和账号 ID 发布 `auto` 绑定，授权读取规则。匿名入口、没有客户端凭据的 WireGuard 启动对等端和单用户 Shadowsocks 请新建独立设备账号。

从本机回环地址打开「设置 → 策略中心 → 设备账号」。远端实例可通过 SSH 端口转发访问管理页面。点击「新建账号」，填写设备名、协议和服务器出口。选择「按策略分流」可按已发布路由选择出口。选择「服务器直出」或指定节点只影响已进入隧道的流量。每台设备单独建号，便于撤销。

当前支持已启用的 TUIC、Hysteria 2、Trojan、多用户 Shadowsocks 2022 AES 和 WireGuard。WireGuard 还需要同一服务器已有 TUIC 监听，供 sing-box 启动阶段拉取规则。该辅助凭据只允许读取规则。启动配置中的账号只读，可在「策略绑定」调整出口。新建账号、停用、重置和删除立即生效。重置后需要重新导入。流量统计按服务进程累计，可查看最近来源 IP。WireGuard 以最近三分钟内的活动估算在线状态。

点击「扫码 / 下载」，核对服务器公网地址，然后点击「生成配置」。用 Apple 版 sing-box 自带扫码器扫描动态二维码，或私下发送 `.bpf` 或 `.json` 文件。三者包含相同的账号凭据，泄露后请立即重置。sing-box 1.14 配置默认直连，命中代理清单的流量才进入隧道。每 15 分钟通过认证隧道从 `rules.bifrost.invalid` 刷新 5 份共享规则和 10 份账号规则。模板使用策略中心中已发布的内联条目，不能把仅含远程 SRS 的集合当作内联清单。

## 账号策略

在「共享方案」新增方案，按顺序填写域名后缀或 IP/CIDR。在「账号策略」选择已认证账号，关联方案，再按需添加覆盖项。保存到草稿后校验并发布。每个维度先查账号规则，再查共享方案，均取第一个匹配值。未指定时沿用原模板。账号由协议和用户 ID 共同标识，共享方案不授予登录权限。启动 TUIC 账号使用 auto 绑定。服务端的固定出口优先于按规则选点。旧版五份订阅仍可用，使用账号策略需一次性导入新模板。

例如，把下面的两个 JSON 分别保存为 plan.json 和 account.json。用设备账号页中的真实 ID 替换 phone-id，不填密码。

```json
{"id":"family","rules":[{"pattern":"example.org","target":"gateway","dns":"global","no_quic":true},{"pattern":"192.0.2.7","target":"reject"}]}
```

```json
{"protocol":"tuic","user":"phone-id","plan":"family","rules":[{"pattern":"voice.example.org","target":"local","dns":"system","ipv4_only":true,"no_quic":false}]}
```

```bash
bifrost policy show
bifrost policy put plans plan.json --revision 4
bifrost policy put assignments account.json --revision 5
bifrost policy stats
bifrost policy history
bifrost policy rollback 4 --revision 6
```

版本号仅作示例。put 立即发布一条完整记录。需要原子更新时用 policy publish 同时发布 plans 与 assignments。每个方案或账号最多 256 条，单层内同一目标只写一次。target 可填 local（设备直连）、gateway（走代理）、reject（拒绝）、direct（入口直出）或已有节点 ID。dns 可填 cn、global、system、fakeip，显式选择真实解析器可覆盖 FakeIP。ipv4_only 控制账号层的 AAAA、HTTPS 和 SVCB 空应答，false 取消方案限制但不改变基础模板。DNS 设置仅支持域名。no_quic 只影响 UDP 443。禁止默认网段和带主机位的 CIDR。

新模板通过已认证隧道读取 policy 参数指定的角色，不能在请求中指定他人身份。身份专属内容不要放在全局 sets。下发状态展示本次启动以来各账号每个角色最近响应的时间和版本，包括 304。独立拉取期间可能短暂混用版本，拉取不代表已应用。停用设备可阻止后续拉取，无法清除手机缓存。设备密钥、DNS 地址、系统级 TUN 排除路由仍在本地。

## 从现有入口开始

先按照[代理协议配置](./proxy-setup)配置命名 Trojan、Shadowsocks 2022、Hysteria 2 或 TUIC v5 用户，并在网关设置上游对应的服务端环境变量（例如 Trojan 使用 `BIFROST_PROXY_SG_ENDPOINT` / `PASSWORD` / `PIN`；Hysteria 2 使用 `BIFROST_PROXY_SG_HY2_ENDPOINT` / `PASSWORD` 及可选 `SNI` / `CA_CERT`；TUIC v5 使用 `BIFROST_PROXY_SG_TUIC_ENDPOINT` / `UUID` / `PASSWORD` 及可选 `SNI` / `CA_CERT` / `UDP_RELAY_MODE`）。策略节点支持 `trojan://`、`shadowsocks://`、`hysteria2://`、`tuic://`，拒绝在 URL 中内联明文凭据；上游凭据仅在服务端解析，不会进入手机订阅。节点地址必须和服务端已有的端点完全一致，不能指向本机入口或产生转发环路。更换监听参数或认证密钥仍需重启。

把下列 JSON 保存为 policy.json，或粘贴到策略中心的 JSON 编辑器。把服务器上的三个独立账号绑定到同一个设备。

```json
{
  "nodes": [{"id":"sg","endpoint":"trojan://sg.example.org:8443","credential":"SG"}],
  "sets": [
    {"id":"media","entries":["video.example.org"],"srs":"https://raw.githubusercontent.com/SagerNet/sing-geosite/rule-set/geosite-tiktok.srs"},
    {"id":"cn","srs":"https://raw.githubusercontent.com/SagerNet/sing-geosite/rule-set/geosite-cn.srs"},
    {"id":"cn-ip","srs":"https://raw.githubusercontent.com/SagerNet/sing-geoip/rule-set/geoip-cn.srs"}
  ],
  "groups": [
    {"id":"video","mode":"select","options":["auto","direct","sg"],"default":"sg"},
    {"id":"domestic","mode":"fixed","options":["local"],"default":"local"}
  ],
  "routes": [
    {"set":"media","group":"video","transport":"fakeip-tcp"},
    {"set":"cn","group":"domestic"},
    {"set":"cn-ip","group":"domestic"}
  ],
  "bindings": [
    {"protocol":"trojan","user":"phone-auto","device":"phone","target":"auto"},
    {"protocol":"trojan","user":"phone-gateway","device":"phone","target":"direct"},
    {"protocol":"trojan","user":"phone-sg","device":"phone","target":"sg"}
  ]
}
```

- 绑定按协议和用户名区分。协议可选 `trojan`、`ss`、`tuic`、`hysteria2` 或 `wireguard`。同一身份只能绑定一次。未绑定、未命名的用户沿用原有入口规则。用 `deny` 拒绝新流量，删除绑定会恢复旧规则。要立即撤销凭据，还须从认证配置移除用户并重启。已经建立的连接不会被发布操作强制断开。
- `local` 在终端直连，仅用于客户端策略组。`direct` 从网关直出。节点 ID 固定转发。`auto` 按顺序匹配服务端集合，使用第一个命中组的默认值，没有匹配或默认值为 auto、local 时继续执行已有规则。固定身份优先于规则集。上游不可用时不回退到直连。
- `entries` 匹配域名及其子域、IP 和 CIDR，两端生效。`srs` 由 sing-box 通过 auto 出口每小时更新，支持 GitHub Raw HTTPS 地址。服务端需要动态文本集合时继续使用[原生订阅](./routing)。两种源格式不同。
- 客户端组可选 `fixed`、`select` 和 `urltest`。固定组只导出默认选项，测速组每五分钟检测。终端能否呈现切换控件取决于客户端。传输模式可选 `standard`、`fakeip`、`tcp`、`fakeip-tcp`。tcp 仅拒绝匹配集合的 UDP 443，应用是否回退由应用决定。FakeIP 需要客户端 DNS 接管，无法覆盖所有自带 DNS 的应用。

## 版本和诊断

```bash
bifrost policy show
bifrost policy validate policy.json
bifrost policy diff policy.json
bifrost policy publish policy.json --revision 0
bifrost policy explain --user phone-auto --host video.example.org
bifrost policy stats
bifrost policy history
bifrost policy rollback 0 --revision 1
```

`show` 返回 revision、document 和最多十个历史快照。将 document 字段保存为待编辑文件。发布和回滚都需要当前版本。并发冲突返回 409，请重新获取并合并。回滚生成新版本。单项注册用 `bifrost policy put nodes node.json --revision 2`，可选 nodes、sets、groups、routes、bindings。文件中只放一个对象。路由以集合名称为键，绑定以协议和用户名为键，其他对象用 ID。删除和排序通过发布完整文档完成。

`explain` 只预测当前身份和目标在策略中心的选择。`stats` 提供已匹配策略的实际决策次数和最后一次选择，发布或重启后归零。决策数会包含 UDP 包和多次路由判断，不能用于统计成功请求或流量字节。无需开启 TLS 解包。

## 私有 sing-box 订阅

订阅服务默认关闭。若要开启，设置 `BIFROST_POLICY_LISTEN=127.0.0.1:18081` 和 `BIFROST_POLICY_FEEDS` 指向仅运行用户可读的本地 JSON 文件。每个设备一条记录。下方仅展示 auto 账号。使用上面的策略时还要用另外两个账号各自的密码补齐 phone-gateway、phone-sg，不能复用密码。模板不需要新加坡上游凭据。

```json
[{
 "device":"phone",
 "token":"<random-hex-token>",
 "base":{"inbounds":[{"type":"tun","address":["172.19.0.1/30"],"auto_route":true}]},
 "accounts":{
   "phone-auto":{"type":"trojan","server":"hk.example.org","server_port":8444,"password":"REPLACE","tls":{"enabled":true,"server_name":"hk.example.org","certificate":["REPLACE_WITH_PUBLIC_CA_PEM"]}}
 }
}]
```

使用至少 32 字节随机数生成十六进制令牌。仅通过 HTTPS 反向代理公开 `GET /profiles/<token>`，关闭该路径的访问日志。不要对外暴露 Admin API、模板文件或明文 HTTP。链接等同设备凭据。更换令牌后，已有链接失效，但之前下载的账号凭据仍需单独轮换。

订阅只允许模板和设备绑定共同授权的 Trojan 账号。必须包含 auto，每个出口只允许一个身份。缺少必要账号、令牌错误或模板不合法时返回 404。基础模板可配置 DNS、入站和其他客户端选项。编译时替换 outbounds、http_clients、route.final，并在原有规则前插入分流策略。基础模板引用的标签必须与生成结果一致。使用 sing-box 1.14 或更高版本，正式下发前执行 `sing-box check -c profile.json`。客户端按自身订阅刷新周期获取完整配置。

## 手动配置启动账号的 TUIC 规则集

把 TUIC 用户的 UUID 以小写、带连字符的形式填入策略中心的 `bindings.user`，设置 `protocol` 为 `tuic`、`target` 为 `auto`。发布集合、组和路由后，每个已授权的 auto 账号都能读取本实例已关联路由的集合。集合内容会在这些账号之间共享，请勿写入秘密。此示例的规则请求在已认证的 TUIC 流中处理。虚拟地址 `rules.bifrost.invalid` 不占用系统端口，不需要开启订阅监听或额外进程。

下面的 sing-box 1.14 配置片段假设已有名为 `gateway` 的 TUIC 出站。必须指定下载客户端和 detour，此处虚拟域名需要通过 TUIC 隧道访问。将规则集标签用于现有路由或 DNS 规则。

```json
{
  "http_clients": [{"tag":"updates","detour":"gateway"}],
  "route": {
    "rule_set": [{
      "type":"remote","tag":"media","format":"source","http_client":"updates",
      "url":"http://rules.bifrost.invalid/v1/rules?client=sing-box&format=source&set=media",
      "update_interval":"15m"
    }]
  }
}
```

`client` 默认是 `sing-box`，`format` 默认是 `source`，返回版本 3 的 JSON。选择参数二选一。

- `set=media` 读取路由所引用的同名内联集合，保留域名、IP、CIDR。含远端 SRS 的集合返回 422，请由客户端单独加载 SRS。
- `rule=gateway` 汇总所有默认选项非 local 的路由域名。可选 `local` 取本地直连域名，`tcp` 取 tcp 与 fakeip-tcp，`fakeip` 取 fakeip 与 fakeip-tcp，`ipv4` 取 tcp。后三项均排除 local。用途视图仅使用内联域名。

仅支持 GET。无效参数或不支持的格式返回 400，未授权或集合未关联路由返回 404。发布与回滚后，新请求使用最新策略。命中 ETag 时返回 304。手机按自身刷新周期拉取规则，凭据和入站配置仍保留在设备上。
