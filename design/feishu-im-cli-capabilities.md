# 飞书 IM CLI & Admin API 能力补齐设计（Phase 1 P0 + Phase 2 核心 P1）

## 1. 背景与目标

`FeishuProvider` 底层已实现撤回消息、卡片更新、表情增删、单条与话题消息读取、媒体资源下载、Pin、群信息与权限自检等 30+ 个飞书 OpenAPI 能力，但此前 `bifrost im` CLI 与 `/_bifrost/api/im-gateway` Admin API 仅暴露了外发（`im send`）、配置与本地日志能力。

本设计补齐 Phase 1（全部 P0 高频刚需与安全护栏）与 Phase 2（核心 P1 群协同能力），并严格遵守安全红线：不暴露高打扰、高权限或不可逆破坏性的 P2 能力。

## 2. 模块化架构（严格控制单文件体量）

为避免既有历史大文件（`feishu.rs`、`handlers/im_gateway/messages.rs`、`commands/im.rs`）继续膨胀，新增代码全部拆分为独立内聚子模块：

| 层级 | 文件路径 | 职责 |
| --- | --- | --- |
| Feishu OpenAPI 层 | `crates/bifrost-admin/src/im_gateway/feishu/message_read.rs` | 泛化 `fetch_container_messages`（支持 `chat`/`thread`、`since`/`until`/`sort`/`limit<=100`/`page_token`）与 `fetch_message_with_options(expand_forward)` |
| Feishu OpenAPI 层 | `crates/bifrost-admin/src/im_gateway/feishu/message_ops.rs` | `recall_message_detailed`（错误码分类）、`edit_text_or_post_message`（`PUT /im/v1/messages/:id`）、`list_reactions` / `find_latest_self_reaction_id`、单条/合并/话题转发、3 类新长连接事件归一化 |
| Feishu OpenAPI 层 | `crates/bifrost-admin/src/im_gateway/feishu/chat_ops.rs` | `list_chats`（`GET /im/v1/chats`）、`list_chat_members`（分页 + `--contains` 成员校验）、`list_application_scopes`（`GET /application/v6/scopes`）、`invalidate_chat_info_cache` |
| 日志与类型层 | `crates/bifrost-admin/src/im_gateway/types.rs` / `message_log_store.rs` | 新增 `MessageStatus::Recalled`、`ImProviderAgentConfig.allow_non_self_recall`、`find_message_direction`、`mark_recalled` |
| Admin API 层 | `crates/bifrost-admin/src/handlers/im_gateway/message_ops.rs` | 消息撤回（强制自身消息护栏）、编辑、单条读取、表情增删查、媒体下载、3 种转发 |
| Admin API 层 | `crates/bifrost-admin/src/handlers/im_gateway/chat_ops.rs` | 群列表/信息/成员、远端 chat/thread 历史消息、Pin 增删查、Provider Scopes、3 类长连接事件本地状态同步 |
| CLI 层 | `crates/bifrost-cli/src/commands/im/message_ops.rs` | `im recall` / `edit` / `reaction` / `read` / `media download` / `forward` |
| CLI 层 | `crates/bifrost-cli/src/commands/im/chat_ops.rs` | `im history messages` / `pin` / `chat` / `provider scopes` |
| CLI Help & Skill | `crates/bifrost-cli/src/commands/im/help.rs`、`cli.rs`、`skills/bifrost/` | 补齐 `im send --help` 的 `--reply-to` / `--reply-in-thread`、区分本地 `im messages` 与远端 `im history messages`、同步 Skill 文档 |

## 3. Admin API 路由与契约

所有新路由挂载在 `/_bifrost/api/im-gateway` 下（`/chats` 路由严格匹配在 `/chat` 之前，避免前缀冲突）：

| 功能 | Method & Path | 关键参数 / 安全约束 |
| --- | --- | --- |
| 撤回消息 | `DELETE /messages/:message_id?provider_id=&allow_non_self=` | 默认仅允许撤回本机器人消息（先查本地 `message_log_store` `direction==outbound`，未命中回源 `fetch_message` 核验 `sender_type=="app"` 且匹配本应用 `app_id` / bot `open_id`）；非自身消息默认 `403` 拒绝，仅当同时传 `allow_non_self=true` 且 Provider 配置 `agent_config.allow_non_self_recall=true` 时放行；成功写入本地撤回标记与审计日志；`230011`/超时返回结构化 `409` JSON 回执 |
| 编辑消息 | `PATCH /messages/:message_id` | Body: `{ provider_id, kind: "text"\|"post"\|"card", text?, card? }`；`text`/`post` 走 `PUT /im/v1/messages/:id`（复用 `build_post_markdown_content`），`card` 复用 `patch_card`；透出 20 次编辑上限/非本人消息可读错误 |
| 读取单条消息 | `GET /messages/:message_id?provider_id=&expand_forward=true` | 复用 `fetch_message_with_options`，支持卡片正文与 `merge_forward` 子消息展开 |
| 添加表情 | `POST /messages/:message_id/reactions` | Body: `{ provider_id, emoji_type }`，返回 `reaction_id` |
| 查询表情 | `GET /messages/:message_id/reactions?provider_id=&emoji=&self_only=&page_size=&page_token=` | 支持按 `emoji` 与 `self_only`（仅本机器人）过滤 |
| 删除表情 | `DELETE /messages/:message_id/reactions/:reaction_id?provider_id=` 或 `DELETE /messages/:message_id/reactions?provider_id=&emoji=` | 按 `reaction_id` 直接删，或按 `emoji` 自动查找本机器人最新 `reaction_id` 后删除 |
| 远端会话/话题历史 | `GET /chats/:chat_id/messages`、`GET /threads/:thread_id/messages` | `limit` 默认 20、硬上限 100（超限返回 `400`）；支持 `since`/`until`（RFC3339 或 Unix 秒/毫秒）、`sort=asc\|desc`、`page_token` |
| Pin 管理 | `POST /pins`、`DELETE /pins/:message_id`、`GET /pins?chat_id=` | 直接复用 `chat_ui.rs` `create_pin` / `delete_pin` / `list_pins` |
| 群查询 | `GET /chats`、`GET /chats/:chat_id`、`GET /chats/:chat_id/members?limit=100&contains=` | 列表、详情（复用 `fetch_chat_info`）、成员列表及存在性校验 |
| 媒体下载 | `GET /messages/:message_id/resources/:file_key?provider_id=&type=image\|file` | 复用 `download_message_image_resource` / `download_message_file_resource` 返回二进制流；CLI 强制落盘至 `--out`（拒绝 `-`），绝不将原始字节输出到 stdout |
| 转发 | `POST /messages/forward`、`POST /messages/merge-forward`、`POST /threads/:thread_id/forward` | 复用与 `im send` 一致的 `destination`（`owner` / `target` / `direct`） |
| 权限自检 | `GET /providers/:id/scopes` | 分页拉取 `GET /application/v6/scopes`，返回 `granted` 与 `ungranted` 列表 |

## 4. 长连接事件补全

在 `normalize_feishu_event` 与 `event_loop` 补齐 3 类事件（均记录至 `event_store` 且不触发多余的 LLM 回复）：

1. `im.message.recalled_v1` → `message.recalled`：同步将 `message_log_store` 中对应 `message_id` 标记为 `MessageStatus::Recalled`（自动退出后续引用正文解析）。
2. `im.message.reaction.deleted_v1` → `message.reaction.deleted`：过滤非用户操作者（避免机器人自删循环），记录至事件历史。
3. `im.chat.updated_v1` → `conversation.updated`：失效对应 `chat_id` 的 `chat_info_cache`，若含 `after_change.name` 则同步刷新 `group_context_store` 群名。

## 5. 明确不开放的高危安全红线

遵循报告 4.3 节安全边界，本次与默认配置下**绝不实现或开放**：

- 加急消息（`urgent_app` / `urgent_sms` / `urgent_phone`）
- 批量群发与批量撤回（`batch_send`）
- 群成员增删、主动退群、通用建群、修改群信息/群权限、全员禁言、解散群
- 群公告、群顶部置顶横幅（Top Notice）、群页签（Chat Tabs）、群菜单（Menu Tree）写操作
