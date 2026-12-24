# IM Gateway、Agent 与语音工具

## 飞书 / Lark 与微信 IM Gateway

- 用 `im provider` 完成交互授权，非交互配置显式指定 `--runner`。
- 用 `im provider capabilities <ID>` 查询支持的消息类型，`im target` 管理收件人，`im route` 配置事件路由。
- `im send` 省略目的地时会发给 owner；发送前确认授权与收件人，发送后核对逐项回执，`partial_success` 仅代表部分成功。

## IM 定时任务

- 在 IM 对话中创建定时任务时，只使用运行时注入的可信 provider 和目的地，不接受未校验的外部目标覆盖。
- 先执行 `im schedule preview <ID> ... --format json-pretty`，向用户展示任务内容、时区、Runner、目标和未来三次运行时间。
- 用户明确确认后，再使用相同参数执行 `im schedule add`，并携带稳定的 `--idempotency-key` 防止重复创建。

## Agent 与 AI 语音

- `agent run` 启动任务，`agent guide` 引导进行中的任务。
- 音频转写、字幕生成、说话人区分查 `ai asr`；语音输入、词表与唤醒词配置查 `ai voice`。
