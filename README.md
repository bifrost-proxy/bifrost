

https://github.com/user-attachments/assets/faf0050c-1479-49e1-b20d-694f2a82f49b

# Bifrost

<p align="center">
  <strong>高性能 HTTP/HTTPS/SOCKS5 代理服务器</strong>
</p>

<p align="center">
  <a href="https://github.com/bifrost-proxy/bifrost/actions"><img src="https://github.com/bifrost-proxy/bifrost/workflows/CI/badge.svg" alt="CI Status"></a>
  <a href="https://github.com/bifrost-proxy/bifrost/releases"><img src="https://img.shields.io/github/v/release/bifrost-proxy/bifrost" alt="Release"></a>
  <a href="https://github.com/bifrost-proxy/bifrost/releases"><img src="https://img.shields.io/github/downloads/bifrost-proxy/bifrost/total" alt="Downloads"></a>
  <a href="https://github.com/bifrost-proxy/bifrost/blob/main/LICENSE"><img src="https://img.shields.io/badge/license-MITNC--1.1-blue.svg" alt="License"></a>
</p>

> Language: **中文** | [English](README.en.md)
>
> · [Documentation site](https://bifrost-proxy.github.io/)

Bifrost 是一个用 Rust 编写的高性能，AI 友好的代理服务器，灵感来源于 Whistle。它提供请求拦截、规则修改、TLS 拦截、脚本扩展、流量查看、请求重放以及 Web UI 管理能力。

飞书机器人支持读取富文本、卡片、合并转发和引用附件。各消息类型可读字段及平台限制见[飞书消息类型兼容矩阵](design/feishu-message-read.md)。

工具箱中的[跨通道视图预览](design/ui-preview.md)可把同一份 ViewSpec JSON 渲染为网页、飞书卡片、微信高清 PNG 和纯文字。支持编辑、调序和本地审批演示，无需配置 IM 账号或安装 OpenUI。

## 快速开始

安装 CLI；在 macOS 和 Windows 上同时自动安装桌面 App：

方法一：使用脚本安装

macOS / Linux / Git Bash：

```bash
curl -fsSL https://raw.githubusercontent.com/bifrost-proxy/bifrost/main/install-binary.sh | bash
```

Windows PowerShell：

```powershell
irm https://raw.githubusercontent.com/bifrost-proxy/bifrost/main/install-binary.ps1 | iex
```

该脚本始终安装 CLI，并在 macOS / Windows 上自动安装同版本桌面 App；Linux 等暂未提供桌面安装包的平台保持 CLI-only。若只需要 CLI，可用 `--no-desktop`（Bash / Git Bash）或 `BIFROST_INSTALL_AUTO_DESKTOP=0`（Bash / PowerShell）跳过桌面端。脚本随后还会安装并信任 CA 证书、安装所有 Bifrost AI skills，并以后台服务启动 Bifrost；安装完成后可直接访问管理端。
Bash 与 PowerShell 安装脚本都会自动探测 GitHub 直连和内置镜像源，优先使用最快可用的 release 下载地址；受限网络中也可通过 `BIFROST_GITHUB_MIRROR` 指定优先镜像。Windows PowerShell 脚本会把安装目录加入当前会话和 Windows 用户 `Path`；Git Bash 脚本在 Windows 下也会同步写入 Windows 用户 `Path`，新打开的 PowerShell/CMD 可直接执行 `bifrost`。

安装指定版本

macOS / Linux / Git Bash：

```bash
curl -fsSL https://raw.githubusercontent.com/bifrost-proxy/bifrost/main/install-binary.sh | bash -s -- --version v0.0.96
```

Windows PowerShell：

```powershell
$installer = irm https://raw.githubusercontent.com/bifrost-proxy/bifrost/main/install-binary.ps1
& ([scriptblock]::Create($installer)) -Version v0.0.96
```

方法二：使用 npm 安装

```bash
npm i -g @bifrost-proxy/bifrost
```

更多安装方法：[`docs/getting-started.md`](docs/getting-started.md)

检查代理：

```bash
bifrost status
```

启动后访问管理端：

```text
http://127.0.0.1:9900/_bifrost/
```

浏览器也可直连[独立 HTTPS 管理端口](docs/client-admin.md)，例如 `https://admin.example.net:9443/_bifrost/`。默认关闭。配置专用证书和管理密码，使用 `bifrost admin remote enable --https-only` 仅授权 HTTPS 远程管理。

## 设备可用性检查

手机、平板或另一台电脑配置代理前，优先打开 Web UI 的 `Settings -> Certificate -> Availability Check`。选择当前电脑的局域网 IP 后生成二维码或链接，用目标设备访问即可自动检查三件事：

- 该设备是否已被 Bifrost 代理访问控制允许。
- 设备是否能访问 Bifrost 的探针端口。
- 当前浏览器是否已经信任 Bifrost CA 签发的 HTTPS 证书。

检查通过后，页面会显示可点击复制的代理地址 `<局域网 IP>:<端口>`，也可以打开代理二维码继续配置。若检查失败，页面会按 iOS/Android 给出下一步：安装 CA、iOS 进入 `设置 > 通用 > 关于本机 > 证书信任设置` 开启完全信任，或到管理端批准该设备的代理访问。

## 本地插件中心

从工具箱或 AI 中心打开插件中心。使用 `bifrost plugin init` 初始化本地管理凭据，再用 `bifrost plugin install <目录>` 安装插件。一个 QuickJS 动作可由声明式页面、隔离的 React 视图、CLI 和已授权的 Agent 调用。见[可复制的调色室示例与开发指南](examples/plugins/README.md)和[签名分发、版本回滚与凭据恢复](examples/plugins/lifecycle/README.md)。

[家庭积分示例](examples/plugins/family/README.md)演示记录与字段权限、跨会话任务委托，以及孩子申请、家长审批和追加补偿。

开发指南还包括[结构化集合](examples/plugins/records.md)、[空间成员与 Skills](examples/plugins/identity.md)及[事件与异步任务](examples/plugins/async.md)。

## 和AI集成

```bash
# 安装内置全部 Agent Skills（bifrost、bifrost-browser-use、bifrost-computer-use）到标准 Agent 目录
bifrost install-skill -y

# 同时自动探测并注册本机 Coding Agents（Codex/TraeX/TRAE IDE/Claude Code/Cursor/OpenCode）的 Bifrost MCP 服务
bifrost install-skill -y --with-mcp
# 或单独管理本机 Agent MCP 注册（默认 --mode repl，支持 --dry-run / --uninstall / --json）
bifrost install-mcp
```

## 特性说明

![network.png](assets/network.png) <img width="1500" height="783" alt="image" src="https://github.com/user-attachments/assets/44062a96-47f3-481b-a2b6-e1bda9b3fda9" />
![scripts.png](assets/scripts.png)
![rules.png](assets/rules.png)
![replay.png](assets/replay.png)
![metrics.png](assets/metrics.png)

- 高性能代理内核：基于 Tokio + Hyper，支持高并发与连接复用
- 多协议支持：HTTP/1.1、HTTP/2、HTTP/3、HTTPS、SOCKS5、Shadowsocks（TCP/UDP）、Trojan（TCP/UDP）、[Hysteria 2、TUIC v5、WireGuard 入口](docs/rules/proxy-setup.md)（TCP/UDP）、WebSocket、SSE、gRPC
- Hysteria 2 可选[同端口 HTTP/3 静态页面](docs/rules/proxy-setup.md#hy2-http3)。在[协议监听](docs/rules/policy-center.md)中按需检查 Hysteria 2 和 TUIC 的本机握手、认证与 TCP/UDP 回包。
- 设备与私网管理：通过 [`bifrost device`](docs/cli.md#设备管理) CLI 或[策略中心「设备与账号」](docs/rules/policy-center.md)统一管理代理与 WireGuard 配对设备、一键导出原生 sing-box `.bpf` 配置，并按方向热更新私网端口 ACL。
- [分流与恢复](docs/rules/routing.md)支持订阅离线重启、热更新保留自动出口及 WebSocket 分流。
- TLS 拦截能力：支持 CA 证书生成、按域名动态签发证书、按规则选择拦截/透传，并可对单条上游 HTTPS 规则显式允许不安全证书
- 规则引擎：支持路由、请求/响应改写、注入、延迟、限速、Mock、脚本处理
- 管理界面：内置 Web UI，支持规则编辑、流量查看、脚本管理、请求重放
- 网络请求列表支持自定义列。点击工具栏的「列设置」或右键表头，勾选显示列，拖动手柄或表头调整顺序。拖动表头右边缘调整列宽，双击边缘还原单列宽度。布局保存在本地，点击「恢复默认」可重置全部列。
- 流量重连：统计、增量查询与推送消息提供可选 `database_epoch`，用于识别替换后的数据库并重新获取流量；普通重启保留身份，兼容旧版消息。详见 [`design/traffic-db-startup-resequence.md`](design/traffic-db-startup-resequence.md)
- 流量恢复与清理：旧备份导致已确认的请求序号回退时，Web UI 会重新读取流量；数据库清理失败时，API 返回错误并保留关联数据与连接状态。
- Breakpoint：支持在 Web UI 中暂停命中 `breakpoint://request` / `breakpoint://response` 规则的 HTTP request/response，编辑 headers/body 后继续；详见 [`docs/breakpoint.md`](docs/breakpoint.md)
- 资源风险告警：Performance 页与 `/_bifrost/api/system/memory` 会显示 body/ws 文件 writer 占用及接近句柄上限的告警状态
- 脚本沙箱：基于 QuickJS，支持 `reqScript`、`resScript`、`decode`

## 开发初始化

克隆仓库后，先执行一次 Git hook 初始化：

```bash
bash scripts/setup-git-hooks.sh
# 或
make setup
```

这会为当前仓库写入本地 `core.hooksPath=.githooks`，即使机器上配置了全局 `hooksPath`，后续 `git commit` 也会优先执行仓库内的 `.githooks/pre-commit`。默认 pre-commit 会检查工作区格式、桌面端 Tauri 格式，以及 `cargo clippy --workspace --all-targets --all-features -- -D warnings`。

## 用不习惯 CLI？想要使用桌面端 APP？

桌面端适合日常抓包、查看流量、编辑规则和更新 Bifrost，不需要先记住 CLI 命令：

1. 打开 [GitHub Releases](https://github.com/bifrost-proxy/bifrost/releases)。
2. 选择最新版本的 `Assets`。
3. macOS 下载与你芯片匹配的 `.dmg`，Apple Silicon 选择 `aarch64-apple-darwin`，Intel Mac 选择 `x86_64-apple-darwin`。
4. Windows 下载 `.msi`，普通 x64 电脑选择 `x86_64-pc-windows-msvc`，ARM 设备选择 `aarch64-pc-windows-msvc`。
5. macOS 打开 `.dmg` 后把 `Bifrost.app` 拖到 `Applications`，Windows 双击 `.msi` 按向导安装。
6. 启动 Bifrost 后等待桌面端完成内置代理后端启动；首次启动会异步检查并安装 Bifrost CA。

如果你希望桌面端也安装命令行能力，打开桌面端 Settings，在 `Desktop Proxy Core` 中点击 `Install CLI & Skills`。详细教程见 [`docs/desktop.md`](docs/desktop.md)。


## 基本用法摘要

常见命令：

```bash
# 查看状态
bifrost status

# 停止服务
bifrost stop

# 管理端远程访问与鉴权（Web UI）
bifrost admin remote status
bifrost admin remote enable
bifrost admin passwd
bifrost admin revoke-all

# 查看流量
bifrost traffic list
bifrost traffic search "keyword" --method POST --host api.openai.com --path /v1/responses
bifrost search "keyword" --req-header
bifrost search "keyword" --res-body

# 添加规则
bifrost rule add local-dev --content "example.com host://127.0.0.1:3000"

# 编辑全局默认规则，主端口和所有临时端口都会自动生效
bifrost rule update Default --content "internal.example.test dns://10.0.0.53"

# 本机优先 Computer Use & Browser Use（无需启动代理守护进程或 Relay；支持 --device 切换远端设备）
bifrost computer status
bifrost browser status
bifrost repl --docs all
bifrost mcp          # 默认精简 8 工具模式（list_devices / REPL / status / remote_file / remote_exec / remote_job）
bifrost install-mcp

# 权限体检、一键引导（含本机 Agent MCP 注册）与兼容远端命令
bifrost remote doctor
bifrost remote setup --open --launch-browser --install-agents
bifrost remote computer --local status
bifrost remote browser --local status
bifrost remote mcp
```

macOS 的 Computer Use 由 Helper 在目标窗口显示细发光边框和虚拟光标。识别到左上角三个标准按钮时，按钮位置会显示 Bifrost 青绿色胶囊。实体或虚拟光标靠近时，胶囊会让出按钮。这是本地操作提示，不会启动屏幕共享。

同一数据目录的最后一个宿主退出后，Helper 会等待约 3 秒，方便重启时接续。仅从 CLI 启动且没有宿主接管时，空闲 5 分钟后退出。已有操作会有收尾时间。用 `bifrost remote setup --launch-helper` 重新启动。旧版 Helper 需要通过 `bifrost remote setup --install-helper --launch-helper` 更新，macOS 可能要求重新授权。

浏览器后台悬停会发送 DOM 事件并保留当前活动页。返回 `status: "partial"` 和 `hovered.css_hover: "unsupported"` 时，仅依赖 CSS `:hover` 的菜单不会展开。若需要这类菜单，请显式激活目标页后再悬停。

后台拖动也只派发 DOM 事件。收到 `status: "partial"` 和 `dragged.native_drag: "unsupported"` 时，先检查网页是否已处理事件。需要拖动原生滑块或选择文字时，请显式激活标签页再操作。

**在浏览器中局部编辑文本**

假设测试页的 `#field` 内容为“甲 CUA 乙 CUA 丙”。从 `bifrost browser tabs` 获取目标页 ID 并赋给 `TAB_ID`，用相邻文本定位第二个 CUA，再向当前选区输入。

```bash
bifrost browser select-text --tab-id "$TAB_ID" --selector '#field' --text CUA --prefix '乙 ' --suffix ' 丙'
bifrost browser type-text --tab-id "$TAB_ID" 'Bifrost'
```

匹配必须唯一。添加 `--selection-type cursor_before` 或 `cursor_after` 可改为在匹配文本前或后插入。REPL 方法为 `browser.selectText`，MCP 工具为 `browser_select_text`，需要控制权限和目标来源的写入许可。有关后台操作和标签页回收，见[自动化设计](design/remote-computer-browser-use.md)。

搜索命令补充说明：

- `bifrost search` 与 `bifrost traffic search` 等价
- `traffic list` 和搜索默认按请求时间倒序，同时间戳按序号倒序；最新匹配优先，`--limit` 默认 50，搜索的 `--max-results` 显式覆盖 `--limit`
- 基础过滤支持 `--method`、`--host`、`--path`、`--status`、`--protocol`；path 是字面子串，`%`、`_` 不作为通配符
- `--req-json/--res-json` 支持根 `$`、点路径、数组下标与 `[*]`；非法路径、时间、header 等值表达式和 include 名称直接报错
- `--latest 5m` 表示最近 5 分钟，不是只取一条；无关键词的结构化输出可直接使用过滤条件，不进入 TUI
- `traffic get --ids ID1,ID2` 默认 NDJSON；显式 `--format json-pretty` 返回格式化的 `{"results":[...]}`
- 搜索范围支持 `--url`、`--req-header`、`--res-header`、`--req-body`、`--res-body`
- 兼容别名：`--headers` 会同时搜索请求头和响应头，`--body` 会同时搜索请求体和响应体

规则示例：

```txt
example.com host://127.0.0.1:3000
api.example.com reqHeaders://x-debug=1&x-env=ppe&x-use-ppe=1
chatgpt.com http3://
internal-api.example.test https://10.37.102.138:8080 upstreamUnsafeSsl://true
```

`reqHeaders://` 与 `resHeaders://` 的单行内联值可用 `&` 分隔多个 Header；若 Header 值本身包含字面 `&`，请使用 JSON 对象或 Values 块的每行一个 Header 写法。

`Default` 是 Bifrost 自动创建的全局默认规则，始终启用且列表置顶。它不能删除、停用、重命名或同步到远端，但内容可以编辑；适合放统一 DNS、通用 header、TLS 兜底等所有端口都需要共享的配置。详见 [`docs/rule.md`](docs/rule.md#10-全局默认规则-default)。

### 多台云设备复用远程配对

在同一用户的各台控制端上，将 `BIFROST_REMOTE_DIR` 指向 NAS 上同一个私有目录（不存在时会自动按 `0700` 创建；若路径不可用或权限不安全，将输出 warning 并降级回默认本机数据目录）。先在一台设备执行一次 `bifrost remote conn up <配对码>` 并在被控端批准，其他设备设置同一变量后就能执行 `bifrost remote conn status`。无需在控制端执行 `bifrost login`。使用自建 Relay 时，两台设备都传入相同的 `--relay-url`。

```bash
export BIFROST_REMOTE_DIR="$HOME/nas/bifrost-controller"
```

目录需要支持跨机文件锁和原子替换，建议使用权限 `0700`，各设备使用相同的用户映射。所有可访问该目录的设备共用控制端身份，断开授权会影响所有设备。账号、被控端身份和本地任务记录不共享。未设置时沿用原路径，不自动迁移既有配对。详见[控制端共享目录](design/remote-controller-directory.md)。

## 文档索引

- 文档总览：[`docs/README.md`](docs/README.md)
- 项目概览：[`docs/overview.md`](docs/overview.md)
- 安装与启动：[`docs/getting-started.md`](docs/getting-started.md)
- CLI 详细命令：[`docs/cli.md`](docs/cli.md)
- 桌面版安装与构建：[`docs/desktop.md`](docs/desktop.md)
- 规则语法：[`docs/rule.md`](docs/rule.md)
- [上游路由与恢复](docs/rules/routing.md)介绍自动切换，以及保存规则后如何判断主监听器是否已应用。
- 操作符说明：[`docs/operation.md`](docs/operation.md)
- 匹配模式：[`docs/pattern.md`](docs/pattern.md)
- 规则协议手册：[`docs/rules/README.md`](docs/rules/README.md)
- Scripts 模块与脚本开发：[`docs/scripts.md`](docs/scripts.md)
- Values 使用说明：[`docs/values.md`](docs/values.md)
- 请求重放说明：[`docs/replay.md`](docs/replay.md)
- Breakpoint 使用手册：[`docs/breakpoint.md`](docs/breakpoint.md)
- 项目结构与模块说明：[`docs/architecture.md`](docs/architecture.md)
- Agent Skill 安装说明：[`docs/agent-skill.md`](docs/agent-skill.md)

## 许可证

本项目采用 **MIT + No Capture License (MITNC-1.1)**（`SPDX-License-Identifier: LicenseRef-MITNC-1.1`）许可协议，详见 [`LICENSE`](LICENSE)。
