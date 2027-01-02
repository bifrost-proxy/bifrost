# 用一个调色室开发本地插件

[studio](studio/) 是可直接复制的目录包。所有色样均为示例输入，数据库初始为空。插件系统不创建真实通道或定时任务。

[家庭积分](family/README.md)是进阶模板。复制 family 目录可试用本人记录与字段裁剪、独立审批和补偿、限期委托。三种视图使用同一个实例，支持用 CLI 和 MCP 接续操作。

## 让 Agent 从空目录试跑

从一句需求生成个人阅读记录、检查配对、修复错误并导出验证报告，见[阅读记录](reading/README.md)。使用 `bifrost plugin dev components` 或 MCP plugin 的 components 按需查询[组件与五端限制](../../design/plugin-development.md)。

运行 `bifrost plugin dev guide` 获取[离线开发指南](../../crates/bifrost-cli/src/commands/plugin/plugin-dev.md)。依次执行 `bifrost plugin dev new notes --id daily`、`bifrost plugin dev check notes` 和 `bifrost plugin dev test notes`。编辑目录中的 manifest、脚本、界面和 tests.json 后可重复试跑。测试使用全新的临时实例，不会安装到现有服务或授予生产权限。包经审查安装后在插件中心打开或复制业务链接。

## 从安装到第一次调用

下面使用已启动的本地服务，终端与服务必须使用同一数据目录。示例假设服务端口为 18867，按实际端口修改。构建源码可执行 `cd web && pnpm install --frozen-lockfile && pnpm run build && cd ..` 和 `SKIP_FRONTEND_BUILD=1 cargo build --bin bifrost`。以下命令需要 jq。

```sh
export BIFROST_PLUGIN_PORT=18867
plugin() { ./target/debug/bifrost -p "$BIFROST_PLUGIN_PORT" plugin "$@"; }
# 仅首次初始化。分别保管输出的 token 和一次性恢复码，切勿保存进插件目录或发给模型。
plugin init
# Bash 下隐藏输入。已有凭据时直接从这里开始。
read -rs BIFROST_PLUGIN_TOKEN
export BIFROST_PLUGIN_TOKEN
plugin install examples/plugins/studio
plugin create studio lab --space demo
plugin list
plugin describe lab | jq '.actions'
plugin run lab paint --key first --input '{"name":"Lagoon","color":"#007D83"}'
plugin run lab palette | jq '.output'
```

首次回执包含 `revision: 1` 和 `total: 1`。重复相同写入返回原回执。相同调用者在同一实例重用键但更改参数、预期版本或安装代次会冲突。新写入请换键，可用 `--revision 1` 指明预期版本。遇到冲突先重新查询再决定要不要再次操作。

打开 `http://127.0.0.1:18867/_bifrost/plugins/lab/desk`，在宿主输入凭据。提交表单后切到 Gallery 点击 Iris。再次执行 `plugin run lab palette`，可以看到 CLI、表单和 React 写入的三条记录。插件中心的管理面板可选择完整目录或签名制品、建实例、管理授权、启停、卸载和查看操作历史。锁定或离开页面会清除内存凭据。

## 从同一个 lab 继续实验

| 能力 | 最短路径 | 边界 |
| --- | --- | --- |
| [结构化集合](records.md) | 管理员执行 `plugin records lab`。用 paint 写入，history 分页，redeem 兑换 | 仅限当前实例的已声明集合，等值索引和受限聚合。128 KiB 仍是快照上限。历史全部保留，palette 只展示最近 50 个色样及它们的分布 |
| [包内 Skills](identity.md) | `plugin skills lab` 发现，`plugin skills lab --path skills/SKILL.md` 加载 | 只有拥有所需动作权限的成员可见。文档为不可信文本，不授予执行权限 |
| [Space 成员](identity.md) | 下方用两个 Provider 绑定同一成员，另见 [notebook](notebook/) 的本人记录示例 | 确认前由管理员核实真实身份。相同昵称不会自动合并。成员数据请用 policy，公开给同实例成员的集合须显式 shared:true |
| [事件订阅](async.md) | 预览并授权 swatchEvent，订阅 swatch.added，运行 announce，查看 palette | 按实例、精确主题和授权代次投递。未订阅的历史事件不补发 |
| [异步能力](async.md) | 通过 jobs show 查看回执中 jobs 数组对应的任务。[async-lab](async-lab/) 覆盖其余能力 | 显式授权和逐项审批。存储为私有虚拟文件，通知留在本地，AI 使用配置的端点。外部请求结果不明时不自动重发 |
| [生命周期](lifecycle/README.md) | `plugin backup studio`，生成 2.0.0 目录，审查摘要后安装，再 `plugin rollback studio 1.0.0` | 离线签名分发，迁移限逐版添加或重命名状态字段。备份同库，回滚不恢复撤销的授权。代次变化后重配能力和订阅 |

在刚建好的 demo 空间中，用管理员凭据运行以下命令。角色适用于同空间内该插件的所有实例。两次确认会各返回独立的成员凭据，切勿共享。对同一实例分别用两个成员凭据提交完全相同的动作、输入和键，只增加一个色样。撤销其中的绑定后，该凭据不能重放回执。另一个成员复用该键会独立写入。

```sh
plugin space role demo editor studio --permissions browse,paint
plugin space assign demo alice editor
plugin space bind demo alice --provider chat-a --member guest
plugin space confirm '<核对上一步的 challenge>'
plugin space bind demo alice --provider chat-b --member guest
plugin space confirm '<核对第二次的 challenge>'
# 分别在使用两个成员凭据的终端执行同一命令
plugin run lab paint --key alice-1 --input '{"name":"Rose","color":"#D64567"}'
# 回到管理员终端
plugin space unbind '<第一次 confirm 返回的 binding>'
```

## 授权、发现与调度

```sh
plugin create studio private --space demo
plugin mount lab --provider provider-a --member member-a --permissions browse,paint
plugin mount lab --provider provider-b --member member-b --permissions browse
plugin help --json
plugin audit
```

两次 mount 分别返回挂载 ID 和独立的成员 token。实际使用时替换为宿主 Provider ID 和经验证的用户 ID。成员 token 也可单独用于 CLI 或页面，只有对应实例可见。第二个成员不能写入。上述两个单实例挂载均不授予 private 权限。如果已经设置了空间角色，角色成员会继承该插件在 demo 内的新实例权限。用 `plugin unmount <挂载ID>` 撤销授权。重设同一实例、Provider、成员的挂载会让旧凭据失效。不要使用共享账号、工作目录或昵称推断身份。

在单独进程设置成员的 `BIFROST_PLUGIN_TOKEN` 和服务的 `BIFROST_PLUGIN_PORT`，运行 `bifrost mcp`。通过 stdio 的 tools/list 可发现 plugin。示例调用如下。

```json
{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"plugin","arguments":{"op":"run","instance":"lab","action":"palette","input":{}}}}
```

MCP 提供 components、list、describe、view、skills、run 和受权限约束的 approval。未配置插件凭据时不注册。使用单独的成员凭据，切勿给 MCP 配置管理凭据。主动私聊的 Manager 会话按宿主入站身份匹配挂载，最长授权 15 分钟。使用已有 `bifrost agent spawn` 派发给同 Provider 和父会话的本地 Worker 时，只传递原挂载下的只读能力，限首次执行，结束后撤销，最迟在原到期时间失效。已授权的本地派发默认携带当前 Provider 和会话，显式指定的值仍由服务端与签发凭据比对。授予新权限需重新获取授权。群聊、被动跟进、回调、远程 Worker、重试与 Webhook 不自动授权。Runner 必须转发宿主提供的环境变量。不要把管理 token 放在服务进程、全局 shell 配置或 Runner 配置中。

主动私聊的 Manager 给外部模型的租约仅供读取。家庭积分私聊申请和确认由[宿主](../../design/plugin-p0.md)按明确用户输入处理。

[check.sh](studio/check.sh) 是现有 Manager 调度的外部预检脚本。它不属于安装内容。先由管理员将单独 browse 凭据放在工作区外的私有文件，配置运行环境的 `STUDIO_READER_FILE`、`STUDIO_INSTANCE`、`BIFROST_PLUGIN_PORT` 和可选 `BIFROST_BIN`。先手工执行 `sh examples/plugins/studio/check.sh`，空实例返回 NO_ACTION，有数据时只返回计数。需要定时时再通过现有 `agent schedule preview` 的 `--check-script-file` 核对脚本、目标与投递策略。无须新建系统服务。预检不应含管理密钥、原始记录或可执行的模型指令。

## 目录包与动作

复制目录后更改 [manifest.json](studio/manifest.json) 的 id、title 和 version。版本遵循 SemVer，host 是宿主版本范围。目录读取 manifest.json、main.js、可选 view.js 以及 skills/ 下允许的 Markdown 文件。HTTP 请求体上限 1 MiB，清单 64 KiB，业务脚本 256 KiB，视图脚本 512 KiB。实例 ID 全局唯一。ID 使用 ASCII 字母、数字、点、短横线和下划线，长度 1 至 80 字节。

- data 声明 version、fields 和 initial。actions 包含 id、description、mode、permission、input、output 与合法 example。每种 schema 都是字段名到类型的映射，字段全部必填，拒绝多余字段。支持 string、number、integer、boolean、array 和 object，嵌套内容由动作自行检查。
- permissions 列出权限名，mounts 列出可授予的权限组合。每个挂载必须精确匹配其中一组。多个权限不要复用同名。视图 query 必须是无参数的 read 动作，actions 为额外可调用动作的白名单。宿主会按当前权限过滤动作与组件。
- [main.js](studio/main.js) 是求值为同步函数表的表达式。每次调用使用新的 QuickJS。签名为 `action(input, host)`，通过 `host.get()` 读快照、`host.revision` 读版本、`host.set(next)` 提交写提案。返回符合 output 的对象，异常回滚。读动作不能更改状态。不能直接访问文件、网络、进程、原始 SQL 或代理脚本 API。每次 16 MiB 堆、250 ms 中断预算。输入 32 KiB、状态 128 KiB、输出 64 KiB。插件服务最多同时处理 8 个请求。
- 标准管理认证和浏览器 CSRF 保护外，`POST /_bifrost/api/plugins` 要求 `X-Bifrost-Plugin` 凭据。JSON 格式如 `{"op":"run","instance":"lab","action":"palette","input":{}}`。写动作还需 key，可选 revision 与 generation。list 返回实例版本和安装代次。describe 以 instance 查询，member 为当前实例的本人标识。基础管理操作包括 install（package 内含 manifest 对象、script 与可选 react 字符串）、create、mount、unmount、enable、disable、uninstall 和 audit，字段与 CLI 同名。缺权限返回 403，过期版本或键冲突返回 409，忙时返回 429。调用者身份不接受请求体传入。

## 两类视图

声明式 components 可以混排 form（action）、statistic（field）、table（field 和 columns）、list（field）和 chart（field 指向 `[{label,value}]`）。表单按动作的输入 schema 生成，初值取 example。数组展示最多前 200 项，长列表建议在动作中分页。

[view.js](studio/view.js) 使用沙箱内提供的 React 19 和 `Bifrost.mount(Component)`。组件 props 为 data（查询结果）、actions（有权限的动作名）、view、theme、locale、sdk。调用 `await sdk.run(name, input)` 得到回执。受审批保护的动作由宿主预览并确认，挂起时不可提示已执行。宿主提交后重新查询并更新 props。可使用 JSX 开发，用自选构建器输出普通 IIFE 脚本，指定经典 JSX 转换并引用全局 React。安装时 QuickJS 仅编译检查视图脚本。请使用兼容的普通 JavaScript，并在浏览器中测试挂载和渲染。不能使用外部 CDN、动态 import、父页面 DOM、宿主路由或管理密钥。消息只接受当前独立端口和白名单内动作，单个请求不超过 32768 个字符，每次只允许一个在途请求，两次请求至少间隔 150 ms。

## 升级、恢复与边界

如果已有只含 JSON 色样的旧版 studio 1.0.0，不能用同版本原地替换。执行 `bash examples/plugins/lifecycle/upgrade.sh ./studio-v2-local` 生成 2.0.0，在 `plugin history studio` 核对摘要，审查新增动作和权限后再执行 `plugin install ./studio-v2-local --replace-digest <摘要> --confirm-permissions`。此路径会撤销旧授权，须重新配置。历史色样不补发色点。备份覆盖包、实例快照、集合及索引，虚拟文件、通知和任务不随快照回退。


兼容升级保留合法授权和实例数据。未签名包更改内容时，先审查来源，再提供当前包摘要。扩权需重新确认并撤销原授权。升级、恢复及卸载前自动备份。执行 `plugin history studio` 查看版本和快照，`plugin backup studio` 手动备份。使用 `plugin disable studio` 停用，`plugin enable studio` 恢复。卸载使用 `plugin uninstall studio`，保留数据与历史，重装后重新授权。详见[签名分发、迁移、版本回滚与凭据恢复](lifecycle/README.md)。

仅安装已审查的本地包。iframe 使用不透明源、受限 CSP 和独立消息端口。隔离限制对管理台的访问，无法保证恶意页面不会滥用它被授予的显示数据、动作或浏览器资源。不要把含敏感数据的插件交给不受信任的视图。具有同用户任意文件或进程权限的程序需要另行使用操作系统级隔离。业务数据、回执和审计存储在数据目录的 plugins.sqlite3。备份时应包括 WAL，或在停服后复制。审计和回执未自动清理，需监控磁盘使用。
