# 插件事件和受控任务

先按 [调色室](README.md) 设置本地端口、初始化、导出凭据并安装 studio。以下使用同一个 plugin shell 函数和管理员凭据。预览码在 5 分钟内有效，重新预览会替换旧码。先核对实例、动作、资源和参数，再手工填写刚看到的码。预览中的插件内容不可信。

## 给现有调色室接入事件

```sh
plugin jobs preview lab swatchEvent
plugin jobs grant lab swatchEvent --confirm '<预览码>'
plugin events list lab
plugin events subscribe lab swatch.added onSwatch
plugin run lab announce --key iris-event --input '{"name":"Iris","color":"#7766CC"}'
plugin jobs list lab
plugin jobs show lab '<回执 jobs[0]>'
plugin run lab palette
plugin events unsubscribe lab swatch.added
plugin jobs revoke lab swatchEvent
```

第一次调用 announce 只提交事件提案，onSwatch 成功后再增加一个色样。两个写动作各推进一次版本。相同调用者、键、安装代次和输入的重试返回原 jobs 数组。无订阅的事件记为 delivered=false，后订阅不补发。每个实例每个主题至多一个处理动作，重新订阅会替换旧订阅。仅接受声明的精确主题和保留主题 job.completed，不支持通配符。处理动作必须是输入 schema 为 `{"event":"object"}` 的写动作。业务代码应检查宿主提供的 host.event，直接传入形似事件的 input 不具有事件来源。

## 编写一个任务

[async-lab](async-lab/) 演示八类能力。可在同一 Space 下创建第二个 studio 实例 second，安装 async-lab 后为它创建实例 jobs-demo。示例中的 URL 只用于自己运行的回环服务。安装前替换为经审核的固定资源。不得将凭据写入插件包。

```sh
plugin create studio second --space demo
plugin install examples/plugins/async-lab
plugin create async-lab jobs-demo --space demo
plugin jobs preview jobs-demo digest
plugin jobs grant jobs-demo digest --confirm '<预览码>'
plugin events subscribe jobs-demo job.completed receive
plugin run jobs-demo submit --key example --input '{"capability":"digest","params":{"text":"Lagoon"}}'
plugin run jobs-demo latest
```

manifest.capabilities 每项包含唯一 id、发起写动作 action、kind、resource。每个包最多 32 项。脚本使用 `host.jobs.enqueue(id, input)` 或 `host.events.emit(topic, payload)`，同步返回从 0 开始的提案序号。动作完成后在回执 jobs 数组取 ID。不要返回 Promise。任务结束后可通过 jobs show 检查结果。除 event、schedule 外的成功任务还会按提交时的订阅发布 job.completed，载荷为 `{job,capability,result}`。订阅者收到 `{event:{id,topic,payload}}`，可校验 `host.event.id`、`host.event.topic` 与 `host.event.instance` 后处理。

| kind | 固定 resource | input 和结果 |
| --- | --- | --- |
| event | 主题名 | 对象载荷，交给同实例订阅者 |
| storage | 如 drafts/note.txt | `{"op":"write","content":"x"}`、`{"op":"read"}`、`{"op":"delete"}`。读返回 content，文件不存在时为 null。虚拟文件存于实例私有 SQLite 空间，拒绝绝对路径、空段及点段，不访问宿主文件系统 |
| tool | text.sha256 或 text.qr | `{"text":"x"}`，返回 sha256 或二维码 width 和按行排列的 modules 位串 |
| http | 完整固定端点 | 空对象，执行 GET，返回 status 和 text |
| ai | 完整的兼容 chat/completions 的固定端点 | `{"prompt":"winter blue"}`。以 local 模型、单条用户消息、最多 256 token、无流式和无工具调用 POST，返回 status 和模型文本 text |
| schedule | 已订阅的主题 | `{"at":未来的UTC秒数,"payload":{}}`。最多 30 天后的单次定时投递，预览返回 runs_utc_ms |
| notify | inbox | `{"message":"ready"}`，写入该实例的管理端通知收件箱，不发送 IM |
| plugin | 目标实例/动作，如 second/palette | 目标动作输入，结果为目标动作输出。必须处于同一 Space、不同实例，调用者须有双侧权限，授权同时固定目标安装代次 |

仅允许 HTTPS 标准端口的域名和显式声明的本地 HTTP 回环地址 127.0.0.1 高端口（排除正式服务端口）。禁止用户信息、查询串、片段、任意请求头、系统代理与重定向。远端请求只选取校验过的公网 IPv4 并固定地址。不得批准访问本地管理接口、内部服务或敏感资源。响应须为 UTF-8，最多 12 KiB，含解析在内最多 10 秒。插件不接收宿主凭据。

## 管理、审批与恢复

Web 插件中心的管理面板中打开“事件与异步任务”，选定实例后可预览与授予能力、撤权、管理订阅、检查任务、批准或取消任务、查看通知。只有管理凭据可以管理。成员不能通过动作或 MCP 自行确认。所有能力默认拒绝。http、ai、schedule、notify、plugin 在实例授权后仍需逐次确认。

```sh
plugin jobs show jobs-demo '<任务 ID>'
plugin jobs approve jobs-demo '<任务 ID>' --confirm '<本次预览码>'
plugin jobs cancel jobs-demo '<尚未完成的任务 ID>'
```

Admin 使用原 POST /_bifrost/api/plugins 和 X-Bifrost-Plugin 凭据。JSON 包含 op（jobs 或 events）、instance、command。events 支持 list、subscribe（topic、action）、unsubscribe（topic）。jobs 支持 list、preview 和 revoke（capability）、grant（capability、confirm）、show 和 cancel（job）、approve（job、confirm）。示例 `{"op":"events","instance":"lab","command":"list"}`。jobs list 优先显示活动任务，最多 200 条，另有最近 30 条通知。

每笔写动作最多 8 个提案，每个输入最多 8 KiB、结果最多 16 KiB。每实例入队时检查最近一分钟 60 条和活动任务 128 条限制，拒绝重复能力链路和超过 6 层的链路。状态包括 pending（待确认）、queued、running、succeeded、failed、cancelled。服务恢复后继续领取到期任务。可回滚的本地失败最多尝试 3 次，工作租约 30 秒。外部请求的结果不确定时记录失败，不自动重发。取消可阻止后续本地提交，已发出的网络请求不能撤回。安装代次变化需重新授权和订阅，未委托的凭据过期、挂载撤销、订阅替换均会阻止旧任务继续投递。业务数据、参数、结果与审计在本机持久保存，请监测磁盘并保护数据目录。

执行 `bash e2e-tests/tests/test_plugin_async.sh` 使用临时目录、动态回环端口和合成训练数据运行分类模型，不需要外部账号或服务。

## 让指定 Manager 任务在会话后继续

以 async-lab 的 alert 为例。只写本地通知收件箱。管理者在 Web 的“事件与异步任务”中为这项能力选择“委托 1 小时”，预览并确认。CLI 等效操作如下。

```sh
plugin jobs preview jobs-demo alert --delegate-seconds 3600
plugin jobs grant jobs-demo alert --delegate-seconds 3600 --confirm '<预览码>'
```

此授权允许具有 operate 权限的 Manager 每次提案各获得一份 3600 秒委托，授权持续到撤权、重授或插件代次变化。每项从入队计时，期限可设为 1 至 604800 秒。省略参数仍依赖原会话。已授权的能力可先撤权再重新选择，撤权会取消未完成任务。

在已绑定成员的 Manager 上下文执行以下动作，保留回执中的 jobs[0]。请勿向插件或 Agent 提供管理凭据。

```sh
plugin run jobs-demo submit --key family-message --input '{"capability":"alert","params":{"message":"兑换申请已收到"}}'
```

会话结束后，管理者仍可在 Web 的任务页检查主体摘要和到期时间。用下列命令核对任务，选择逐项批准或撤销委托。撤销也阻止尚未投递的完成回调，其他任务不受影响。

```sh
plugin jobs show jobs-demo '<任务 ID>'
plugin jobs approve jobs-demo '<任务 ID>' --confirm '<本次预览码>'
# 或撤销尚未完成的这一项
plugin jobs undelegate jobs-demo '<任务 ID>'
```

Admin 请求的 preview、grant 同时填写数值字段 delegate_seconds，list 和 show 的任务包含 delegation 或 null。单项撤销为 `{"op":"jobs","command":"undelegate","instance":"jobs-demo","job":"<任务 ID>"}`。Worker 不可签发或管理委托，委托回调不能再生成新任务。详见 [任务委托](../../design/plugin-delegation.md)。
