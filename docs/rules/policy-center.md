> **中文** | [English](../../docs-en/rules/policy-center.md)

# 策略中心

WebUI 打开「策略中心」。CLI 和 WebUI 使用同一个管理接口 `/_bifrost/api/policy`。编辑器保存草稿时不会修改服务。点击「发布」后，新连接使用最新策略。管理界面只保存凭据引用。不要把密码、订阅令牌或带凭据的 URL 填进策略。

## 从现有入口开始

先按照[代理协议配置](proxy-setup.md)配置命名 Trojan 或 Shadowsocks 2022 用户，并在网关设置上游的 `BIFROST_PROXY_SG_ENDPOINT`、`BIFROST_PROXY_SG_PASSWORD` 和 `BIFROST_PROXY_SG_PIN`。示例使用虚构的主机名。节点地址必须和服务端已有的端点完全一致，不能指向本机入口或产生转发环路。更换监听参数或认证密钥仍需重启。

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

- 绑定按协议和用户名区分。协议可选 `trojan` 或 `ss`。同一身份只能绑定一次。未绑定、未命名的用户沿用原有入口规则。用 `deny` 拒绝新流量，删除绑定会恢复旧规则。要立即撤销凭据，还须从认证配置移除用户并重启。已经建立的连接不会被发布操作强制断开。
- `local` 在终端直连，仅用于客户端策略组。`direct` 从网关直出。节点 ID 固定转发。`auto` 按顺序匹配服务端集合，使用第一个命中组的默认值，没有匹配或默认值为 auto、local 时继续执行已有规则。固定身份优先于规则集。上游不可用时不回退到直连。
- `entries` 匹配域名及其子域、IP 和 CIDR，两端生效。`srs` 由 sing-box 通过 auto 出口每小时更新，支持 GitHub Raw HTTPS 地址。服务端需要动态文本集合时继续使用[原生订阅](routing.md)。两种源格式不同。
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
