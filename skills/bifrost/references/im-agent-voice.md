# IM Gateway、Agent 与语音工具

## 飞书 / Lark 与微信 IM Gateway

- 用 `im provider` 完成交互授权，非交互配置显式指定 `--runner`。
- 用 `im provider capabilities <ID>` 查询支持的消息类型，`im provider scopes <ID>` 自检飞书应用已授/未授权限，`im target` 管理收件人，`im route` 配置事件路由。
- `im send` 省略目的地时会发给 owner；支持 `--reply-to <MESSAGE_ID>`（别名 `--reply-to-message-id`）与 `--reply-in-thread` 引用/话题回复；发送前确认授权与收件人，发送后核对逐项回执，`partial_success` 仅代表部分成功。
- 飞书消息生命周期与协同子命令（统一支持 `--provider <ID>` 缺省推导单一启用飞书 provider 与 `--format human|json|json-pretty`）：
  - 撤回：`bifrost im recall <MESSAGE_ID>`（默认仅允许撤回本机器人发出的消息，非自身消息被拒绝；仅在明确授权且 provider 配置启用 `allow_non_self_recall` 时才允许 `--allow-non-self`）。
  - 原地编辑：`bifrost im edit <MESSAGE_ID> (--text <TEXT> | --post <MD> | --post-file <PATH> | --card-file <PATH> | --card-json <JSON>)`。
  - 表情回复：`bifrost im reaction add <MESSAGE_ID> --emoji <EMOJI>`、`list <MESSAGE_ID> [--emoji <EMOJI>] [--self-only]`、`delete <MESSAGE_ID> (--reaction-id <RID> | --emoji <EMOJI>)`。
  - 远端读取与历史：`bifrost im read <MESSAGE_ID> [--expand-forward]` 与 `bifrost im history messages (--chat-id <ID> | --thread-id <ID>) [--limit 20] [--since <RFC3339|unix>] [--until <RFC3339|unix>] [--sort asc|desc]`（`--limit` 硬上限 100；注意 `bifrost im messages list` 仅查本地网关日志库）。
  - 群协同与附件：`bifrost im pin <add|delete|list>`、`bifrost im chat <list|info|members>`（`members` 支持 `--contains <OPEN_ID>`）、`bifrost im media download <MESSAGE_ID> --file-key <KEY> --type <image|file> --out <PATH>`（只写本地文件不输出二进制到 stdout）、`bifrost im forward (<MESSAGE_ID> | --merge <ID1> <ID2>... | --thread <THREAD_ID>) (--owner | --target <ALIAS> | --chat-id <ID> | --receive-id-type <T> --receive-id <ID>)`。

## Agent Manager 定时唤醒任务（推荐）

- 在 Agent Manager 模式下，统一使用 `bifrost agent schedule` 管理定时唤醒管家的任务（支持一次性 `--at <RFC3339|ms>` / `--in <15m|2h|1d>`、周期 `--cron <EXPR> --timezone <IANA_TZ>` 与固定间隔 `--every <15m|60000>`）：
  - 预览：`bifrost agent schedule preview "<NAME>" --provider <ID> --target <DEST> --target-mode <MODE> (--cron ... --timezone ... | --every ... | --at ... | --in ...) --prompt "<INSTRUCTIONS>" [--check-cmd "<CMD>" | --check-script-file <PATH>] [--check-timeout-secs <N>] --json`
  - 创建：把 `preview` 替换为 `add`，并携带稳定的 `--idempotency-key <KEY>`。
  - 运维：`bifrost agent schedule list | get <ID> | update <ID> [--check-cmd "<CMD>" | --check-script-file <PATH> | --clear-check] [--check-timeout-secs <N>] | pause <ID> | resume <ID> | run <ID> | logs <ID> | delete <ID>`。
- 成本与降噪建议：周期巡检优先配合 `--check-cmd "<CMD>"` 零 Token 前置脚本门控（退出码 0 且 stdout 为空或 `NO_ACTION` 时直接短路，不触发模型、不发消息、消耗 0 Token；有变更输出时自动注入 `[Preflight Check Output]` 唤醒模型）；未配前置门控的高频巡检优先 `--session-mode isolated_manager --delivery auto --effort low`（无异常直接回复 `NO_ACTION` 静默，也可用 `--delivery on_failure_only` 仅在失败/超时时告警）；纯脚本告警任务可用 `bifrost im schedule add ... --script "<CMD>" --delivery <auto|on_failure_only|always|silent>` 实现全链路零 Token 静默/直发/仅失败告警。连续失败自动熔断后用 `resume` 一键复位恢复。
- 安全边界：后台 Worker 禁止创建或修改 Manager 定时任务；单 Provider 受活跃任务配额与最小间隔护栏保护。

## 传统 IM 定时任务（Direct / Script）

- 在 IM 对话中创建定时任务时，只使用运行时注入的可信 provider 和目的地，不接受未校验的外部目标覆盖。
- 先执行 `im schedule preview <ID> ... --format json-pretty`，向用户展示任务内容、时区、Runner、目标和未来三次运行时间。
- 用户明确确认后，再使用相同参数执行 `im schedule add`，并携带稳定的 `--idempotency-key` 防止重复创建。

## Agent 与 AI 语音

- `agent run` 启动任务，`agent guide` 引导进行中的任务。
- 音频转写、字幕生成、说话人区分查 `ai asr`；语音输入、词表与唤醒词配置查 `ai voice`。
