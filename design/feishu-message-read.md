# 飞书消息读取与引用

## 目标与边界

接收事件、单聊和群聊引用、话题根消息使用同一套正文和资源提取规则。用户转发的聊天记录作为一条消息交给 Runner，子消息不单独派发，不改变外层发件人、群聊触发条件和机器人身份。已有的附件数量、大小、下载失败提示和文件落盘规则见[引用附件设计](feishu-referenced-message-attachments.md)。

核对依据为飞书开放平台的[接收消息内容结构](https://open.feishu.cn/document/uAjLw4CM/ukTMukTMukTM/im-v1/message/events/message_content.md)、[接收事件](https://open.feishu.cn/document/server-docs/im-v1/message/events/receive.md)、[获取指定消息](https://open.feishu.cn/document/server-docs/im-v1/message/get.md)、[消息资源下载](https://open.feishu.cn/document/server-docs/im-v1/message/get-2.md)、[卡片 1.0](https://open.feishu.cn/document/uAjLw4CM/ukzMukzMukzM/feishu-cards/card-json-structure.md) 和[卡片 2.0](https://open.feishu.cn/document/uAjLw4CM/ukzMukzMukzM/feishu-cards/card-json-v2-structure.md)。

## 飞书消息类型兼容矩阵

| 消息类型 | 读取内容 | 资源与降级 |
| --- | --- | --- |
| `text` | 原文及 @ 占位符 | 兼容字符串与对象消息体 |
| `post` | 标题、段落、`text/md/a/at/br/code_block/hr/emotion`，优先非空 `content_v2`，回退 `content` | 两种表示中的 `img/media`、Markdown 图片、封面和文件按 key 去重 |
| `image`、`file` | 图片或文件资源、文件名、MIME 和大小 | 独立下载，缺少资源标识时显示类型 |
| `audio`、`media`、`video` | 语音、视频、时长、文件名 | 提取音视频文件和封面，不承诺转写 |
| `sticker`、`folder` | 表情包标记、文件夹名称 | 不把 key 作为普通文件下载 |
| `interactive`、`card` | 接收态、卡片 1.0/2.0、标题、正文、多语言、分栏、折叠面板、表格、图片替代文字 | CardKit 仅有 ID 时用默认表示重读一次。过滤按钮、回调值和操作 URL，不下载卡片内图片 |
| `merge_forward` | 回查父消息与多层子消息，保留顺序、发送者和独立 @ 上下文 | 用最外层 ID 尝试下载，平台可拒绝并返回 234043。保留文字和资源描述，引用下载失败时提示 |
| `share_chat`、`share_user` | 群名片与个人名片中的名称、标识 | 不额外查询通讯录 |
| `system`、`red_packet`、`hongbao` | 邀请、分隔线模板与红包文字 | 不展开未识别的模板变量 |
| `location`、`video_chat` | 地点、坐标或通话主题与开始时间 | 只使用返回字段 |
| `todo`、`vote` | 任务 ID、富文本摘要、截止时间或投票主题与选项 | 提取任务富文本中的资源 |
| `calendar`、`general_calendar`、`share_calendar_event` | 标题、起止时间与地点 | 毫秒时间戳转换为 UTC 时间 |
| 未知类型、撤回、空内容 | 类型与可见摘要、撤回提示或类型占位 | 不把完整未知 JSON、已撤回正文或回调数据传给模型 |

## 读取流程

- 普通和并发入站先标准化消息体，共用引用和资源处理。通过单聊 owner 校验后，合并转发或缺少正文的卡片才需要补读。普通群消息沿用原有入账和触发规则。
- 回查按请求的消息 ID 选择根消息，在所在会话验证通过后才消费正文和资源。合并转发按 `upper_message_id` 分组，同级按创建时间稳定排序，缺少时间的排在末尾，深度优先展开。缺少上级 ID 的同级项按直属子消息处理。若子消息全为空白文本且没有撤回项，使用父消息正文。重复 ID、孤立分支和循环不会触发二次派发。上限为 200 条、8 层嵌套转发和约 16000 字符，超限提示截断。
- 子消息资源保留来源 ID，下载使用最外层转发 ID。SQLite 保存可恢复的消息体，引用及跨设备话题的附件按需重新下载，避免保存二进制。引用本地机器人已发送的回复可沿用日志，收到的单聊消息则重新回查，防止预览覆盖原文。
- 资源接口对合并转发的支持受平台限制。测试分别模拟资源可用和平台拒绝，不能据此推断所有租户都能下载。真实验证见[飞书读取用例](../human_tests/feishu-message-read.md)。
