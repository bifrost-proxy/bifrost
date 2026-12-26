# 飞书 IM CLI Phase 1 (P0) & Phase 2 (核心 P1) 真实场景测试

## 功能模块说明

验证本次新增的飞书 IM CLI 与 Admin API 能力，包括：`im send --help` 回复参数文档、`im recall`（默认仅撤回自身消息护栏 + `--allow-non-self` 策略门禁 + `230011` 结构化回执 + 本地撤回标记）、`im edit`（文本/富文本/卡片）、`im reaction <add|list|delete>`、`im read`（含 `merge_forward` 展开开关）、`im history messages`（远端群/话题历史、`--limit` 100 硬上限、本地与远端帮助区分）、`im pin`、`im chat <list|info|members>`、`im media download`（安全写盘不灌 stdout）、`im forward`（单条/合并/话题）、`im provider scopes` 以及 3 类长连接事件本地同步。

## 安全红线与前置条件

- **严禁** kill/重启本机端口 `9900` 的 Bifrost 守护进程；
- **严禁**向任何真实业务群或个人发送、编辑或撤回消息，不得配置真实飞书凭证；
- **严禁**触碰用户浏览器标签页；
- 所有有副作用测试均连接本机临时隔离的 loopback mock Feishu OpenAPI + mock Admin Server（临时 `BIFROST_DATA_DIR`），测试结束后自动清理临时目录。

```bash
SKIP_FRONTEND_BUILD=1 cargo build --bin bifrost
export BIFROST_BIN="$PWD/target/debug/bifrost"
```

## 测试用例列表

### TC-FIM-01：离线 `--help` 校验与本地/远端历史语义区分

- **操作步骤**：执行 `"$BIFROST_BIN" im --help`、`im send --help`、`im history --help`、`im history messages --help`、`im messages --help`、`im recall --help`、`im provider scopes --help`。
- **预期结果**：
  - `im --help` 列出 `recall`、`edit`、`reaction`、`read`、`pin`、`chat`、`media`、`forward`、`history`、`messages`；
  - `im send --help` 包含 `--reply-to`、`--reply-to-message-id`、`--reply-in-thread` 与示例；
  - `im messages --help` 明确标注读取本地网关日志，`im history messages --help` 明确标注拉取远端飞书 OpenAPI 历史且上限 100。

### TC-FIM-02：`im recall` 自身消息护栏、非自身拒绝、`--allow-non-self` 策略与 `230011` 错误回执

- **操作步骤**：启动隔离本地 mock Feishu OpenAPI + 临时 Admin 实例，注册 `feishu-main` provider：
  1. 对自身发出的消息执行 `"$BIFROST_BIN" im recall om_self --provider feishu-main --format json`；
  2. 对人类用户消息执行 `"$BIFROST_BIN" im recall om_human --provider feishu-main --format json`；
  3. 对人类用户消息传入 `--allow-non-self`（配置 `allow_non_self_recall=false`）；
  4. 对已撤回消息（mock 返回飞书 `code=230011`）执行 `im recall`。
- **预期结果**：
  - 步骤 1 返回退出码 0，JSON 含 `status=success`、`recalled=true`、`verified_sender=self_bot`；
  - 步骤 2 返回非零退出码，`status=rejected`、`recalled=false`；
  - 步骤 3 返回非零退出码，明确提示 provider 配置未开启 `allow_non_self_recall`；
  - 步骤 4 返回非零退出码，JSON 含 `error_code=230011` 与清晰中文提示。

### TC-FIM-03：`im edit` 编辑文本、富文本与交互卡片

- **操作步骤**：分别使用 `--text`、`--post`、`--post-file`、`--card-json`、`--card-file` 调用 `"$BIFROST_BIN" im edit om_edit_1 --format json`；再测试同时传 `--text` 与 `--post`。
- **预期结果**：五种合法形式均返回 `updated=true`；互斥参数组合被本地校验拒绝并返回非零退出码。

### TC-FIM-04：`im reaction <add|list|delete>` 零打扰表情管理

- **操作步骤**：
  1. 执行 `im reaction add om_rx --emoji EYES --format json`；
  2. 执行 `im reaction list om_rx --emoji EYES --self-only --format json`；
  3. 执行 `im reaction delete om_rx --emoji EYES --format json`（验证自动解析本机器人最新 `reaction_id`）；
  4. 执行 `im reaction delete om_rx --reaction-id rx_bot_1 --format json`。
- **预期结果**：添加返回 `reaction_id`，`list --self-only` 仅保留机器人记录，两种删除方式均返回 `deleted=true`。

### TC-FIM-05：`im read` 单条消息与 `im history messages` 远端历史及 100 硬上限

- **操作步骤**：
  1. 执行 `im read om_read_mf --expand-forward --format json` 与 `--no-expand-forward`；
  2. 执行 `im history messages --chat-id oc_1 --limit 20 --since 2023-11-14T22:00:00Z --sort desc --format json`；
  3. 执行 `im history messages --thread-id omt_1 --limit 50 --format json`；
  4. 执行 `im history messages --chat-id oc_1 --limit 101`。
- **预期结果**：`expand-forward` 展开子消息正文；chat/thread 历史正确返回；`--limit 101` 返回非零退出码并提示上限 100。

### TC-FIM-06：`im pin`、`im chat`、`im media download`、`im forward` 与 `im provider scopes`

- **操作步骤**：
  1. 依次执行 `im pin add/list/delete`；
  2. 依次执行 `im chat list`、`im chat info oc_1`、`im chat members oc_1 --contains ou_alice --format json`；
  3. 执行 `im media download om_img --file-key img_key_1 --type image --out <tmp>/pic.png --format json`，核对文件字节与 stdout 不含原始二进制；再测试 `--out -`；
  4. 依次执行单条 `im forward om_fwd_1 --chat-id oc_dst`、合并 `im forward --merge om_1 om_2 --target oncall`、话题 `im forward --thread omt_1 --owner`；
  5. 执行 `im provider scopes feishu-main --format json-pretty`。
- **预期结果**：
  - Pin/Chat/Forward/Scopes 均返回预期 JSON；
  - `media download` 将精确 PNG 字节写入本地路径，stdout 仅为结构化回执，`--out -` 被拒绝；
  - `provider scopes` 清晰区分 `granted` 与 `ungranted` 列表。
