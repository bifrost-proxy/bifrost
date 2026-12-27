# 飞书群话题按需参与、静默判定与 Worker 信息传递设计

## 背景与目标

在飞书群聊话题场景下，用户首次 `@Bot` 激活话题或由 Worker 进度卡创建话题后，团队成员往往会在话题内持续补充需求、回答问题或互相讨论。如果要求每次都显式 `@Bot`，沟通成本偏高；如果无差别响应每条回复，又会产生大量群内噪音与算力浪费。

本方案实现清晰的策略切换与四级消息漏斗：
- **首次激活铁律**：任何未激活的飞书群新话题必须首次显式 `@Bot`（或由 Worker 进度卡/话题内派发的 Worker 关联）后才进入策略范围；未激活新话题绝不自动介入。
- **策略可切换**：支持 Provider 级配置（`group_thread_auto_follow`）、Admin API、Web UI 快捷开关及高级调优项，并支持话题内 `@Bot /mute` 与 `@Bot /follow` 独立覆盖。
- **静默优先与零噪音**：两段式轻量无工具判定（`lightweight`，默认）与单阶段观察（`direct_no_action`）均配合统一 `NO_ACTION` 静默拦截，不介入时零飞书气泡、零表情噪音、不污染主 Manager 上下文。
- **安全边界**：与 `owner_auth` 深度对齐，增量消息由 Rust 侧标注真实 `sender_open_id` 与 `CallerRole`，非 Owner 发言包裹不可信数据分隔块，且默认禁止非 Owner 通过被动观察直接驱动 Worker 传递或创建新任务。

## 数据模型与配置

### 1. Provider 配置（`ImProviderConfig.group_thread_auto_follow`）
向后兼容反序列化，缺省安全回落到 `mention_only`：
- `policy`（兼容别名 `mode`）：`mention_only`（静默需 @，默认） | `auto_selective`（主动按需参与）
- `triage_mode`：`lightweight`（默认） | `direct_no_action`
- `debounce_ms`：防抖聚合窗口（默认 `2000`，范围 `0..=30000`）
- `confidence_threshold`：最低介入置信度（默认 `0.70`，范围 `0.0..=1.0`）
- `idle_ttl_hours`：冷寂休眠时长（默认 `24`，范围 `1..=720`）
- `allow_non_owner_worker_relay`：是否允许非 Owner 被动触发 Worker 传递（默认 `false`）

### 2. SQLite 绑定与 Worker 关联
- `im_group_context.db` 的 `im_feishu_thread_bindings` 表通过 `ALTER TABLE ... ADD COLUMN` 自动兼容迁移新增 3 列：`auto_follow`（NULL 继承 / 1 开启 / 0 静音）、`last_bot_active_at`（毫秒时间戳）、`last_observed_seq`（已评估消息水位）。
- `im_manager.db` 新增 `ImManagerStore::list_tasks_for_thread`，统一查询进度卡锚点（`im_manager_worker_anchors` / `progress_card_message_id`）及普通已激活话题中通过 `--thread-id` / `--reply-to` / `parent_session_key` 派发的 Worker，并严格隔离不同群聊。

## 四级消息漏斗（`handlers/im_gateway/thread_auto_follow.rs`）

1. **L0 零成本确定性过滤与落库**：
   - 拦截 `sender_type` 为 `app`/`bot` 及机器人自身 `open_id`，防止 bot 互聊死循环。
   - 已参与话题内的无 `@` 回复一律先 `record_event` 落库。
   - 显式 `@Bot` 走原触发路径、立即冲刷同话题 L1 防抖缓冲并刷新 `last_bot_active_at`；仅 `@` 其他成员（`AddressedElsewhere`）仅记录上下文不打扰。
   - 校验策略（含 `/mute` 与 `/follow` 话题覆盖）及 `idle_ttl_hours` 冷寂期。
2. **L1 短窗口防抖聚合**：
   - 按 `(provider_id, chat_id, thread_id)` 聚合连续无 `@` 回复；显式 `@Bot` 立即冲刷并合并缓冲上下文；Manager Session 正忙时自动挂起缓冲，待当前 turn 完成后合并送检。
3. **L2 两段式静默判定 + 统一 `NO_ACTION` 协议**：
   - `lightweight`：使用独立临时会话（low effort、只读无副作用、不污染主 Manager 历史）输出 `{action, target_worker_id, reason, confidence}` JSON；Rust 侧执行置信度阈值降级、非 Owner 权限拦截及 `target_worker_id` 校验；判定介入时再唤醒主 Manager 并贴 `Typing` 表情。
   - `direct_no_action`：直接进入主 Manager 被动观察轮，启动前禁用 `Typing`/`OK` 表情与进度卡，并在提示词中覆盖关闭 Immediate first-ack 规则。
   - `agent_reply.rs` 与 `external_runner.rs` 统一拦截 `NO_ACTION` 哨兵，抑制飞书气泡与推荐追问并确保清理 `Typing` 表情。
4. **可观测性**：
   - 在 `ImMessageLog` 中记录脱敏后的 `trigger`（`thread_auto_ignored` / `thread_auto_reply` / `thread_auto_worker_relay` / `thread_auto_manager_task`）及简洁决策 `reason`。
