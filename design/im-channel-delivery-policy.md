# IM 分层投递与微信会话保护

基线为 `a01deced`。本设计更新 [微信原生进度](weixin-native-agent-experience.md) 的默认推送策略和 [Agent 外发上下文](im-agent-outbound-context.md) 的回执语义。

## 依据与边界

[腾讯客户端协议](https://github.com/Tencent/openclaw-weixin/blob/main/docs/protocol.md) 描述用户消息、上下文、Typing 和 sendmessage，并未给出服务端剩余额度。[#202](https://github.com/Tencent/openclaw-weixin/issues/202) 中约 10 条、约 24 小时属于社区观察。[#142](https://github.com/Tencent/openclaw-weixin/issues/142) 记录限流现象。不能据此将所有准备失败或网络错误判为限流。

## 分层

1. 业务表达意图。普通 Agent 和管家自动最终回复、合并的 Worker 回调、待决策、主动通知、附件、工具进度有各自优先级。Worker 日志保留工具明细，可按任务号查询。管家简单问题只回结论，长任务允许一次确认，多个任务的关键变化合并，用户可用文字继续任务。
2. 策略读取 ImChannelCapabilities。可更新卡片的通道沿用进度注册表、线程、交互和附件。依赖上下文的通道采用保守预算，未知组合只提供可支持的文本，禁止推断卡片能力。策略区分可丢弃进度、主动发送与必须保存的结果。运行时提示优先于旧工作区的逐步汇报规则，不覆盖用户文件。
3. Provider 负责渲染与错误分类。复用 WeixinProgressSession 维护 run_id 和 Typing，管家默认关闭逐工具 Type 11/12，直接模式显式结构化进度也按请求计数。所有 iLink sendmessage 都进入同一准入点，包括每个 bundle part、媒体和超长分片。Typing 不产生聊天消息，失败可降级。飞书不启用微信窗口。

## 状态与恢复

- 按 provider、账号、绑定身份和收件人隔离。在数据目录复用 LocalSecretKey 加密上下文和待发内容。主进程与 IM Worker 在同一把文件锁内读最新状态、预扣和原子落盘，再释放锁发 HTTP。未确认也保留扣减。旧版仅按账号保存的 token 缺少来源及时间，升级后等新来信重新建立窗口。
- 只从真实 getupdates 的有效用户消息刷新。事件标识持久去重，重复、回放、合成回调、机器人消息不能续期。明确限流与失效关闭当前窗口，下一次有效来信恢复。临时失败不封窗。仅明确超长才分片，部分成功只保留未确认部分。
- 发送重要结果前持久登记，确认后删除。下次有效入站合并补发，给当前最终回复留位。稳定 client_id 用于未确认重试。服务端未承诺幂等，网络断开或确认落盘前崩溃时无法保证端到端恰好一次。媒体按独立请求预算，上传失败由调用方处理。不可写、损坏或存储满显式报错。
- 默认每窗口估计 8 次、23 小时，最后 2 次仅留给最终结果。可用服务进程环境变量 `BIFROST_WEIXIN_SEND_LIMIT`、`BIFROST_WEIXIN_WINDOW_SECS`、`BIFROST_WEIXIN_FINAL_RESERVE` 调整。所有进程使用一致配置。`im provider capabilities <id> --format json` 报告本地估算与待发数，禁止将其解释为服务端配额。延后不作为已送达，CLI 检查逐项回执。

## 可见进展与多格式协商

- 管家与 Worker 也进入进度注册表。每轮独立 run，Worker 绑定短任务号。按会话合并活跃任务，长任务默认提供一次可读进度，按阶段、工具类别和成功失败计数呈现计划、当前动作和下一步。忽略思维、文本增量、参数和输出。Typing 共享生命周期。原生工具开始必须同时留出结束预算，乱序、重复和无对应开始的结束不发送。取消或切换时关闭未结束的工具。默认管家使用摘要，直接模式保留结构化能力，环境变量可选择结构化加摘要。
- CLI 与 API 按有序内容逐项协商。文本文件、链接、富文本、图文、视频与音频文件、引用、卡片选项和进度共用相同目标校验与回执。自动模式允许声明过的有损转换，显式原生要求无法满足时拒绝。卡片只提取可见区域，引用文本与原生回复分开。音频文件不声明为语音气泡。工具入口只接受标识和有限状态，不能指定内部优先级。

## 操作与接入

启动服务前设置环境变量。发送上限限制为 2–100，最终预留为 1 至上限减 1，窗口为 1–604800 秒。默认只预留最后一次给当前最终答复，另一次可用于决策、合并补发或 Worker 结果。修改估计值不会重置已有计数。首次长任务摘要兼作确认，约 5 秒后发送，同一来信窗口不重复。摘要内最多显示 8 项。设置 `BIFROST_WEIXIN_PROGRESS=summary` 仅推摘要，`native` 追加受预算保护的工具事件。显式 CLI 工具事件按调用发送，与自动模式共用额度。结束失败、取消统一使用 failed。原生工具事件投递失败时自动摘要仍独立工作。未知通道需声明目标、格式、会话和交互能力；未声明的发送格式拒绝，无法修改消息时采用精简回复。

| `bifrost im send PROVIDER --owner` 附加参数 | API parts 的 type 和字段 | 微信实际呈现 | 飞书 |
| --- | --- | --- | --- |
| `--text`、`--text-file` | text / text | 文本、换行、链接 | 文本 |
| `--post`、`--markdown` 及对应 `-file` | post 或 markdown / text | 可读文本 | 富文本或卡片 |
| `--image`、`--file`、`--image-key`、`--file-key` | image / image_key，file / file_key | 图片、文件，匹配视频时按视频 | 图片、文件 |
| `--video`、`--audio` | video 或 audio / file_key | 视频、音频文件 | 文件 |
| `--quote` | quote / text | 引用摘录，无关联 | 引用摘录 |
| `--card-json`、`--card-file`、`--card-title` 与 `--card-text` | card / card | 标题、正文和选项，无回调，快捷图文拆为图片和文本 | 原生卡片 |
| `--progress start\|success\|failed\|cancelled` | progress / task_id, run_id, tool_id, tool_name, state | Type 11/12 | 独立文本，自动任务仍使用各自进度卡 |
| `--progress running\|waiting\|checking` | progress / task_id, run_id, state | 共享摘要位 | 状态文本 |

`POST /api/im-gateway/messages/send` 接收有序 parts。图文按顺序组合，快捷卡片附加在末尾。文件由 CLI 先上传取 key。设置 `require_native: true`（CLI `--require-native`）拒绝有损转换。显式 native_card、原生回复、线程、建议按钮需相应能力。每个 receipt 提供请求类型、送达形式、状态和适用的告警、错误及回执标识。只有 success 表示成功，deferred 是已排队，混合结果逐项处理。客户端对同一操作应复用 idempotency_key。示例请求如下。

```json
{"provider_id":"wx","destination":{"mode":"owner"},"idempotency_key":"job7-run2-t1","parts":[{"type":"progress","task_id":"wt_7","run_id":"r2","tool_id":"t1","tool_name":"read_file","state":"start"}]}
```

`bifrost im send wx --owner --progress success --task-id wt_7 --run-id r2 --tool-id t1 --tool-name read_file --format json` 使用同一组标识收尾。管家可通过 `bifrost agent status wt_7 --json` 和 `bifrost agent logs wt_7 --json` 查看详情。用户可回复 `/manager_choice wt_7 0` 选择首项，或发送任务号与新指令继续。普通 Agent 和管家原生询问用消息附带的 `/uir_answer <ID> <序号>` 回答，映射仅在当前进程有效 30 分钟。换绑后旧任务不得投向新账号。私有工具载荷不会进入进度，会话文件仅保存脱敏阶段、去重摘要、加密的待投递正文及配对状态。

## 验证边界

隔离 mock iLink 验证 HTTP 载荷、CLI/API 回执、并发恢复和进度生命周期。真实客户端是否展示或计费 Type 11/12、Typing、音视频播放、实际配额和服务端幂等未知。禁止在真实账号上探测。文本窗口保留最近 4096 个入站 ID 和 1024 个确认记录，单文件上限 16 MiB。崩溃中断的请求保留 60 秒租约，后续新来信触发重试。绑定变化或密钥不可读时拒绝继承旧上下文。媒体本地上传键限定在上传时的账号绑定且有时效，失败不持久化二进制。
