# 联网 Manager 权限与迁移

## 影响和使用

联网 Manager Provider 通过 `agent_config.security_mode` 区分三档安全模式，默认保留个人/团队 Owner 的正常 Agent Manager 体验：

- **`owner_manager`（默认，完整 Owner Manager 模式）**：已验证的 Owner 本人保留常规 Agent Manager 自由对话、Worker 派发、定时任务、回调续跑与 Mailbox 能力；非 Owner / 不可信私聊入站仍按 `non_owner_dm_policy`（默认拒绝或自动建隔离群）与已授权插件声明的通道指令处理，普通成员无法越权进入 Owner 的通用 Agent 会话。
- **`workspace_scoped`（工作区受控模式）**：面向「Manager 自身工作目录内自由读写，越界外部路径与跨目录操作受策略/沙箱控制」的中间安全档位。
  - **Manager 与 Worker 沙箱收紧**：对已验证 Owner 的正常回合（含私聊/群聊、定时任务唤醒、Worker 回调续跑、队列续跑及受管 Worker 执行），运行时强制将外部 Runner 沙箱收紧为 `sandbox = "workspace-write"` 且 `danger_full_access = false`，确保 Manager 自身 workspace 目录内完全可读写，同时阻止越权直接写入外部目录。
  - **外部目录白名单（`agent_config.workspace_allowed_paths`）**：可选显式配置允许访问或派发 Worker 的外部绝对目录列表（校验必须为绝对路径、禁止 `..` 路径穿越、自动去空白与去重），运行时自动合并到 Runner 的 `add_dirs` 与 `allow_work_dirs`。
  - **跨目录 Worker 派发校验**：`POST /api/im-gateway/manager/tasks/spawn` 派发本地 Worker 时，规范化校验目标 `work_dir` 必须位于 Manager 自身 workspace 目录（含 `worktrees/` 子目录）或 `workspace_allowed_paths` 白名单目录内；超出范围时返回 `403 Forbidden` 并给出通过 Provider 表单或 CLI `--workspace-allowed-path` 放行的明确指引。
  - **非 Owner 边界不变**：非 Owner 回合继续保持现有 `read-only` 强制收紧与 Owner 审批门控，禁止非 Owner 修改 `AGENTS.md` / `MEMORY.md` / `USER.md`。
- **`strict_application`（严格受限应用模式）**：显式开启后，联网微信/飞书 Manager 入口切换为独立受限 `Inbox`，默认仅处理已授权插件在 `manifest.json` 中声明的业务指令；开发与管理能力需 Owner 在本机控制台显式授予临时有效期。旧模型会话、消息队列和未确认的高权操作不会作为授权来源。

| 入口 | 可做的事 | 必要条件 |
| --- | --- | --- |
| 应用 | 插件 `manifest.json` 的 `channel` 字段声明的只读报表与审批草稿/确认指令（例如家庭积分、阅读记录等）。多实例加实例名 | 必须有对应本人成员授权。飞书非 Owner 必须允许私聊。共用插件动作服务、QuickJS 实例库、审批和消息回执 |
| 开发 | 开发创建 books、开发查看 books main.js、开发写入 books main.js 后换行给出完整文件、开发检查 books、开发测试 books | 本机临时授予 Owner 指定项目。仅 manifest.json、main.js、view.js、tests.json，每次写入最多 32 KiB。项目仅在本次授权内存活，撤销时放弃。无自动安装、授权或发布 |
| 管理 | 本机选择具体通道并授权，绑定账号在该通道单独私聊「绑定管理」，两分钟内在本机刷新并确认。随后可发送 `执行管理 ["--version"]` 或 `停止任务 wt_xxx` | 只确认自己发起的绑定。确认后该通道的本人可用全部已登记的 L0–L4 操作，无分级逐次审批。仅提议停止任务的未验证会话仍需在本机逐次批准 |

## 主体与操作

一个 Provider 实例代表一个明确的账号入口。管理页展示通道类型、实例标识、脱敏账号、角色、个人授权生效状态和有效期。执行用当前配置的完整账号标识核验，短哈希仅用于展示。用户可以把两条通道显式绑定到同一插件成员，但系统管理授权始终分开。关闭 Owner 认证、未绑定、换绑或删除重建时不继承旧权限。撤权或超时后重新绑定。恢复连接更换了进程或收件管道时，旧私聊不能使用新管道，需要重新授权。当前状态反映服务端授权，不能替代每次请求的实时验真。

只有可信本机操作和当前通道已确认的 Owner 本人可以直接发起高权操作。管理模式可以直接执行开发类 CLI，无需切到限定项目的开发角色。L0 公开信息，L1 已授权的插件业务，L2 隔离开发，L3 管理及敏感读取，L4 删除、数据导出、系统变更等。分级用于提示和审计。原有操作本身的确认参数、业务审批和操作系统权限仍有效。全部命令及 MCP 限制见[操作矩阵](./cli-operation-matrix.md)。

- 明确指令由本人以一组字符串参数发送，不含可执行文件名。只在安装了主 CLI 分类器的独立 bifrost 进程执行。主进程固定可执行文件、当前数据目录和管理端口，按实际解析出的参数校验，不通过 Shell 拼接。拒绝重定向全局目标、内部进程和未知命令。每次执行只返回操作 ID、分级和状态。命令不读取交互输入，不转发输出或错误。请勿在 IM 输入密钥。需交互、查看原始输出、涉及凭据或长时运行的操作请直接使用可信本机终端。超过 60 秒未确认成功，不自动重试。撤权阻止后续启动，不能撤回已发生的操作。
- 管理请求限原始私聊文本，要求可验证的发送时间和消息 ID。每次授权最多消费 2048 条管理消息，重复 ID 和超过两分钟的消息拒绝。审批停止任务绑定具体本机任务快照和运行句柄。审批、确认私聊和撤销均校验最新授权版本。主进程复验连接代次和完整主体后，在同一临界区消费消息并启动操作。独立 IM 进程使用单独的进程能力联络主进程，通用 Runner 令牌无效。
- 本人身份不会下放给插件、其他成员、普通 MCP、模型、子任务或定时任务。普通 stdio MCP 只开放公开组件及有凭据的插件操作。委托凭据不可用来访问管理 API。插件 owner 是独立的生命周期凭据，不能作为 MCP 成员身份。CLI 和服务端需同步升级。
- 远程查询权只覆盖状态和结构化元数据，不能代理任意管理 HTTP。读取抓包正文和请求头等内容要求已配对的主机执行及文件读取权限。没有专用授权就拒绝，不接受调用方的等级声明。

开发和管理仍能使用原有业务授权。配置入口为本机浏览器的 AI 中心 → Agent Manager → 权限与审批。需要有效事件连接、启用的 Manager 和受信任的 Owner 配置。已授权操作还需要启用全局 IM Agent。普通插件、模型和 IM 文本均不能在这里授权自己。控制台只接受本机 HTTP 回环的管理端信任边界，不开放 LAN、独立应用、远端 HTTPS 或代理访问。应保护本机 OS 帐户，不能将该端口反向代理给不可信调用方。具有宿主机同用户权限或完整本机 Admin 权限的程序在信任边界内。

## 强制点与限制

- 真实传输的事件管道在通用事件循环之前分流。按 Provider 代次、实际身份、消息类型、来源和服务端授权的交集执行。收件人由通道决定。插件按现有成员、角色、集合和确认规则执行，不能授予开发或管理能力。家庭审批和高危系统操作审批相互独立。
- 应用与受限开发管道不构建模型请求，不载入 app-server/exec、其他 Runner、MCP、浏览器、Shell 或历史线程。未知请求拒绝。旧连接不能热切到其他模式。联网 Manager 拒绝模拟注入、Worker 派发或接管、任务写操作、定时 Manager 脚本预检和自动唤醒、回调续跑和队列续跑。停止受管任务只针对执行时的本机异步执行句柄和数据库中完全相同的快照，不能承诺终止脱离宿主的外部进程。
- Direct、未接入事件的独立本机自动化、系统级管理 API 和其他 CLI 仍属于原有受信任运维能力。它们不会获得本控制台的授权。关闭连接或更换身份使旧代次失效。生产迁移不应把隔离项目复制到用户工作目录或把管理密钥交给插件。
- 参考 [Codex 权限](https://developers.openai.com/codex/permissions/)、[配置](https://developers.openai.com/codex/config-reference/) 和 [app-server](https://developers.openai.com/codex/app-server/)。核对 0.180.0 生成的 v2 与实验 v2 TurnStartParams。实验 permissions 与 sandboxPolicy 不能组合。普通 readOnly 仍能执行命令并读取邻目录。即便命令沙箱生效也不代表宿主 MCP 已隔离，因此不启用受限模型回合。
- 当前开发支持仅 macOS 独立 bifrost CLI 和 /opt/homebrew/bin/codex 的 0.180.0 版本。每份开发授权单独创建 0700 临时目录、HOME、CODEX_HOME 和项目。固定调用 codex sandbox -P bifrost-dev，:minimal 和宿主 CLI 仅可读，项目可写，网络关闭。自检要求项目读写成功、同级文件读取和写出失败、拒绝连接已验证监听的本机端口。子进程清空继承环境，文件内容通过 stdin，受限命令最长 15 秒，输出上限 64 KiB。不返回命令 stderr、宿主路径和原始脚本执行报告。其他平台、版本及自检失败时不提供开发，无全权降级。撤权前已启动的项目操作可能在临时目录内执行到超时，失效结果不会交付。
- 连接内与跨重启防重放、临时授权快照与审计日志通过独立的 `SecurityStore` 仓储接口持久化到 `im_manager.db`（`im_manager_security_grants`、`im_manager_security_audit`、`im_manager_security_replay`），便于未来云化切换 Postgres 或外部数据库。防重放按消息 ID 摘要落库并在每次校验时淘汰超过 120 秒 TTL 的过期记录（窗口内活跃上限 2048 条），超窗自动回收容量，消除只增不减导致的 Owner 永久自锁风险；重启后保留审计记录与 120 秒内活跃防重放记录，内存态隔离开发目录重启自动降级为应用模式并记入审计。配置有效期 60 到 3600 秒，停止提议最多 8 项且最长两分钟，配置变更会清空待审批。

## 控制台协议

同源 GET /_bifrost/api/im-gateway/manager/security?providerId=... 返回 channel、providerId、version、serverTime、owner、verified、pairing、effective、mode、project、expiresAt、sandbox、pending 和 audit。时间为毫秒。POST 同一路径须带当前管理 CSRF 和 JSON 的 providerId、version、op。configure 需要 mode，临时授权带 ttlSeconds，development 额外带 project。revoke 无参数。bind 携带当前 pairing.id 作为 id。approve 或 reject 只带待审批 id。禁止传主体、收件人或指令。成功返回新快照，409 需人工刷新复核。未配置 Owner 仅应用。

验证见 [真实场景](../human_tests/manager-security.md)。受限命令测试可用已构建的独立 CLI 路径设置 BIFROST_TEST_ISOLATED_CLI，运行 `cargo test -p bifrost-admin --lib verified_native_manager_turn -- --ignored`。不需要模型或 IM 帐号。
