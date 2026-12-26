# 飞书群聊 @ 默认自动建话题回复与开关

## 目标与背景

当飞书机器人在群聊主界面被人 `@` 时，默认直接回复到群主时间线会产生多轮消息刷屏（即时确认、Worker 进度卡、选择卡片、最终总结、后续追问），打扰群内其他成员。

本特性为飞书 Provider 引入「群聊 @ 默认话题模式」：

- **默认开启（`group_reply_in_thread = true`）**：机器人在飞书群主界面（`thread_id == None`）被触发时，全部回复统一以 `reply_in_thread = true` 回复触发消息 `om_root`，由飞书自动围绕 `om_root` 创建话题，所有相关回复、进度卡、选择卡、Worker 进度卡与回调、以及 Agent 主动发送都收拢在同一话题内。
- **可切换纯群模式（`group_reply_in_thread = false`）**：用户可随时通过 WebUI、Admin API 或 CLI 关闭开关，100% 切回原有群主界面直接回复与单群共享会话行为。

## 特性开关（全栈一致，默认 `true`）

| 层级 | 字段 / 参数 | 缺失默认 | 说明 |
| --- | --- | --- | --- |
| Rust 配置 | `ImProviderAgentConfig.group_reply_in_thread: Option<bool>` | `None` → 生效 `true` | `ImProviderConfig::effective_group_reply_in_thread(&self) -> bool` |
| Admin API | `POST/PATCH/GET /api/im-gateway/providers` 中 `agent_config.group_reply_in_thread` | `true` | `null` 恢复默认，`false` 切回纯群模式 |
| CLI | `bifrost im provider add/update ... --group-reply-in-thread <true\|false>` | 默认不传（生效 `true`） | 同步在 `bifrost agent spawn` 增加 `--reply-in-thread` |
| WebUI | 设置 → IM Gateway → Provider 编辑/创建表单「群聊 @ 默认话题模式」开关 | `true` | 仅对飞书语义生效，展示清晰开关与说明文案 |

旧配置 JSON 不含 `group_reply_in_thread` 字段时反序列化为 `None`，经 `effective_group_reply_in_thread()` 自动启用话题模式，向后兼容。

## 生效条件与边界

自动建话题仅在同时满足以下条件时触发：

1. `provider.provider_type == ImProviderType::Feishu`
2. `is_feishu_group_event(event)` 为 `true`（`chat_type == "group"` 且非空 `chat_id`）
3. 当前事件未处于既有话题中（`event.message.thread_id` 为空或 `None`）
4. `provider.effective_group_reply_in_thread() == true`
5. 事件包含非空 `event.source.message_id`（即 `om_root`）

不受影响的边界：

- **关闭开关（`group_reply_in_thread = false`）**：群主界面全部走原纯群模式（`reply_in_thread = false`，会话 key 为 `im:{provider_id}:group:{chat_id}`）。
- **已在话题中的群消息（`thread_id.is_some()`）**：无论开关开启或关闭，始终保持在原话题内以 `reply_in_thread = true` 回复。
- **私聊（P2P `direct`）、飞书云文档评论（`doc_comment`）与非飞书 Provider（Weixin/WeChat/Webhook）**：完全不受该开关影响。

## 全链路话题回复与 Outbound Context 注入

在统一辅助模块 `crates/bifrost-admin/src/handlers/im_gateway/feishu_auto_thread.rs` 中集中封装判断与落库逻辑：

1. **统一回复目标解析**：`resolve_event_thread_reply_target(provider, event) -> Option<EventThreadReplyTarget>`
   - 已在话题中（`thread_id.is_some()`）：返回 `reply_to = message_id/root_id`、`reply_in_thread = true`、`existing_thread_id = Some(thread_id)`。
   - 群主界面且开启自动建话题：返回 `reply_to = om_root`、`reply_in_thread = true`、`existing_thread_id = None`、`auto_thread_root_message_id = Some(om_root)`。
   - 其余情况（纯群模式、私聊、非飞书）：返回 `None`。
2. **覆盖所有回复表面**：
   - 普通回复卡片 & Manager `post` 富文本气泡（`agent_reply.rs`）；
   - ExternalRunner 进度卡与终态回复（`event_loop/external_runner.rs`、`progress_card.rs`）；
   - 交互选择卡片（`agent_choice_card.rs` 的 `/models`、`/effort`、`/resume` 回退卡片及 `send_user_input_choice_card`）；
   - slash 命令回复、错误/拒绝提示回复、`direct_reply` 与附件提示（`event_loop.rs`）；
   - **`[Bifrost IM Outbound Context]`**（`agent_outbound_context.rs` & `manager/mod.rs`）：
     - `bifrost im send` 模板自动携带 `--reply-to '<om_root>' --reply-in-thread`；
     - `bifrost agent spawn` 模板自动携带 `--reply-to '<om_root>' --reply-in-thread`（当话题 ID 已知时同时携带 `--thread-id '<omt_xxx>'`）；
   - **Manager Worker 进度卡、Worker Choice Card 与回调汇总**（`manager/mod.rs`、`manager/progress_card.rs`、`manager/callbacks.rs`、`manager_store.rs`）：
     - `ManagerTask` 新增持久化字段 `im_reply_in_thread: bool`（SQLite 增量迁移 `ALTER TABLE im_manager_tasks ADD COLUMN im_reply_in_thread INTEGER NOT NULL DEFAULT 0`）；
     - 即使在首条 `omt_xxx` 尚未生成前就 `spawn` 了 Worker，Worker 进度卡、提问卡片与回调消息仍以 `reply_to = om_root, reply_in_thread = true` 发送并自动归入同一话题。

## `SendResult.thread_id` 自动捕获与 `FeishuThreadBinding` 落库

1. `SendResult` 新增可选字段 `pub thread_id: Option<String>`（`#[serde(default, skip_serializing_if = "Option::is_none")]`）。
2. `FeishuProvider` 在解析 `/open-apis/im/v1/messages/{message_id}/reply`（及 `/messages`）响应时提取 `data.thread_id`（去空白、非空），并沿 `FeishuMarkdownDelivery` 与 `ProgressCardMessageInfo` 透出。
3. 任意首条携带 `reply_in_thread = true` 的回复成功返回 `thread_id = Some("omt_xxx")` 后——无论是：
   - Manager 的 1-line immediate ack（`POST /api/im-gateway/messages/send` -> `messages.rs`），
   - Worker 进度卡或 Worker 提问卡片（`manager/progress_card.rs`、`manager/mod.rs`），
   - ExternalRunner 进度卡（`event_loop/external_runner.rs`），
   - Manager `post` 气泡、普通卡片、Choice Card、slash/错误回复（`agent_reply.rs`、`agent_choice_card.rs`），
   均立即幂等写入 `ImGroupContextStore` 的 `im_feishu_thread_bindings`：
   - `provider_id`: 当前 Provider ID
   - `chat_id`: 当前群 `chat_id`
   - `feishu_thread_id`: 飞书返回的 `omt_xxx`
   - `root_message_id`: 触发消息 `om_root`
   - `derived_session_key`: `im:{provider_id}:group:{chat_id}:thread:root:{om_root}`（canonical 基 key，Direct 模式在运行时加 `:direct:` 前缀，与既有 `im_feishu_thread_bindings` 约定完全一致）
   - `source_kind`: `"auto_thread"`
   - `state`: `"ready"`
   - 同时调用 `initialize_feishu_thread_session_settings` 从父群继承 `work_dir` 与 `runner_id`（若已设置则不覆盖）。
4. 当 `ManagerTask` 的进度卡或回调首次拿到 `omt_xxx` 时，同时回填 `im_manager_tasks.im_thread_id = omt_xxx`，后续 `CallbackRoute` 与 Worker 续卡可直接使用真实 `omt_xxx`。

## 多 `@` 并发隔离与会话状态流转

### 会话 Key 设计

| 场景 | `group_reply_in_thread` | Canonical Session Key（Manager 模式） | Direct 模式运行时 Key |
| --- | --- | --- | --- |
| 群主界面 `@Bot`（AgentTrigger） | `true`（默认） | `im:{pid}:group:{chat}:thread:root:{om_root}` | `im:{pid}:direct:group:{chat}:thread:root:{om_root}` |
| 群主界面管理 slash（`/cwd`/`/runner`/`/clear`/`/status` 等） | `true` / `false` | `im:{pid}:group:{chat}` | `im:{pid}:direct:group:{chat}` |
| 群主界面 `@Bot`（AgentTrigger） | `false`（纯群模式） | `im:{pid}:group:{chat}` | `im:{pid}:direct:group:{chat}` |
| 自动建出话题 `omt_xxx` 内的后续 `@Bot` | 任意 | 命中 `FeishuThreadBinding` → 复用 `binding.derived_session_key`（即 `im:{pid}:group:{chat}:thread:root:{om_root}`） | 自动补 `:direct:` 前缀，精准命中同一会话 |
| 普通/历史既有话题 `omt_yyy`（无 auto_thread binding） | 任意 | 既有派生机制 `im:{pid}:group:{chat}:thread:{omt_yyy}` | 自动补 `:direct:` 前缀 |

### 状态流转

```text
[群主界面 Alice @Bot (om_A)]                 [群主界面 Bob @Bot (om_B)]
          │                                            │
          ▼                                            ▼
  独立 Session Key:                            独立 Session Key:
  im:p:group:c:thread:root:om_A               im:p:group:c:thread:root:om_B
  (并发运行，互不阻塞/串台)                      (并发运行，互不阻塞/串台)
          │                                            │
          ▼ 首条 reply_in_thread=true                  ▼ 首条 reply_in_thread=true
  Feishu 返回 omt_A                            Feishu 返回 omt_B
          │                                            │
          ▼ 幂等落库 FeishuThreadBinding               ▼ 幂等落库 FeishuThreadBinding
  (p, c, omt_A) -> derived_session_key=       (p, c, omt_B) -> derived_session_key=
    im:p:group:c:thread:root:om_A               im:p:group:c:thread:root:om_B
          │                                            │
          ▼ Alice 在 omt_A 内继续 @Bot 追问            ▼ Bob 在 omt_B 内继续 @Bot 追问
  1) mailbox_session_key 查询 binding 命中:
     - 若 Turn 1 仍在运行 → 直接投递到原活跃 mailbox (Guide/Queue)
     - 若 Turn 1 已结束   → prepare_group_inbound_dispatch 命中 binding，
       无缝恢复原 session_state（沿用同一 external_thread_id / work_dir / runner_id）
```

### 关键细节

- **群级上下文与配置继承**：
  - 自动建话题首轮仍复用 `ImGroupContextStore::prepare_turn`，消费 `(last_assigned_seq, trigger_seq]` 区间并推进群游标；由于每个自动话题都是新会话，首轮均注入群名称与群 ID（`include_group_info = true`），且两人并发 `@` 时各自消费独立区间不重复。
  - `work_dir_by_session` 与 `runner_id_by_session` 在读取时支持 canonical key（兼容 `:direct:` 前缀），若自动话题尚无独立覆盖值则自动回退继承父群 `im:{pid}:group:{chat}` 的 `work_dir` 与 `runner_id`；后续在话题内执行 `/cwd` 或 `/runner` 只更新该话题的 `im_feishu_thread_bindings` 记录，不污染主群或其他话题。
- **管理命令与群主界面 slash**：
  - 群主界面的 `/cwd`、`/runner`、`/clear`、`/status`、`/help` 等 `SystemCommand` 仍作用于群级 `im:{pid}:group:{chat}`（便于管理整个群的默认目录与 Runner），但在 `group_reply_in_thread = true` 时其回复仍以 `reply_in_thread = true` 回复到触发消息（或按既有临时卡片策略静默送达），不刷屏群主时间线。
- **按 `root_message_id` 反查**：
  - `ImGroupContextStore` 提供 `feishu_thread_binding_by_root_message(provider_id, chat_id, root_message_id)`，供 `handle_spawn_task` 在 Manager 先发 ack 后 spawn Worker 时直接拿到真实 `omt_xxx`。

## 验证矩阵

- Rust 单元与 HTTP 集成测试：
  - 配置反序列化默认 `true`、显式 `false`/`true`/`null` PATCH 与持久化；
  - `SendResult.thread_id` 解析（含缺失、空白、正常 `omt_...`）；
  - 自动建话题全链路：`agent_reply`（卡片 + Manager `post`）、进度卡与终态回复、Choice Card（含 `send_user_input_choice_card`）、slash 命令与错误回复、Outbound Context（`bifrost im send` 与 `bifrost agent spawn`）、Manager Worker 进度卡与回调；
  - `FeishuThreadBinding` 自动落库、首轮运行中续聊（live mailbox）、首轮结束后续聊（resume 同一 `session_key` / `external_thread_id`）、多 `@` 并发隔离、父群 `work_dir`/`runner_id` 继承；
  - `group_reply_in_thread = false` 纯群模式回归、已有话题不受影响、P2P 与 Weixin 不受影响；
  - CLI 参数解析测试（`im provider add/update --group-reply-in-thread`、`agent spawn --reply-in-thread`）。
- WebUI 组件测试（Vitest）：
  - 默认 `true`、展示开关与说明、切换为 `false` 并保存正确 payload。
- 门禁：`cargo fmt`、`clippy`、受影响 crate 单测、`make coverage-changed`（>= 90%）、WebUI typecheck/lint/test、远端 CI 全绿。
