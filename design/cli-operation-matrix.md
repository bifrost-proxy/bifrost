# CLI 与 MCP 操作权限矩阵

## 身份和执行边界

操作 ID、风险、主体上限、资源范围、委托审批和审计标志统一取自 [bifrost-command](../crates/bifrost-command/src/operation.rs)。[CLI 入口](../crates/bifrost-cli/src/entrypoint.rs) 用 Clap 解析一次，按规范路径、真实参数来源和类型判定。登记表在 [registry.rs](../crates/bifrost-cli/src/operation/registry.rs)，参数和委托检查在 [operation.rs](../crates/bifrost-cli/src/operation.rs)。未知命令、工具和未登记子命令一律拒绝。解析和授权先于创建日志、检查更新、解析设备、读取凭据和分发操作。

| 调用方 | 可用范围 | 仍须满足 |
| --- | --- | --- |
| 本机直接运维 Direct | 已支持的 L0–L4 | 信任运行该进程的本机操作系统用户，保留原有身份校验、系统权限、目标授权、业务规则和命令确认选项 |
| 系统 Owner 本人 | 可信管理上下文中全部已支持的 L0–L4，包括 L2 开发与 L4 高危 | 服务端验证真人、绑定和会话有效性，核对明确请求和准确参数，防止重放，记录审计。操作分级不再要求逐次审批或切换模式 |
| 普通委托 | 公开帮助、版本、公开组件和 MCP 协议初始化 | 角色名、客户端标识、Provider 字段、环境、提示词、工具参数均不能签发 Owner 身份 |
| 插件成员或专用 Agent 租约 | 公开操作和向插件服务提交受限 L1 业务请求 | 每次请求由服务端复验凭据类型、实例挂载、权限、数据范围和业务审批，撤权或过期后禁止重试读取旧结果 |
| 已授权的隔离开发任务 | 宿主在受控项目内执行已批准的固定 L2 操作 | 沙箱和命令由宿主建立，普通 CLI 不接受自行声明的 Project 权限 |
| Worker 信箱 | 专用能力对应的 mailbox 和 report，或原任务专属回传流的 report | 限定到任务和父会话。不会获得 Manager 任务派发权，普通委托不允许 ask、stop、spawn 或任意转发 |

L0 仅为公开信息或协议入口。L1 受业务授权。L2 受隔离工程限制。L3 覆盖管理与敏感读。L4 包含高危变更、脚本、远程执行和数据导出。普通委托即便持有低级别令牌也不能执行任意同级命令。CLI 不消费通用审批字符串。需审批且没有可信审批通道时直接拒绝。分级不取代原生验证，插件独立审批和幂等键仍生效。

本机直接运维依赖操作系统用户边界。环境标记只能降权，被授予任意本机代码执行权并能清空环境的同一操作系统用户仍具有该用户的权限。不可授予普通 Agent 通用 Shell、可随意构造的 CLI 进程或本机管理凭据。宿主必须隔离不受信代码。失败时委托进程仅返回稳定操作 ID 或概括性错误，不写入调用者指定的日志目录。直接运维的授权和常规返回通过现有 tracing 输出操作 ID、等级和结果，不记录参数。提前退出和无日志模式不能依赖本机日志形成完整审计，服务端负责可信主体、会话与操作的持久审计。

## 远程执行与服务管理

- 远程配对仅获查询权限时，不能读取捕获的请求头、响应头和正文。敏感查询要求实际生效的 Shell 执行或交互授权以及文件读权限。目标未启用任何 Shell 策略时，申请的权限会收窄为查询，须以授权结果为准。
- 已独立授权的远程命令仍受目标 Shell 策略约束。宿主对管道和伪终端都移除远程传输进程的握手凭据和内部角色标记，保留调用者的委托限制。SSH 全信任仍等同于目标系统用户的代码执行能力，不应将其交给普通 Agent。
- 外部 Worker 直接启动和升级服务均被拒绝。需要升级时由本人通过受信管理入口提交，管理服务串行受理并在后台执行。进程角色标记不能充当本人的授权。

## 本人 IM 管理与普通 MCP

- 由本机 CLI 主进程注册纯分类回调。服务端只在已绑定的本人私聊管理会话内提交明确的 argv 数组，校验当前 Provider 连接、授权和事件，分类与执行使用同一数组。示例 `["-p","12345","traffic","clear","--yes"]` 分类为 `traffic.clear`。该数组本身不含身份，回调不会执行它。禁止把模型生成的文字当作本人请求。
- 回调排除空命令、内部进程、审批钩子、MCP、未登记的嵌套调用和混淆宿主端口或凭据目标的选项。只允许宿主指定一个前置端口。日志路径、全局目标覆盖、重复端口和自选中继不通过。Client 内层必须再次经过解析和现有 Client 能力检查。普通子任务、外部内容、插件、定时执行与 MCP 不继承本人权限。
- `bifrost mcp` 与 `bifrost remote mcp` 的 stdio 传输没有可靠的本人认证。两种兼容模式 `repl` 和 `full` 均仅发现和调用下表的 plugin 工具。不能通过旧 `--remote`、`--device`、`--target`、`--endpoint`、工具参数或批处理打开自动化与远程执行。原有通用工具只保留给显式注入执行器的受信宿主，普通 stdio 进程不创建该执行器。需要操作本机自动化时，可由本人直接使用原 CLI 或通过已认证宿主执行。旧的通用 stdio 自动化客户端须迁移。
- 每条 stdio JSON 行最多 1 MiB，最多 32 个并发请求。工具列表和调用均受策略约束，发现结果只说明可尝试的操作。插件返回按纯文本 JSON 传递，不写 PDF、不解释指令。未知字段、目标覆盖和身份注入被拒绝。业务 input 中同名字段是数据。
- 插件请求固定使用 `127.0.0.1` 的 `/_bifrost/api/plugins`，禁代理与重定向。成员 stdio 显式设置 `BIFROST_PLUGIN_PORT` 和 `BIFROST_PLUGIN_TOKEN`，Agent 由宿主注入端口和 `BIFROST_PLUGIN_AGENT_TOKEN`。委托 CLI 不接受端口覆盖或 Client 模式。无效 Agent 凭据不会回退到本机令牌。服务端须同步升级并按 `x-bifrost-delegated` 的 agent、member、mailbox 区分凭据类型，拒绝错用的根凭据。该头只能收窄权限。勿把本机 Owner 令牌交给 MCP 或 Worker。

| plugin.op | 操作 ID | 等级 | 范围 |
| --- | --- | --- | --- |
| components | plugin.components | L0 | 离线组件、渠道 |
| list | plugin.list | L1 | 成员目录 |
| describe | plugin.describe | L1 | 可见实例和 schema，不返回 React 源码 |
| view | plugin.view | L1 | 指定实例和视图 |
| skills | plugin.skills | L1 | 业务指导材料 |
| run | plugin.run | L1 | 实例、动作、记录、写入键 |
| approval | plugin.approval | L1 | 申请及独立审批，preview、request、list、approve、reject、cancel、execute、undo |

## 参数、默认动作及独立入口

- `--help`、`-h`、内置 help 与 `--version`、`-v`、`-V` 由 Clap 在解析期直接返回公开信息。无命令表示启动服务，归为 L4。普通委托禁用全部显式全局选项。专用信箱允许绑定回环主机和端口。Client、非本机设备、自动化目标和远程执行按 L4 处理。远程查询再按实际 CanonicalQueryCommand 判定。
- `traffic get` 的本机输出含头信息。默认搜索、搜索头或正文、内容过滤、交互搜索和附加内容返回均按 L4 处理，限定 URL 且不带敏感内容时才使用基础搜索级别。导出、清空及回放各自登记。
- 插件安装确认扩权升至 permission.change。修改访问授权、账户、TLS 信任和 VPN 配置按实际键升至 L4。定时任务带检查命令或脚本时按 script.exec 处理。Cookie 和存储按读取、写入、删除区分。截图落盘、指定下载目录、清理浏览器日志、获取网络正文均升至 L4。
- Clap 之前的 `__sandbox-worker`（script、repl）、`__tray`、`__cua-helper`（含 BifrostComputerUse 二进制名）、`__automation-host`、macOS 的 `__bifrost_proxy_snapshot` 和 `__bifrost_restore_dormant_proxy` 分别受脚本、配置、远程执行或系统代理策略限制。原有内部进程仍须执行自身的启动验证。
- IM 使用独立尾参数分发。公开帮助按原解析器识别，未知操作拒绝。下表列出普通操作，`owner-approval-hook` 是仅供本机的内部入口。

| IM 命令 | 操作 |
| --- | --- |
| provider list/get/status/capabilities/scopes、target list、history events/runs/messages、messages list、read、chat list/info/members、reaction/pin/route list、schedule list/logs | sensitive.read |
| provider add/update/enable/disable、owner-grants list/revoke/clear、security status/configure/bind/revoke/pending/approve/reject/audit | credential.manage 或 permission.change |
| target add/update | provider.manage |
| send、edit、forward、recall、reaction/pin add/delete | message.send |
| provider/target/route/schedule delete、messages clear、media download | data.delete 或 data.export |
| route add/pause/resume、schedule add/update/preview/pause/resume/run | script.exec 或 schedule.manage |

## 解析树登记

执行 `cargo test -p bifrost-cli --lib operation::tests -- --nocapture` 复核当前平台的命令路径、别名、全局参数与 MCP schema。新的路径必须先登记，否则测试失败。表中 group 需继续选择子命令，default 可缺省，leaf 为叶子，hidden 为隐藏入口，MCP 为受信嵌入工具。别名与原名使用相同解析结果。表中给出基础等级，实际参数可能按上文提升。部分系统代理辅助命令仅 macOS 构建包含。

| 路径或工具 | 别名 | 类型 | 操作 ID | 等级 |
| --- | --- | --- | --- | --- |
| `(default)` |  | default | `system.restart` | L4 |
| `plugin` |  | group | `public.help` | L0 |
| `plugin dev` |  | group | `public.help` | L0 |
| `plugin dev guide` |  | leaf | `public.help` | L0 |
| `plugin dev components` |  | leaf | `plugin.components` | L0 |
| `plugin dev new` |  | leaf | `project.new` | L2 |
| `plugin dev check` |  | leaf | `project.check` | L2 |
| `plugin dev test` |  | leaf | `project.test` | L2 |
| `plugin view` |  | leaf | `plugin.view` | L1 |
| `plugin init` |  | leaf | `credential.manage` | L4 |
| `plugin credential` |  | group | `credential.manage` | L4 |
| `plugin credential rotate` |  | leaf | `credential.manage` | L4 |
| `plugin credential recover` |  | leaf | `credential.manage` | L4 |
| `plugin release` |  | group | `plugin.install` | L3 |
| `plugin release keygen` |  | leaf | `credential.manage` | L4 |
| `plugin release pack` |  | leaf | `data.export` | L4 |
| `plugin release publish` |  | leaf | `data.export` | L4 |
| `plugin release list` |  | leaf | `sensitive.read` | L3 |
| `plugin release install` |  | leaf | `plugin.install` | L3 |
| `plugin backup` |  | leaf | `data.export` | L4 |
| `plugin history` |  | leaf | `sensitive.read` | L3 |
| `plugin rollback` |  | leaf | `data.restore` | L4 |
| `plugin restore` |  | leaf | `data.restore` | L4 |
| `plugin help` |  | leaf | `public.help` | L0 |
| `plugin list` |  | leaf | `plugin.list` | L1 |
| `plugin space` |  | group | `permission.change` | L4 |
| `plugin space list` |  | leaf | `permission.change` | L4 |
| `plugin space role` |  | leaf | `permission.change` | L4 |
| `plugin space unrole` |  | leaf | `permission.change` | L4 |
| `plugin space assign` |  | leaf | `permission.change` | L4 |
| `plugin space remove` |  | leaf | `permission.change` | L4 |
| `plugin space bind` |  | leaf | `permission.change` | L4 |
| `plugin space confirm` |  | leaf | `permission.change` | L4 |
| `plugin space unbind` |  | leaf | `permission.change` | L4 |
| `plugin space override` |  | leaf | `permission.change` | L4 |
| `plugin skills` |  | leaf | `plugin.skills` | L1 |
| `plugin describe` |  | leaf | `plugin.describe` | L1 |
| `plugin install` |  | leaf | `plugin.install` | L3 |
| `plugin create` |  | leaf | `config.manage` | L3 |
| `plugin mount` |  | leaf | `permission.change` | L4 |
| `plugin unmount` |  | leaf | `permission.change` | L4 |
| `plugin enable` |  | leaf | `config.manage` | L3 |
| `plugin disable` |  | leaf | `config.manage` | L3 |
| `plugin uninstall` |  | leaf | `plugin.uninstall` | L3 |
| `plugin records` |  | leaf | `sensitive.read` | L3 |
| `plugin approval` |  | group | `plugin.approval` | L1 |
| `plugin approval preview` |  | leaf | `plugin.approval` | L1 |
| `plugin approval request` |  | leaf | `plugin.approval` | L1 |
| `plugin approval list` |  | leaf | `plugin.approval` | L1 |
| `plugin approval approve` |  | leaf | `plugin.approval` | L1 |
| `plugin approval reject` |  | leaf | `plugin.approval` | L1 |
| `plugin approval cancel` |  | leaf | `plugin.approval` | L1 |
| `plugin approval execute` |  | leaf | `plugin.approval` | L1 |
| `plugin approval undo` |  | leaf | `plugin.approval` | L1 |
| `plugin jobs` |  | group | `permission.change` | L4 |
| `plugin jobs list` |  | leaf | `sensitive.read` | L3 |
| `plugin jobs preview` |  | leaf | `sensitive.read` | L3 |
| `plugin jobs grant` |  | leaf | `permission.change` | L4 |
| `plugin jobs revoke` |  | leaf | `permission.change` | L4 |
| `plugin jobs show` |  | leaf | `sensitive.read` | L3 |
| `plugin jobs approve` |  | leaf | `permission.change` | L4 |
| `plugin jobs undelegate` |  | leaf | `permission.change` | L4 |
| `plugin jobs cancel` |  | leaf | `task.manage` | L3 |
| `plugin events` |  | group | `permission.change` | L4 |
| `plugin events list` |  | leaf | `sensitive.read` | L3 |
| `plugin events subscribe` |  | leaf | `permission.change` | L4 |
| `plugin events unsubscribe` |  | leaf | `permission.change` | L4 |
| `plugin audit` |  | leaf | `sensitive.read` | L3 |
| `plugin run` |  | leaf | `plugin.run` | L1 |
| `app-icon-worker` |  | hidden | `data.export` | L4 |
| `auxiliary-worker` |  | hidden | `system.restart` | L4 |
| `start` |  | leaf | `system.restart` | L4 |
| `stop` |  | leaf | `system.restart` | L4 |
| `restart` |  | leaf | `system.restart` | L4 |
| `status` | st | leaf | `admin.read` | L3 |
| `rule` |  | group | `rules.manage` | L3 |
| `rule list` |  | leaf | `rules.manage` | L3 |
| `rule active` |  | leaf | `rules.manage` | L3 |
| `rule add` |  | leaf | `rules.manage` | L3 |
| `rule update` |  | leaf | `rules.manage` | L3 |
| `rule delete` |  | leaf | `data.delete` | L4 |
| `rule enable` |  | leaf | `rules.manage` | L3 |
| `rule disable` |  | leaf | `rules.manage` | L3 |
| `rule show` | get | leaf | `rules.manage` | L3 |
| `rule share` |  | leaf | `data.export` | L4 |
| `rule verify` |  | leaf | `rules.manage` | L3 |
| `rule sync` |  | leaf | `rules.manage` | L3 |
| `rule rename` |  | leaf | `rules.manage` | L3 |
| `rule reorder` |  | leaf | `rules.manage` | L3 |
| `rule validate` |  | leaf | `rules.manage` | L3 |
| `rule test` |  | leaf | `script.exec` | L4 |
| `rule share-env` |  | group | `rules.manage` | L3 |
| `rule share-env status` |  | leaf | `rules.manage` | L3 |
| `rule share-env exit` |  | leaf | `rules.manage` | L3 |
| `group` |  | group | `rules.manage` | L3 |
| `group list` |  | leaf | `rules.manage` | L3 |
| `group show` |  | leaf | `rules.manage` | L3 |
| `group rule` |  | group | `rules.manage` | L3 |
| `group rule list` |  | leaf | `rules.manage` | L3 |
| `group rule show` | get | leaf | `rules.manage` | L3 |
| `group rule add` |  | leaf | `rules.manage` | L3 |
| `group rule update` |  | leaf | `rules.manage` | L3 |
| `group rule delete` |  | leaf | `data.delete` | L4 |
| `group rule enable` |  | leaf | `rules.manage` | L3 |
| `group rule disable` |  | leaf | `rules.manage` | L3 |
| `port` |  | group | `config.manage` | L3 |
| `port bind` |  | leaf | `config.manage` | L3 |
| `port list` |  | leaf | `config.manage` | L3 |
| `port show` |  | leaf | `config.manage` | L3 |
| `port active` |  | leaf | `config.manage` | L3 |
| `port update` |  | leaf | `config.manage` | L3 |
| `port destroy` |  | leaf | `data.delete` | L4 |
| `vpn` |  | group | `system.vpn` | L4 |
| `vpn manage` |  | leaf | `system.vpn` | L4 |
| `vpn open` |  | leaf | `system.vpn` | L4 |
| `vpn pair` |  | hidden | `system.vpn` | L4 |
| `vpn list` |  | leaf | `system.vpn` | L4 |
| `vpn remove` |  | leaf | `system.vpn` | L4 |
| `vpn state` |  | leaf | `system.vpn` | L4 |
| `vpn save` |  | leaf | `system.vpn` | L4 |
| `vpn start` |  | leaf | `system.vpn` | L4 |
| `vpn switch` |  | leaf | `system.vpn` | L4 |
| `vpn service` |  | leaf | `system.vpn` | L4 |
| `vpn check` |  | leaf | `system.vpn` | L4 |
| `vpn import` |  | leaf | `system.vpn` | L4 |
| `vpn probe` |  | leaf | `system.vpn` | L4 |
| `vpn connect` |  | leaf | `system.vpn` | L4 |
| `vpn preview` |  | leaf | `system.vpn` | L4 |
| `vpn rules` |  | group | `system.vpn` | L4 |
| `vpn rules status` |  | leaf | `system.vpn` | L4 |
| `vpn rules refresh` |  | leaf | `system.vpn` | L4 |
| `vpn rules rule` |  | leaf | `system.vpn` | L4 |
| `vpn rules node` |  | leaf | `system.vpn` | L4 |
| `vpn rules select` |  | leaf | `system.vpn` | L4 |
| `vpn rules test` |  | leaf | `system.vpn` | L4 |
| `vpn status` |  | leaf | `system.vpn` | L4 |
| `vpn metrics` |  | leaf | `system.vpn` | L4 |
| `vpn peers` |  | leaf | `system.vpn` | L4 |
| `vpn services` |  | leaf | `system.vpn` | L4 |
| `vpn dashboard` |  | leaf | `system.vpn` | L4 |
| `vpn reconnect` |  | leaf | `system.vpn` | L4 |
| `vpn disconnect` |  | leaf | `system.vpn` | L4 |
| `device` |  | group | `permission.change` | L4 |
| `device list` |  | leaf | `sensitive.read` | L3 |
| `device services` |  | leaf | `sensitive.read` | L3 |
| `device advertise` |  | leaf | `permission.change` | L4 |
| `device bonjour` |  | leaf | `permission.change` | L4 |
| `device show` |  | leaf | `sensitive.read` | L3 |
| `device add` |  | leaf | `permission.change` | L4 |
| `device update` |  | leaf | `permission.change` | L4 |
| `device enable` |  | leaf | `permission.change` | L4 |
| `device disable` |  | leaf | `permission.change` | L4 |
| `device rotate` |  | leaf | `credential.manage` | L4 |
| `device delete` |  | leaf | `permission.change` | L4 |
| `device export` |  | leaf | `data.export` | L4 |
| `device allow` |  | leaf | `permission.change` | L4 |
| `device revoke` |  | leaf | `permission.change` | L4 |
| `device acl` |  | group | `sensitive.read` | L3 |
| `device acl list` |  | leaf | `sensitive.read` | L3 |
| `policy` |  | group | `permission.change` | L4 |
| `policy private-network` |  | group | `permission.change` | L4 |
| `policy private-network show` |  | leaf | `permission.change` | L4 |
| `policy private-network apply` |  | leaf | `permission.change` | L4 |
| `policy private-network enable` |  | leaf | `permission.change` | L4 |
| `policy private-network disable` |  | leaf | `permission.change` | L4 |
| `policy stats` |  | leaf | `permission.change` | L4 |
| `policy show` |  | leaf | `permission.change` | L4 |
| `policy history` |  | leaf | `permission.change` | L4 |
| `policy validate` |  | leaf | `permission.change` | L4 |
| `policy diff` |  | leaf | `permission.change` | L4 |
| `policy publish` |  | leaf | `permission.change` | L4 |
| `policy rollback` |  | leaf | `permission.change` | L4 |
| `policy explain` |  | leaf | `permission.change` | L4 |
| `policy put` |  | leaf | `permission.change` | L4 |
| `ca` |  | group | `system.ca` | L4 |
| `ca install` |  | leaf | `system.ca` | L4 |
| `ca generate` |  | leaf | `system.ca` | L4 |
| `ca export` |  | leaf | `system.ca` | L4 |
| `ca info` |  | leaf | `system.ca` | L4 |
| `ca trust-probe` |  | group | `system.ca` | L4 |
| `ca trust-probe list` |  | leaf | `system.ca` | L4 |
| `ca trust-probe create` |  | leaf | `system.ca` | L4 |
| `ca trust-probe get` |  | leaf | `system.ca` | L4 |
| `ca mobile-devices` |  | group | `system.ca` | L4 |
| `ca mobile-devices list` |  | leaf | `system.ca` | L4 |
| `ca mobile-devices session` |  | leaf | `system.ca` | L4 |
| `whitelist` | wl | group | `permission.change` | L4 |
| `whitelist list` |  | leaf | `permission.change` | L4 |
| `whitelist add` |  | leaf | `permission.change` | L4 |
| `whitelist remove` |  | leaf | `permission.change` | L4 |
| `whitelist allow-lan` |  | leaf | `permission.change` | L4 |
| `whitelist status` |  | leaf | `permission.change` | L4 |
| `whitelist mode` |  | leaf | `permission.change` | L4 |
| `whitelist pending` |  | leaf | `permission.change` | L4 |
| `whitelist approve` |  | leaf | `permission.change` | L4 |
| `whitelist reject` |  | leaf | `permission.change` | L4 |
| `whitelist clear-pending` |  | leaf | `permission.change` | L4 |
| `whitelist add-temporary` |  | leaf | `permission.change` | L4 |
| `whitelist remove-temporary` |  | leaf | `permission.change` | L4 |
| `account` | accounts | group | `credential.manage` | L4 |
| `account certificates` |  | leaf | `credential.manage` | L4 |
| `account list` |  | leaf | `credential.manage` | L4 |
| `account add` |  | leaf | `credential.manage` | L4 |
| `account update` |  | leaf | `credential.manage` | L4 |
| `account remove` |  | leaf | `credential.manage` | L4 |
| `account enable` |  | leaf | `credential.manage` | L4 |
| `account disable` |  | leaf | `credential.manage` | L4 |
| `account set-loopback-auth` |  | leaf | `credential.manage` | L4 |
| `cli-proxy` |  | group | `system.proxy` | L4 |
| `cli-proxy enable` |  | leaf | `system.proxy` | L4 |
| `cli-proxy disable` |  | leaf | `system.proxy` | L4 |
| `system-proxy` | sp | group | `system.proxy` | L4 |
| `system-proxy status` |  | leaf | `system.proxy` | L4 |
| `system-proxy doctor` |  | leaf | `system.proxy` | L4 |
| `system-proxy recovery-policy` |  | leaf | `system.proxy` | L4 |
| `system-proxy enable` |  | leaf | `system.proxy` | L4 |
| `system-proxy disable` |  | leaf | `system.proxy` | L4 |
| `system-proxy launchd` |  | group | `system.proxy` | L4 |
| `system-proxy launchd status` |  | leaf | `system.proxy` | L4 |
| `system-proxy launchd install` |  | leaf | `system.proxy` | L4 |
| `system-proxy launchd uninstall` |  | leaf | `system.proxy` | L4 |
| `system-proxy lifecycle-helper` |  | hidden | `system.proxy` | L4 |
| `system-proxy cleanup` |  | hidden | `system.proxy` | L4 |
| `system-proxy repair-lock` |  | hidden | `system.proxy` | L4 |
| `system-proxy cleanup-daemon` |  | hidden | `system.proxy` | L4 |
| `value` | val | group | `config.manage` | L3 |
| `value list` |  | leaf | `sensitive.read` | L3 |
| `value show` | get | leaf | `sensitive.read` | L3 |
| `value add` | set | leaf | `config.manage` | L3 |
| `value update` |  | leaf | `config.manage` | L3 |
| `value delete` |  | leaf | `data.delete` | L4 |
| `value import` |  | leaf | `config.manage` | L3 |
| `script` |  | group | `script.exec` | L4 |
| `script list` |  | leaf | `sensitive.read` | L3 |
| `script add` |  | leaf | `script.exec` | L4 |
| `script update` |  | leaf | `script.exec` | L4 |
| `script delete` |  | leaf | `data.delete` | L4 |
| `script show` | get | leaf | `sensitive.read` | L3 |
| `script run` |  | leaf | `script.exec` | L4 |
| `script rename` |  | leaf | `script.exec` | L4 |
| `upgrade` | update | leaf | `system.upgrade` | L4 |
| `app` |  | group | `system.upgrade` | L4 |
| `app install` |  | leaf | `system.upgrade` | L4 |
| `app uninstall` |  | leaf | `system.upgrade` | L4 |
| `app upgrade` |  | leaf | `system.upgrade` | L4 |
| `self-update` |  | hidden | `system.upgrade` | L4 |
| `windows-upgrade-handoff` |  | hidden | `system.upgrade` | L4 |
| `config` | cfg | default | `config.manage` | L3 |
| `config show` |  | leaf | `sensitive.read` | L3 |
| `config get` |  | leaf | `sensitive.read` | L3 |
| `config set` |  | leaf | `config.manage` | L3 |
| `config add` |  | leaf | `config.manage` | L3 |
| `config remove` |  | leaf | `config.manage` | L3 |
| `config reset` |  | leaf | `data.delete` | L4 |
| `config clear-cache` |  | leaf | `data.delete` | L4 |
| `config disconnect` |  | leaf | `config.manage` | L3 |
| `config export` |  | leaf | `data.export` | L4 |
| `config disconnect-by-app` |  | leaf | `config.manage` | L3 |
| `config performance` |  | leaf | `config.manage` | L3 |
| `config websocket` |  | leaf | `config.manage` | L3 |
| `config connections` |  | leaf | `sensitive.read` | L3 |
| `config memory` |  | leaf | `sensitive.read` | L3 |
| `admin` |  | group | `permission.change` | L4 |
| `admin remote` |  | group | `permission.change` | L4 |
| `admin remote enable` |  | leaf | `permission.change` | L4 |
| `admin remote disable` |  | leaf | `permission.change` | L4 |
| `admin remote status` |  | leaf | `sensitive.read` | L3 |
| `admin passwd` |  | leaf | `credential.manage` | L4 |
| `admin revoke-all` |  | leaf | `permission.change` | L4 |
| `admin audit` |  | leaf | `sensitive.read` | L3 |
| `client` |  | leaf | `remote.exec` | L4 |
| `traffic` |  | group | `traffic.list` | L3 |
| `traffic list` |  | leaf | `traffic.list` | L3 |
| `traffic get` |  | leaf | `traffic.content` | L4 |
| `traffic search` |  | leaf | `search.stream` | L3 |
| `traffic clear` |  | leaf | `traffic.clear` | L4 |
| `traffic auth-status` |  | leaf | `sensitive.read` | L3 |
| `traffic export` |  | leaf | `data.export` | L4 |
| `traffic frames` |  | leaf | `traffic.content` | L4 |
| `traffic replay` |  | leaf | `remote.exec` | L4 |
| `capture` |  | group | `traffic.content` | L4 |
| `capture wait` |  | leaf | `traffic.content` | L4 |
| `devtools` | dt | group | `sensitive.read` | L3 |
| `devtools status` |  | leaf | `sensitive.read` | L3 |
| `devtools doctor` |  | leaf | `sensitive.read` | L3 |
| `devtools pages` |  | leaf | `sensitive.read` | L3 |
| `devtools page` |  | leaf | `sensitive.read` | L3 |
| `devtools rules` |  | group | `rules.manage` | L3 |
| `devtools rules list` |  | leaf | `rules.manage` | L3 |
| `devtools rules check` |  | leaf | `rules.manage` | L3 |
| `devtools rules enable` |  | leaf | `rules.manage` | L3 |
| `devtools rules disable` |  | leaf | `rules.manage` | L3 |
| `devtools diagnose` |  | leaf | `sensitive.read` | L3 |
| `devtools snapshot` |  | leaf | `sensitive.read` | L3 |
| `devtools dom` |  | group | `sensitive.read` | L3 |
| `devtools dom tree` |  | leaf | `sensitive.read` | L3 |
| `devtools dom query` |  | leaf | `sensitive.read` | L3 |
| `devtools dom get` |  | leaf | `sensitive.read` | L3 |
| `devtools dom html` |  | leaf | `sensitive.read` | L3 |
| `devtools dom styles` |  | leaf | `sensitive.read` | L3 |
| `devtools dom highlight` |  | leaf | `sensitive.read` | L3 |
| `devtools dom hide-highlight` |  | leaf | `sensitive.read` | L3 |
| `devtools dom inspect` |  | leaf | `sensitive.read` | L3 |
| `devtools console` |  | group | `sensitive.read` | L3 |
| `devtools console list` |  | leaf | `sensitive.read` | L3 |
| `devtools console errors` |  | leaf | `sensitive.read` | L3 |
| `devtools console tail` |  | leaf | `sensitive.read` | L3 |
| `devtools network` |  | group | `traffic.content` | L4 |
| `devtools network list` |  | leaf | `traffic.content` | L4 |
| `devtools network get` |  | leaf | `traffic.content` | L4 |
| `devtools network tail` |  | leaf | `traffic.content` | L4 |
| `devtools network replay` |  | leaf | `remote.exec` | L4 |
| `devtools storage` |  | group | `sensitive.read` | L3 |
| `devtools storage list` |  | leaf | `sensitive.read` | L3 |
| `devtools storage get` |  | leaf | `sensitive.read` | L3 |
| `devtools storage set` |  | leaf | `remote.exec` | L4 |
| `devtools storage delete` |  | leaf | `data.delete` | L4 |
| `devtools eval` |  | leaf | `script.exec` | L4 |
| `devtools audit` |  | leaf | `sensitive.read` | L3 |
| `devtools wait` |  | group | `sensitive.read` | L3 |
| `devtools wait page` |  | leaf | `sensitive.read` | L3 |
| `devtools wait console` |  | leaf | `sensitive.read` | L3 |
| `devtools wait network` |  | leaf | `sensitive.read` | L3 |
| `devtools wait dom` |  | leaf | `sensitive.read` | L3 |
| `devtools watch` |  | leaf | `sensitive.read` | L3 |
| `devtools cdp` |  | group | `sensitive.read` | L3 |
| `devtools cdp list` |  | leaf | `sensitive.read` | L3 |
| `devtools cdp call` |  | leaf | `remote.exec` | L4 |
| `breakpoint` | bp | group | `traffic.content` | L4 |
| `breakpoint status` |  | leaf | `traffic.content` | L4 |
| `breakpoint enable` |  | leaf | `traffic.content` | L4 |
| `breakpoint disable` |  | leaf | `traffic.content` | L4 |
| `breakpoint config` |  | leaf | `traffic.content` | L4 |
| `breakpoint pending` |  | leaf | `traffic.content` | L4 |
| `breakpoint wait` |  | leaf | `traffic.content` | L4 |
| `breakpoint resume` |  | leaf | `traffic.content` | L4 |
| `replay` | rp | group | `admin.write` | L3 |
| `replay exec` |  | leaf | `remote.exec` | L4 |
| `replay import-curl` |  | leaf | `admin.write` | L3 |
| `replay group` |  | group | `admin.write` | L3 |
| `replay group list` |  | leaf | `sensitive.read` | L3 |
| `replay group add` |  | leaf | `admin.write` | L3 |
| `replay group rename` |  | leaf | `admin.write` | L3 |
| `replay group delete` |  | leaf | `data.delete` | L4 |
| `replay request` |  | group | `admin.write` | L3 |
| `replay request list` |  | leaf | `sensitive.read` | L3 |
| `replay request get` |  | leaf | `sensitive.read` | L3 |
| `replay request save` |  | leaf | `admin.write` | L3 |
| `replay request run` |  | leaf | `remote.exec` | L4 |
| `replay request delete` |  | leaf | `data.delete` | L4 |
| `replay history` |  | group | `admin.write` | L3 |
| `replay history list` |  | leaf | `sensitive.read` | L3 |
| `replay history delete` |  | leaf | `data.delete` | L4 |
| `replay history clear` |  | leaf | `data.delete` | L4 |
| `replay stats` |  | leaf | `sensitive.read` | L3 |
| `workers` |  | group | `task.manage` | L3 |
| `workers list` |  | leaf | `sensitive.read` | L3 |
| `workers modes` |  | leaf | `sensitive.read` | L3 |
| `workers status` |  | leaf | `sensitive.read` | L3 |
| `workers start` |  | leaf | `task.manage` | L3 |
| `workers stop` |  | leaf | `task.stop` | L3 |
| `workers restart` |  | leaf | `task.manage` | L3 |
| `workers jobs` |  | group | `task.manage` | L3 |
| `workers jobs list` |  | leaf | `sensitive.read` | L3 |
| `workers jobs get` |  | leaf | `sensitive.read` | L3 |
| `workers jobs cancel` |  | leaf | `task.manage` | L3 |
| `workers jobs events` |  | leaf | `sensitive.read` | L3 |
| `workers jobs artifacts` |  | leaf | `sensitive.read` | L3 |
| `workers jobs artifact` |  | leaf | `sensitive.read` | L3 |
| `notify` | notifications | group | `admin.write` | L3 |
| `notify list` |  | leaf | `sensitive.read` | L3 |
| `notify unread` |  | leaf | `sensitive.read` | L3 |
| `notify client-trust` |  | leaf | `permission.change` | L4 |
| `notify read` |  | leaf | `admin.write` | L3 |
| `notify read-all` |  | leaf | `admin.write` | L3 |
| `diagnostics` | diag | default | `sensitive.read` | L3 |
| `diagnostics all` |  | leaf | `sensitive.read` | L3 |
| `diagnostics process-resolver` |  | leaf | `sensitive.read` | L3 |
| `diagnostics workers` |  | leaf | `sensitive.read` | L3 |
| `install-skill` |  | leaf | `config.manage` | L3 |
| `install-mcp` |  | leaf | `config.manage` | L3 |
| `browser` |  | group | `remote.exec` | L4 |
| `browser status` |  | leaf | `admin.read` | L3 |
| `browser tabs` |  | leaf | `sensitive.read` | L3 |
| `browser claim-tab` |  | leaf | `remote.exec` | L4 |
| `browser release-tab` |  | leaf | `remote.exec` | L4 |
| `browser close-tab` |  | leaf | `remote.exec` | L4 |
| `browser print-pdf` |  | leaf | `data.export` | L4 |
| `browser extract-content` |  | leaf | `sensitive.read` | L3 |
| `browser storage` |  | leaf | `sensitive.read` | L3 |
| `browser screenshot` |  | leaf | `sensitive.read` | L3 |
| `browser set-value` |  | leaf | `remote.exec` | L4 |
| `browser select-text` |  | leaf | `remote.exec` | L4 |
| `browser select-option` |  | leaf | `remote.exec` | L4 |
| `browser batch` |  | leaf | `remote.exec` | L4 |
| `browser cdp` |  | leaf | `remote.exec` | L4 |
| `browser launch` |  | leaf | `remote.exec` | L4 |
| `browser profiles` |  | leaf | `sensitive.read` | L3 |
| `browser finalize-tabs` |  | leaf | `remote.exec` | L4 |
| `browser open-tab` |  | leaf | `remote.exec` | L4 |
| `browser activate-tab` |  | leaf | `remote.exec` | L4 |
| `browser navigate` |  | leaf | `remote.exec` | L4 |
| `browser back` |  | leaf | `remote.exec` | L4 |
| `browser forward` |  | leaf | `remote.exec` | L4 |
| `browser history` |  | leaf | `sensitive.read` | L3 |
| `browser reload` |  | leaf | `remote.exec` | L4 |
| `browser set-viewport` |  | leaf | `remote.exec` | L4 |
| `browser state` |  | leaf | `sensitive.read` | L3 |
| `browser downloads` |  | leaf | `sensitive.read` | L3 |
| `browser cookies` |  | leaf | `sensitive.read` | L3 |
| `browser click` |  | leaf | `remote.exec` | L4 |
| `browser type-text` |  | leaf | `remote.exec` | L4 |
| `browser hover` |  | leaf | `remote.exec` | L4 |
| `browser drag` |  | leaf | `remote.exec` | L4 |
| `browser upload-file` |  | leaf | `remote.exec` | L4 |
| `browser handle-dialog` |  | leaf | `remote.exec` | L4 |
| `browser wait-for` |  | leaf | `remote.exec` | L4 |
| `browser wait-for-response` |  | leaf | `remote.exec` | L4 |
| `browser press-key` |  | leaf | `remote.exec` | L4 |
| `browser scroll` |  | leaf | `remote.exec` | L4 |
| `browser eval` |  | leaf | `script.exec` | L4 |
| `browser console` |  | leaf | `sensitive.read` | L3 |
| `browser network` |  | leaf | `sensitive.read` | L3 |
| `browser network-detail` |  | leaf | `sensitive.read` | L3 |
| `browser inspect-style` |  | leaf | `sensitive.read` | L3 |
| `browser diagnose` |  | leaf | `remote.exec` | L4 |
| `browser perf` |  | leaf | `remote.exec` | L4 |
| `browser emulate` |  | leaf | `remote.exec` | L4 |
| `computer` |  | group | `remote.exec` | L4 |
| `computer status` |  | leaf | `admin.read` | L3 |
| `computer apps` |  | leaf | `sensitive.read` | L3 |
| `computer windows` |  | leaf | `sensitive.read` | L3 |
| `computer state` |  | leaf | `sensitive.read` | L3 |
| `computer screenshot` |  | leaf | `sensitive.read` | L3 |
| `computer activate` |  | leaf | `remote.exec` | L4 |
| `computer launch-app` |  | leaf | `remote.exec` | L4 |
| `computer mouse-move` |  | leaf | `remote.exec` | L4 |
| `computer window-manage` |  | leaf | `remote.exec` | L4 |
| `computer click` |  | leaf | `remote.exec` | L4 |
| `computer set-value` |  | leaf | `remote.exec` | L4 |
| `computer perform-action` |  | leaf | `remote.exec` | L4 |
| `computer perform-secondary-action` |  | leaf | `remote.exec` | L4 |
| `computer select-text` |  | leaf | `remote.exec` | L4 |
| `computer type-text` |  | leaf | `remote.exec` | L4 |
| `computer press-key` |  | leaf | `remote.exec` | L4 |
| `computer key-down` |  | leaf | `remote.exec` | L4 |
| `computer key-up` |  | leaf | `remote.exec` | L4 |
| `computer scroll` |  | leaf | `remote.exec` | L4 |
| `computer drag` |  | leaf | `remote.exec` | L4 |
| `computer drag-start` |  | leaf | `remote.exec` | L4 |
| `computer drag-move` |  | leaf | `remote.exec` | L4 |
| `computer drag-end` |  | leaf | `remote.exec` | L4 |
| `computer clipboard-get` |  | leaf | `sensitive.read` | L3 |
| `computer clipboard-set` |  | leaf | `remote.exec` | L4 |
| `computer paste` |  | leaf | `remote.exec` | L4 |
| `computer batch` |  | leaf | `remote.exec` | L4 |
| `computer approve-app` |  | leaf | `permission.change` | L4 |
| `computer deny-app` |  | leaf | `permission.change` | L4 |
| `computer clear-app-approval` |  | leaf | `permission.change` | L4 |
| `computer abort` |  | leaf | `remote.exec` | L4 |
| `repl` |  | leaf | `script.exec` | L4 |
| `mcp` |  | leaf | `mcp.serve` | L0 |
| `search` |  | leaf | `search.stream` | L3 |
| `completions` | comp | leaf | `admin.read` | L3 |
| `metrics` |  | group | `sensitive.read` | L3 |
| `metrics summary` |  | leaf | `sensitive.read` | L3 |
| `metrics apps` |  | leaf | `sensitive.read` | L3 |
| `metrics hosts` |  | leaf | `sensitive.read` | L3 |
| `metrics history` |  | leaf | `sensitive.read` | L3 |
| `login` |  | leaf | `credential.manage` | L4 |
| `sync` |  | group | `data.export` | L4 |
| `sync status` |  | leaf | `sensitive.read` | L3 |
| `sync login` |  | leaf | `credential.manage` | L4 |
| `sync logout` |  | leaf | `credential.manage` | L4 |
| `sync run` |  | leaf | `data.export` | L4 |
| `sync config` |  | leaf | `data.export` | L4 |
| `import` |  | leaf | `data.restore` | L4 |
| `export` |  | group | `data.export` | L4 |
| `export rules` |  | leaf | `data.export` | L4 |
| `export values` |  | leaf | `data.export` | L4 |
| `export scripts` |  | leaf | `data.export` | L4 |
| `version-check` |  | leaf | `admin.read` | L3 |
| `setting` |  | group | `permission.change` | L4 |
| `setting shell` |  | group | `permission.change` | L4 |
| `setting shell list` |  | leaf | `permission.change` | L4 |
| `setting shell show` |  | leaf | `permission.change` | L4 |
| `setting shell apply` |  | leaf | `permission.change` | L4 |
| `setting shell profile` |  | group | `permission.change` | L4 |
| `setting shell profile add` |  | leaf | `permission.change` | L4 |
| `setting shell profile delete` |  | leaf | `permission.change` | L4 |
| `setting shell profile enable` |  | leaf | `permission.change` | L4 |
| `setting shell profile disable` |  | leaf | `permission.change` | L4 |
| `setting shell policy` |  | group | `permission.change` | L4 |
| `setting shell policy add` |  | leaf | `permission.change` | L4 |
| `setting shell policy update` |  | leaf | `permission.change` | L4 |
| `setting shell policy delete` |  | leaf | `permission.change` | L4 |
| `setting shell policy enable` |  | leaf | `permission.change` | L4 |
| `setting shell policy disable` |  | leaf | `permission.change` | L4 |
| `setting ssh-key` |  | group | `credential.manage` | L4 |
| `setting ssh-key create` |  | leaf | `credential.manage` | L4 |
| `setting ssh-key export` |  | leaf | `credential.manage` | L4 |
| `setting ssh-key status` |  | leaf | `credential.manage` | L4 |
| `setting ssh-key revoke` |  | leaf | `credential.manage` | L4 |
| `setting grant` |  | group | `permission.change` | L4 |
| `setting grant list` |  | leaf | `permission.change` | L4 |
| `setting grant update` |  | leaf | `permission.change` | L4 |
| `setting grant revoke` |  | leaf | `permission.change` | L4 |
| `remote` |  | group | `remote.exec` | L4 |
| `remote conn` |  | group | `remote.exec` | L4 |
| `remote conn up` |  | leaf | `remote.exec` | L4 |
| `remote conn down` |  | leaf | `remote.exec` | L4 |
| `remote conn status` |  | leaf | `remote.exec` | L4 |
| `remote file` |  | group | `remote.exec` | L4 |
| `remote file read` |  | leaf | `remote.exec` | L4 |
| `remote file read-many` |  | leaf | `remote.exec` | L4 |
| `remote file scratch-dir` |  | leaf | `remote.exec` | L4 |
| `remote file list` |  | leaf | `remote.exec` | L4 |
| `remote file stat` |  | leaf | `remote.exec` | L4 |
| `remote file glob` |  | leaf | `remote.exec` | L4 |
| `remote file find` | search | leaf | `remote.exec` | L4 |
| `remote file hash` |  | leaf | `remote.exec` | L4 |
| `remote file outline` |  | leaf | `remote.exec` | L4 |
| `remote file write` |  | leaf | `remote.exec` | L4 |
| `remote file edit` |  | leaf | `remote.exec` | L4 |
| `remote file mkdir` |  | leaf | `remote.exec` | L4 |
| `remote file move` | mv | leaf | `remote.exec` | L4 |
| `remote file delete` | rm | leaf | `remote.exec` | L4 |
| `remote file patch` | apply-patch | leaf | `remote.exec` | L4 |
| `remote file upload` |  | leaf | `remote.exec` | L4 |
| `remote file download` |  | leaf | `data.export` | L4 |
| `remote traffic` |  | group | `remote.exec` | L4 |
| `remote traffic list` |  | leaf | `remote.exec` | L4 |
| `remote traffic get` |  | leaf | `remote.exec` | L4 |
| `remote traffic search` |  | leaf | `remote.exec` | L4 |
| `remote exec` |  | leaf | `remote.exec` | L4 |
| `remote run` |  | leaf | `remote.exec` | L4 |
| `remote job` |  | group | `remote.exec` | L4 |
| `remote job list` |  | leaf | `remote.exec` | L4 |
| `remote job status` |  | leaf | `remote.exec` | L4 |
| `remote job logs` |  | leaf | `remote.exec` | L4 |
| `remote job watch` |  | leaf | `remote.exec` | L4 |
| `remote keep-awake` |  | group | `remote.exec` | L4 |
| `remote keep-awake status` |  | leaf | `remote.exec` | L4 |
| `remote keep-awake on` |  | leaf | `remote.exec` | L4 |
| `remote keep-awake off` |  | leaf | `remote.exec` | L4 |
| `remote keep-awake mode` |  | group | `remote.exec` | L4 |
| `remote keep-awake mode set` |  | leaf | `remote.exec` | L4 |
| `remote keep-awake mode get` |  | leaf | `remote.exec` | L4 |
| `remote computer` |  | group | `remote.exec` | L4 |
| `remote computer status` |  | leaf | `remote.exec` | L4 |
| `remote computer apps` |  | leaf | `remote.exec` | L4 |
| `remote computer windows` |  | leaf | `remote.exec` | L4 |
| `remote computer state` |  | leaf | `remote.exec` | L4 |
| `remote computer screenshot` |  | leaf | `remote.exec` | L4 |
| `remote computer activate` |  | leaf | `remote.exec` | L4 |
| `remote computer launch-app` |  | leaf | `remote.exec` | L4 |
| `remote computer mouse-move` |  | leaf | `remote.exec` | L4 |
| `remote computer window-manage` |  | leaf | `remote.exec` | L4 |
| `remote computer click` |  | leaf | `remote.exec` | L4 |
| `remote computer set-value` |  | leaf | `remote.exec` | L4 |
| `remote computer perform-action` |  | leaf | `remote.exec` | L4 |
| `remote computer perform-secondary-action` |  | leaf | `remote.exec` | L4 |
| `remote computer select-text` |  | leaf | `remote.exec` | L4 |
| `remote computer type-text` |  | leaf | `remote.exec` | L4 |
| `remote computer press-key` |  | leaf | `remote.exec` | L4 |
| `remote computer key-down` |  | leaf | `remote.exec` | L4 |
| `remote computer key-up` |  | leaf | `remote.exec` | L4 |
| `remote computer scroll` |  | leaf | `remote.exec` | L4 |
| `remote computer drag` |  | leaf | `remote.exec` | L4 |
| `remote computer drag-start` |  | leaf | `remote.exec` | L4 |
| `remote computer drag-move` |  | leaf | `remote.exec` | L4 |
| `remote computer drag-end` |  | leaf | `remote.exec` | L4 |
| `remote computer clipboard-get` |  | leaf | `remote.exec` | L4 |
| `remote computer clipboard-set` |  | leaf | `remote.exec` | L4 |
| `remote computer paste` |  | leaf | `remote.exec` | L4 |
| `remote computer batch` |  | leaf | `remote.exec` | L4 |
| `remote computer approve-app` |  | leaf | `permission.change` | L4 |
| `remote computer deny-app` |  | leaf | `permission.change` | L4 |
| `remote computer clear-app-approval` |  | leaf | `permission.change` | L4 |
| `remote computer abort` |  | leaf | `remote.exec` | L4 |
| `remote browser` |  | group | `remote.exec` | L4 |
| `remote browser status` |  | leaf | `remote.exec` | L4 |
| `remote browser tabs` |  | leaf | `remote.exec` | L4 |
| `remote browser claim-tab` |  | leaf | `remote.exec` | L4 |
| `remote browser release-tab` |  | leaf | `remote.exec` | L4 |
| `remote browser close-tab` |  | leaf | `remote.exec` | L4 |
| `remote browser print-pdf` |  | leaf | `data.export` | L4 |
| `remote browser extract-content` |  | leaf | `remote.exec` | L4 |
| `remote browser storage` |  | leaf | `remote.exec` | L4 |
| `remote browser screenshot` |  | leaf | `remote.exec` | L4 |
| `remote browser set-value` |  | leaf | `remote.exec` | L4 |
| `remote browser select-text` |  | leaf | `remote.exec` | L4 |
| `remote browser select-option` |  | leaf | `remote.exec` | L4 |
| `remote browser batch` |  | leaf | `remote.exec` | L4 |
| `remote browser cdp` |  | leaf | `remote.exec` | L4 |
| `remote browser launch` |  | leaf | `remote.exec` | L4 |
| `remote browser profiles` |  | leaf | `remote.exec` | L4 |
| `remote browser finalize-tabs` |  | leaf | `remote.exec` | L4 |
| `remote browser open-tab` |  | leaf | `remote.exec` | L4 |
| `remote browser activate-tab` |  | leaf | `remote.exec` | L4 |
| `remote browser navigate` |  | leaf | `remote.exec` | L4 |
| `remote browser back` |  | leaf | `remote.exec` | L4 |
| `remote browser forward` |  | leaf | `remote.exec` | L4 |
| `remote browser history` |  | leaf | `remote.exec` | L4 |
| `remote browser reload` |  | leaf | `remote.exec` | L4 |
| `remote browser set-viewport` |  | leaf | `remote.exec` | L4 |
| `remote browser state` |  | leaf | `remote.exec` | L4 |
| `remote browser downloads` |  | leaf | `remote.exec` | L4 |
| `remote browser cookies` |  | leaf | `remote.exec` | L4 |
| `remote browser click` |  | leaf | `remote.exec` | L4 |
| `remote browser type-text` |  | leaf | `remote.exec` | L4 |
| `remote browser hover` |  | leaf | `remote.exec` | L4 |
| `remote browser drag` |  | leaf | `remote.exec` | L4 |
| `remote browser upload-file` |  | leaf | `remote.exec` | L4 |
| `remote browser handle-dialog` |  | leaf | `remote.exec` | L4 |
| `remote browser wait-for` |  | leaf | `remote.exec` | L4 |
| `remote browser wait-for-response` |  | leaf | `remote.exec` | L4 |
| `remote browser press-key` |  | leaf | `remote.exec` | L4 |
| `remote browser scroll` |  | leaf | `remote.exec` | L4 |
| `remote browser eval` |  | leaf | `script.exec` | L4 |
| `remote browser console` |  | leaf | `remote.exec` | L4 |
| `remote browser network` |  | leaf | `remote.exec` | L4 |
| `remote browser network-detail` |  | leaf | `remote.exec` | L4 |
| `remote browser inspect-style` |  | leaf | `remote.exec` | L4 |
| `remote browser diagnose` |  | leaf | `remote.exec` | L4 |
| `remote browser perf` |  | leaf | `remote.exec` | L4 |
| `remote browser emulate` |  | leaf | `remote.exec` | L4 |
| `remote repl` |  | leaf | `script.exec` | L4 |
| `remote setup` |  | leaf | `remote.exec` | L4 |
| `remote doctor` |  | leaf | `remote.exec` | L4 |
| `remote mcp` |  | leaf | `mcp.serve` | L0 |
| `remote browser-host` |  | hidden | `remote.exec` | L4 |
| `keep-awake` |  | group | `config.manage` | L3 |
| `keep-awake status` |  | leaf | `config.manage` | L3 |
| `keep-awake on` |  | leaf | `config.manage` | L3 |
| `keep-awake off` |  | leaf | `config.manage` | L3 |
| `keep-awake mode` |  | group | `config.manage` | L3 |
| `keep-awake mode set` |  | leaf | `config.manage` | L3 |
| `keep-awake mode get` |  | leaf | `config.manage` | L3 |
| `im` |  | leaf | `provider.manage` | L3 |
| `agent` |  | group | `task.manage` | L3 |
| `agent run` |  | leaf | `remote.exec` | L4 |
| `agent guide` |  | leaf | `task.manage` | L3 |
| `agent spawn` |  | leaf | `remote.exec` | L4 |
| `agent list` |  | leaf | `sensitive.read` | L3 |
| `agent status` |  | leaf | `sensitive.read` | L3 |
| `agent result` |  | leaf | `sensitive.read` | L3 |
| `agent logs` |  | leaf | `sensitive.read` | L3 |
| `agent send` |  | leaf | `message.send` | L3 |
| `agent stop` |  | leaf | `task.stop` | L3 |
| `agent retry` |  | leaf | `remote.exec` | L4 |
| `agent archive` |  | leaf | `task.manage` | L3 |
| `agent delete` |  | leaf | `data.delete` | L4 |
| `agent wait` |  | leaf | `sensitive.read` | L3 |
| `agent ask` |  | leaf | `message.send` | L3 |
| `agent answer` |  | leaf | `message.send` | L3 |
| `agent sessions` |  | default | `sensitive.read` | L3 |
| `agent sessions read` |  | leaf | `sensitive.read` | L3 |
| `agent adopt` |  | leaf | `task.manage` | L3 |
| `agent devices` |  | leaf | `sensitive.read` | L3 |
| `agent workspaces` |  | leaf | `sensitive.read` | L3 |
| `agent schedule` |  | group | `schedule.manage` | L3 |
| `agent schedule list` |  | leaf | `sensitive.read` | L3 |
| `agent schedule preview` |  | leaf | `schedule.manage` | L3 |
| `agent schedule add` |  | leaf | `schedule.manage` | L3 |
| `agent schedule get` |  | leaf | `sensitive.read` | L3 |
| `agent schedule update` |  | leaf | `schedule.manage` | L3 |
| `agent schedule pause` |  | leaf | `schedule.manage` | L3 |
| `agent schedule resume` |  | leaf | `schedule.manage` | L3 |
| `agent schedule run` |  | leaf | `schedule.manage` | L3 |
| `agent schedule logs` |  | leaf | `sensitive.read` | L3 |
| `agent schedule delete` |  | leaf | `data.delete` | L4 |
| `agent followups` |  | group | `task.manage` | L3 |
| `agent followups set` |  | leaf | `task.manage` | L3 |
| `agent followups recommend` |  | leaf | `sensitive.read` | L3 |
| `agent mailbox` |  | group | `task.mailbox` | L3 |
| `agent mailbox send` |  | leaf | `task.mailbox` | L3 |
| `agent mailbox list` |  | leaf | `task.mailbox` | L3 |
| `agent mailbox read` |  | leaf | `task.mailbox` | L3 |
| `agent mailbox ack` |  | leaf | `task.mailbox` | L3 |
| `agent report` |  | leaf | `task.mailbox` | L3 |
| `agent skills` |  | group | `config.manage` | L3 |
| `agent skills list` |  | leaf | `sensitive.read` | L3 |
| `agent skills get` |  | leaf | `sensitive.read` | L3 |
| `agent skills add` |  | leaf | `config.manage` | L3 |
| `agent skills update` |  | leaf | `config.manage` | L3 |
| `agent skills delete` |  | leaf | `data.delete` | L4 |
| `agent skills validate` |  | leaf | `config.manage` | L3 |
| `agent skills test` |  | leaf | `remote.exec` | L4 |
| `agent security` |  | group | `permission.change` | L4 |
| `agent security status` |  | leaf | `permission.change` | L4 |
| `agent security configure` |  | leaf | `permission.change` | L4 |
| `agent security bind` |  | leaf | `permission.change` | L4 |
| `agent security revoke` |  | leaf | `permission.change` | L4 |
| `agent security pending` |  | leaf | `permission.change` | L4 |
| `agent security approve` |  | leaf | `permission.change` | L4 |
| `agent security reject` |  | leaf | `permission.change` | L4 |
| `agent security audit` |  | leaf | `permission.change` | L4 |
| `agent external-runner-worker` |  | hidden | `remote.exec` | L4 |
| `client target` |  | group | `config.manage` | L3 |
| `client target add` |  | leaf | `credential.manage` | L4 |
| `client target list` |  | leaf | `sensitive.read` | L3 |
| `client target show` |  | leaf | `sensitive.read` | L3 |
| `client target login` |  | leaf | `credential.manage` | L4 |
| `client target logout` |  | leaf | `credential.manage` | L4 |
| `client target rename` |  | leaf | `config.manage` | L3 |
| `client target remove` |  | leaf | `data.delete` | L4 |
| `list_devices` | | MCP | `sensitive.read` | L3 |
| `automation_repl` | | MCP | `script.exec` | L4 |
| `automation_docs` | | MCP | `admin.read` | L3 |
| `remote_file` | | MCP | `remote.exec` | L4 |
| `remote_exec` | | MCP | `remote.exec` | L4 |
| `remote_job` | | MCP | `remote.exec` | L4 |
| `computer_status` | | MCP | `admin.read` | L3 |
| `computer_apps` | | MCP | `sensitive.read` | L3 |
| `computer_windows` | | MCP | `sensitive.read` | L3 |
| `computer_state` | | MCP | `sensitive.read` | L3 |
| `computer_screenshot` | | MCP | `sensitive.read` | L3 |
| `computer_activate` | | MCP | `remote.exec` | L4 |
| `computer_launch_app` | | MCP | `remote.exec` | L4 |
| `computer_mouse_move` | | MCP | `remote.exec` | L4 |
| `computer_window_manage` | | MCP | `remote.exec` | L4 |
| `computer_click` | | MCP | `remote.exec` | L4 |
| `computer_set_value` | | MCP | `remote.exec` | L4 |
| `computer_perform_action` | | MCP | `remote.exec` | L4 |
| `computer_perform_secondary_action` | | MCP | `remote.exec` | L4 |
| `computer_select_text` | | MCP | `remote.exec` | L4 |
| `computer_type_text` | | MCP | `remote.exec` | L4 |
| `computer_press_key` | | MCP | `remote.exec` | L4 |
| `computer_key_down` | | MCP | `remote.exec` | L4 |
| `computer_key_up` | | MCP | `remote.exec` | L4 |
| `computer_scroll` | | MCP | `remote.exec` | L4 |
| `computer_drag` | | MCP | `remote.exec` | L4 |
| `computer_drag_start` | | MCP | `remote.exec` | L4 |
| `computer_drag_move` | | MCP | `remote.exec` | L4 |
| `computer_drag_end` | | MCP | `remote.exec` | L4 |
| `computer_clipboard_get` | | MCP | `sensitive.read` | L3 |
| `computer_clipboard_set` | | MCP | `remote.exec` | L4 |
| `computer_paste` | | MCP | `remote.exec` | L4 |
| `computer_batch` | | MCP | `remote.exec` | L4 |
| `computer_approve_app` | | MCP | `permission.change` | L4 |
| `computer_deny_app` | | MCP | `permission.change` | L4 |
| `computer_clear_app_approval` | | MCP | `permission.change` | L4 |
| `computer_abort` | | MCP | `remote.exec` | L4 |
| `browser_status` | | MCP | `admin.read` | L3 |
| `browser_launch` | | MCP | `remote.exec` | L4 |
| `browser_tabs` | | MCP | `sensitive.read` | L3 |
| `browser_profiles` | | MCP | `sensitive.read` | L3 |
| `browser_claim_tab` | | MCP | `remote.exec` | L4 |
| `browser_release_tab` | | MCP | `remote.exec` | L4 |
| `browser_finalize_tabs` | | MCP | `remote.exec` | L4 |
| `browser_open_tab` | | MCP | `remote.exec` | L4 |
| `browser_close_tab` | | MCP | `remote.exec` | L4 |
| `browser_activate_tab` | | MCP | `remote.exec` | L4 |
| `browser_navigate` | | MCP | `remote.exec` | L4 |
| `browser_back` | | MCP | `remote.exec` | L4 |
| `browser_forward` | | MCP | `remote.exec` | L4 |
| `browser_history` | | MCP | `sensitive.read` | L3 |
| `browser_reload` | | MCP | `remote.exec` | L4 |
| `browser_set_viewport` | | MCP | `remote.exec` | L4 |
| `browser_print_pdf` | | MCP | `data.export` | L4 |
| `browser_state` | | MCP | `sensitive.read` | L3 |
| `browser_extract_content` | | MCP | `sensitive.read` | L3 |
| `browser_downloads` | | MCP | `sensitive.read` | L3 |
| `browser_cookies` | | MCP | `sensitive.read` | L3 |
| `browser_storage` | | MCP | `sensitive.read` | L3 |
| `browser_screenshot` | | MCP | `sensitive.read` | L3 |
| `browser_click` | | MCP | `remote.exec` | L4 |
| `browser_type_text` | | MCP | `remote.exec` | L4 |
| `browser_select_text` | | MCP | `remote.exec` | L4 |
| `browser_set_value` | | MCP | `remote.exec` | L4 |
| `browser_hover` | | MCP | `remote.exec` | L4 |
| `browser_drag` | | MCP | `remote.exec` | L4 |
| `browser_select_option` | | MCP | `remote.exec` | L4 |
| `browser_upload_file` | | MCP | `remote.exec` | L4 |
| `browser_handle_dialog` | | MCP | `remote.exec` | L4 |
| `browser_wait_for` | | MCP | `remote.exec` | L4 |
| `browser_wait_for_response` | | MCP | `remote.exec` | L4 |
| `browser_console` | | MCP | `sensitive.read` | L3 |
| `browser_network` | | MCP | `sensitive.read` | L3 |
| `browser_network_detail` | | MCP | `sensitive.read` | L3 |
| `browser_inspect_style` | | MCP | `sensitive.read` | L3 |
| `browser_diagnose` | | MCP | `remote.exec` | L4 |
| `browser_perf` | | MCP | `remote.exec` | L4 |
| `browser_emulate` | | MCP | `remote.exec` | L4 |
| `browser_press_key` | | MCP | `remote.exec` | L4 |
| `browser_scroll` | | MCP | `remote.exec` | L4 |
| `browser_eval` | | MCP | `script.exec` | L4 |
| `browser_batch` | | MCP | `remote.exec` | L4 |
| `browser_cdp` | | MCP | `remote.exec` | L4 |
