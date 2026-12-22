---
name: "bifrost"
description: "用 Bifrost CLI 管理本机代理、TLS、规则脚本、VPN 监听与路由策略，抓包和重放流量，操作飞书/微信 IM Gateway、Agent 和语音工具。通过 IP、域名或 Client target 直连其他 Bifrost 的 Admin API 时也用此技能。"
---

# Bifrost

## 先选实例，再查帮助

- 本机用 `bifrost <命令>`。操作服务前先看 `bifrost status --format json`，核对运行状态、端口和数据目录，复用已有实例。直接运行 `bifrost` 会启动代理。
- 像 WebUI 一样管理另一台 Bifrost，用下文的 `bifrost client`。通过 Relay 配对、执行远端命令或传文件（`bifrost remote file upload` / `bifrost remote file download`），使用同级的 `bifrost-remote` 技能。
- 用 `bifrost --version` 和 `bifrost --help` 确认本机能力，再查到具体操作，如 `bifrost traffic get --help`。参数、格式和可用子命令以当前版本为准。优先走 CLI，避免直接改数据文件。

仅在任务需要时安装或执行 `bifrost upgrade`。`bifrost install-skill` 默认从主干覆盖更新技能，内容可能领先于已安装版本。缺少 CLI 时可用[官方安装脚本](https://github.com/bifrost-proxy/bifrost/blob/main/install-binary.sh)，仅装 CLI 可传 `--no-desktop --no-post-install`，避免额外安装桌面端、信任 CA、安装技能和启动服务。升级前可用 `version-check`，私有 CA 按需配置 `BIFROST_UPGRADE_CA_BUNDLE` 或 `BIFROST_GITHUB_CA_BUNDLE`，避免用 `BIFROST_UNSAFE_SSL` 全局关闭校验。

## Client 直连 Admin API

先查 `bifrost client target list`。新目标需在目标机开启 Admin Remote Access，优先使用 HTTPS。以下以 `devbox` 为例，按需添加目标和登录。

```bash
bifrost client target add devbox --url https://devbox.example.com:8443
bifrost client target login devbox
bifrost client --target devbox traffic list
bifrost client --target devbox rule list
```

- 多目标显式传 `--target`，后续命令始终保留 Client 前缀。非交互登录用 `--password-stdin`。401 重新登录，403、网络错误或命令不支持时说明原因，不得改走本机数据目录或自动降级到 Remote Invoke。
- 可查流量、管理规则、配置和 `policy`。Client 的 `status` 返回远端概览，字段与本机不同。启停服务、系统代理、CA、AI 和 IM 等本机操作不走 Client。

## 代理与访问范围

流量查询、运行时配置、路由策略和 IM Gateway 需要运行中的服务。本机规则、变量和脚本可离线管理。

- 普通 `start` 沿用系统代理设置，新配置默认开启。无需接管系统流量时用 `bifrost start --no-system-proxy`。变更 `system-proxy`、会写入 shell 配置的 `cli-proxy`、CA 信任或对外开放端口前，确认用户授权和影响范围。
- HTTPS 只有 CONNECT 时，先查 `ca` 信任与 `config show --section tls`。仅对需要的域名或应用启用解包，检查规则、域名、应用和 IP 策略的优先级。`--unsafe-ssl` 会跳过上游证书校验，无法代替客户端信任 CA。
- `start --https` 开启 HTTPS 代理监听，`start --vpn` 同时开启 HTTPS、Shadowsocks、Trojan、Hysteria 2、TUIC 和 WireGuard。核对 `--vpn-bind` 和 `account` 认证，监听器公有 CA 或指纹查 `account certificates`。限制远程管理只走专用 HTTPS 监听用 `admin remote enable --https-only`。这些监听选项与 HTTPS 流量解包相互独立。
- `whitelist` 管理来源 IP。用 `config connections`、`config performance`、`config memory` 和 `metrics` 排查连接与资源，用 `keep-awake` 管理本机 macOS 防休眠，`app` 管理桌面端。

## 规则和路由策略

- 普通规则用 `rule`，团队规则用 `group rule`，配合 `value` 和 `script`。按需查[规则语法](https://github.com/bifrost-proxy/bifrost/blob/main/docs/rule.md)和[脚本接口](https://github.com/bifrost-proxy/bifrost/blob/main/docs/scripts.md)。`script run` 使用模拟输入。修改后查 `rule active`，用经代理的测试请求和 `traffic list --has-rule-hit true` 核对命中与实际响应。
- 临时对照用 `port bind`，绑定端口采用 Default 加指定规则，和主端口共享流量库。用 `--listener-port` 区分流量，完成后销毁本次创建的临时端口。批量迁移用 `import` / `export`，云同步用 `login` / `sync`。
- 分享用 `rule share` 生成链接，对最终完整 URL 执行 `bifrost rule verify '<URL>' --json`。仅在退出码为 0 且 `valid=true` 时交付，改动后重新生成和校验。离线校验不证明业务请求已命中。
- 加密监听的路由策略用 `policy`。从 `policy show` 取出 `document` 和 `revision`，对完整候选文档执行 `policy validate`、`policy diff`。
  - `policy publish` 发布整份文档，`policy put` 新增或替换单个完整实体，`policy rollback` 恢复历史版本。三者都带读取时的 `--revision`，版本冲突时重读最新文档，合并变更后再校验。
  - 用 `policy explain` 预测决策，`policy stats` 核对实际计数，`policy history` 查可回滚版本。

## 流量排查

- 查已有流量用 `traffic list`，等待新请求用 `capture wait`。按时间窗过滤用 `bifrost search --latest 5m --format json`，无关键词时显式指定 JSON 可避免进入交互模式。列表和搜索按请求时间倒序，`--path` 匹配字面子串。判断结果是否完整时检查扫描和返回上限，`--max-results` 优先于 `--limit`。
- `--host` / `--domain` 筛选目的地。查页面触发的第三方请求用 `bifrost search example.com --req-header --latest 5m` 找候选，再按需用 `--include req-headers` 核对 `Referer` / `Origin` 的主机名，排除同站目的地。
- 按 ID 用 `traffic get`，批量用 `--ids`，按需取正文。`--super-performance-mode` 仅在内存保留流量元数据和指标，不采集正文或帧。缺进程信息时检查 `--process-attribution` 和 `processInfo` 规则。
- JWT / Cookie 状态用 `traffic auth-status`。`traffic export`、详情和搜索附加字段可能包含凭据与个人信息，分享前脱敏。`traffic replay` 会真实发请求，先确认目标和写入副作用。

## IM、Agent 和语音

- 飞书 / Lark、微信用 `im provider` 交互授权，非交互配置显式指定 `--runner`。用 `im provider capabilities <ID>` 查消息类型，`im target` 管理收件人，`im route` 配置事件路由。`im send` 省略目的地会发给 owner，发送前确认授权与收件人，发送后核对逐项回执，`partial_success` 只代表部分成功。
- 在 IM 对话创建定时任务时只用运行时注入的可信 provider 和目的地。先用 `im schedule preview <ID> ... --format json-pretty`，展示任务、时区、Runner、目标和未来三次运行时间。用户明确确认后以相同参数 `im schedule add`，带稳定的 `--idempotency-key`。
- `agent run` 启动任务，`agent guide` 引导进行中的任务。转写、字幕、说话人区分查 `ai asr`，语音输入、词表和唤醒查 `ai voice`。
