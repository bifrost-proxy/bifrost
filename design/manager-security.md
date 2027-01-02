# 联网 Manager 权限与迁移

## 影响和使用

启用事件连接的微信、飞书 Manager 默认走应用模式。原先发送自由文本、附件、群消息、斜杠命令或指定 Runner 即可进入本机 Agent 的工作流会改变。受限入口只处理已识别用户的私聊文本和经校验的插件决策。普通文本返回用法，无效事件不执行。旧模型会话、消息队列和未确认的高权操作不会作为授权来源。升级前请结束旧 Worker，检查原定时任务。不要通过切换 Direct、调试接口或修改连接配置来处理不可信消息。

| 入口 | 可做的事 | 必要条件 |
| --- | --- | --- |
| 应用 | 家庭积分 报表、家庭积分 申请兑换2分 阅读、家庭积分 待审批、阅读记录 报表。多实例加实例名，如「阅读记录 desk 报表」 | 必须有对应本人成员授权。飞书非 Owner 必须允许私聊。共用插件动作服务、QuickJS 实例库、审批和消息回执 |
| 开发 | 开发创建 books、开发查看 books main.js、开发写入 books main.js 后换行给出完整文件、开发检查 books、开发测试 books | 本机临时授予 Owner 指定项目。仅 manifest.json、main.js、view.js、tests.json，每次写入最多 32 KiB。项目仅在本次授权内存活，撤销时放弃。无自动安装、授权或发布 |
| 管理 | 本人私聊「停止任务 wt_xxx」，再到本机复核 | 仅同连接、同 Owner 主会话、本人收件、仍在本机运行的 Worker。不能停止远端、接管任务或任意进程。过期、重放、审批时任务已变化均拒绝 |

开发和管理仍能使用原有业务授权，两种临时权限互斥。配置入口为本机浏览器的 AI 中心 → Agent Manager → 权限与审批。需要有效事件连接、启用的 Manager 和受信任的 Owner 配置。已授权操作还需要启用全局 IM Agent。普通插件、模型和 IM 文本均不能在这里授权自己。控制台只接受本机 HTTP 回环的管理端信任边界，不开放 LAN、独立应用、远端 HTTPS 或代理访问。应保护本机 OS 帐户，不能将该端口反向代理给不可信调用方。具有宿主机同用户权限或完整本机 Admin 权限的程序在信任边界内。

## 强制点与限制

- 真实传输的事件管道在通用事件循环之前分流。按 Provider 代次、实际身份、消息类型、来源和服务端授权的交集执行。收件人由通道决定。插件按现有成员、角色、集合和确认规则执行，不能授予开发或管理能力。家庭审批和高危系统操作审批相互独立。
- 受限管道不构建模型请求，不载入 app-server/exec、其他 Runner、MCP、浏览器、Shell 或历史线程。未知请求拒绝。旧连接不能热切到其他模式。联网 Manager 拒绝模拟注入、Worker 派发或接管、任务写操作、定时 Manager 脚本预检和自动唤醒、回调续跑和队列续跑。停止受管任务只针对审批时的本机异步执行句柄和数据库中完全相同的快照，不能承诺终止脱离宿主的外部进程。
- Direct、未接入事件的独立本机自动化、系统级管理 API 和其他 CLI 仍属于原有受信任运维能力。它们不会获得本控制台的授权。关闭连接或更换身份使旧代次失效。生产迁移不应把隔离项目复制到用户工作目录或把管理密钥交给插件。
- 参考 [Codex 权限](https://developers.openai.com/codex/permissions/)、[配置](https://developers.openai.com/codex/config-reference/) 和 [app-server](https://developers.openai.com/codex/app-server/)。核对 0.180.0 生成的 v2 与实验 v2 TurnStartParams。实验 permissions 与 sandboxPolicy 不能组合。普通 readOnly 仍能执行命令并读取邻目录。即便命令沙箱生效也不代表宿主 MCP 已隔离，因此不启用受限模型回合。
- 当前开发支持仅 macOS 独立 bifrost CLI 和 /opt/homebrew/bin/codex 的 0.180.0 版本。每份开发授权单独创建 0700 临时目录、HOME、CODEX_HOME 和项目。固定调用 codex sandbox -P bifrost-dev，:minimal 和宿主 CLI 仅可读，项目可写，网络关闭。自检要求项目读写成功、同级文件读取和写出失败、拒绝连接已验证监听的本机端口。子进程清空继承环境，文件内容通过 stdin，受限命令最长 15 秒，输出上限 64 KiB。不返回命令 stderr、宿主路径和原始脚本执行报告。其他平台、版本及自检失败时不提供开发，无全权降级。撤权前已启动的项目操作可能在临时目录内执行到超时，失效结果不会交付。
- 未提供跨重启持久审计。每条连接只保留最近 50 条脱敏授权和操作记录，重启清空，版本用随机标识。配置 60 到 3600 秒，停止提议最多 8 项且最长两分钟，配置变更会清空待审批。

## 控制台协议

同源 GET /_bifrost/api/im-gateway/manager/security?providerId=... 返回 providerId、version、serverTime、owner、mode、project、expiresAt、sandbox、pending 和 audit。时间为毫秒。POST 同一路径须带当前管理 CSRF 和 JSON 的 providerId、version、op。configure 需要 mode，临时授权带 ttlSeconds，development 额外带 project。revoke 无参数。approve 或 reject 只带待审批 id。禁止传主体、收件人或指令。成功返回新快照，409 需人工刷新复核。未配置 Owner 仅应用。

验证见 [真实场景](../human_tests/manager-security.md)。受限命令测试可用已构建的独立 CLI 路径设置 BIFROST_TEST_ISOLATED_CLI，运行 `cargo test -p bifrost-admin --lib verified_native_manager_turn -- --ignored`。不需要模型或 IM 帐号。
