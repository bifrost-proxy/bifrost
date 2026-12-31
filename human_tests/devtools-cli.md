# DevTools Agent CLI 真实场景测试

## 前置条件

1. 已构建最新 `bifrost` 二进制（例如 `./target/debug/bifrost`）。
2. 使用临时数据目录与独立端口启动测试代理，避免影响正式环境：
   - `BIFROST_DATA_DIR=/tmp/bifrost-devtools-cli-ht`
   - `PORT=18871`
   - 启动命令：`BIFROST_DATA_DIR=$BIFROST_DATA_DIR $BIN start -p $PORT --no-system-proxy --daemon --skip-cert-check`
3. 启动一个本地 HTTP Fixture 服务（返回 HTML 页面与 `/api/ok`、`/api/fail` 响应），并经代理访问以触发真实 `page_bridge` 注入与握手。

## 测试用例

### TC-DTC-01 状态与 Doctor 规则诊断

- **步骤**：
  1. 未配置 `devtools://` 规则前执行 `bifrost -p $PORT devtools doctor --target-url http://127.0.0.1:$FIXTURE_PORT/ --format json`。
  2. 执行 `bifrost -p $PORT devtools rules enable "127.0.0.1:$FIXTURE_PORT" --format json`。
  3. 执行 `bifrost -p $PORT devtools rules list --format json` 与 `bifrost -p $PORT devtools rules check "http://127.0.0.1:$FIXTURE_PORT/" --format json`。
  4. 再次执行 `bifrost -p $PORT devtools doctor --target-url http://127.0.0.1:$FIXTURE_PORT/ --format json`。
- **预期结果**：
  1. 初始 `doctor` 返回 `ready: false`，并提示未配置启用的 `devtools://` 规则。
  2. `rules enable` 成功创建并启用 `devtools-cli` 规则。
  3. `rules check` 返回 `will_inject: true`。
  4. 第二次 `doctor` 返回 `ready: true`。

### TC-DTC-02 代理注入、页面发现与免 Session 寻址

- **步骤**：
  1. 通过代理访问 Fixture HTML 页面，确认响应中自动注入了 `__bifrost_devtools_bridge__` 与真实 `page_id` / `bridge_token`。
  2. 模拟或通过真实浏览器建立 bridge WebSocket 连接，发送 `hello`（含 `tab_id`、DOM、Console、Network、Storage）。
  3. 执行 `bifrost -p $PORT devtools status --format json`、`bifrost -p $PORT devtools pages --format json` 与 `bifrost -p $PORT devtools page --format json`（不传 `--page`）。
- **预期结果**：
  1. HTML 响应包含 `page_bridge` 注入脚本。
  2. `status` 显示 `online_pages: 1`、`connected_bridges: 1`。
  3. `pages` 与 `page` 在单在线页时自动选中目标页，并暴露稳定 `tab_id` 与计数摘要。

### TC-DTC-03 同步 `--fresh` 快照刷新、DOM 树裁剪与内置只读 `dom query/get/styles`

- **步骤**：
  1. 执行 `bifrost -p $PORT devtools dom tree --fresh --max-depth 3 --max-nodes 20 --include-text --format json`。
  2. 执行 `bifrost -p $PORT devtools dom query "button.primary" --include-rect --format json`。
  3. 执行 `bifrost -p $PORT devtools dom get "#pay-btn" --outer-html --format json`。
  4. 执行 `bifrost -p $PORT devtools dom styles "#pay-btn" --props display,color --format json`。
  5. 执行 `bifrost -p $PORT devtools dom highlight 3 --format json` 与 `dom hide-highlight --format json`。
- **预期结果**：
  1. `--fresh` 同步收到页面回传的新快照，DOM 树按深度/节点上限输出且带 `emitted_nodes` / `truncated`。
  2. `dom query`、`dom get`、`dom styles` 均通过只读 `dom_query` 消息返回结构化节点与样式结果，不依赖 JS `eval`。
  3. `highlight` / `hide-highlight` 返回 `ok: true`。

### TC-DTC-04 Console 查询、Runtime Eval（Promise + `--json`）与审计

- **步骤**：
  1. 执行 `bifrost -p $PORT devtools console list --format json` 与 `devtools console errors --format json`。
  2. 执行 `bifrost -p $PORT devtools eval '({ok:true, count:2})' --json --caller agent-test --format json`。
  3. 执行 `bifrost -p $PORT devtools audit --limit 10 --format json`。
- **预期结果**：
  1. `console errors` 仅返回 `error`/`warn` 级别消息。
  2. `eval` 返回 `ok: true` 且 `parsed` 为结构化对象 `{"ok": true, "count": 2}`。
  3. `audit` 记录包含 `caller_client_id: "agent-test"` 与表达式摘要。

### TC-DTC-05 Network 与 Bifrost Traffic 精确关联及正文读取

- **步骤**：
  1. 经代理发起携带 `x-bifrost-client-request-id` 的请求到 Fixture `/api/fail`（返回 HTTP 500 JSON），并由 bridge 上报相同 `client_req_id` 的 network 事件。
  2. 执行 `bifrost -p $PORT devtools network list --status 5xx --only-mapped --format json`。
  3. 执行 `bifrost -p $PORT devtools network get <client_req_id> --with-traffic --include-res-body --format json`。
  4. 执行 `bifrost -p $PORT devtools diagnose --since 10m --with-traffic-errors --format json`。
- **预期结果**：
  1. `network list` 返回该 500 请求及 `client_req_id`。
  2. `network get --with-traffic --include-res-body` 自动解析到真实 `traffic_id`，合并返回 Traffic 详情与响应正文。
  3. `diagnose` 在单条命令内汇总页面元信息、Console 错误、失败网络请求（含 `traffic_summary`）与 Storage 键计数。

### TC-DTC-06 Storage 默认脱敏与读写删

- **步骤**：
  1. 执行 `bifrost -p $PORT devtools storage list --format json`（不传 `--show-values`）。
  2. 执行 `bifrost -p $PORT devtools storage list --show-values --format json`。
  3. 执行 `bifrost -p $PORT devtools storage set --area local theme light --format json` 与 `storage delete --area local theme --format json`。
- **预期结果**：
  1. 默认输出中 Cookie 与 `auth_token` 均标记 `redacted: true` 且不回显明文；普通键 `theme` 正常显示明文。
  2. 传入 `--show-values` 后返回明文且 `redacted: false`。
  3. `storage set` 与 `storage delete` 在目标页执行成功并返回 `ok: true`。

### TC-DTC-07 Wait 超时退出码 `124`、实时匹配、Watch 流式与 CDP Call

- **步骤**：
  1. 执行 `bifrost -p $PORT devtools wait console --contains "__never__" --timeout 300ms --format json`，检查退出码。
  2. 异步触发一条匹配的 Console 错误日志，同时执行 `bifrost -p $PORT devtools wait console --level error --contains "live-boom" --timeout 3s --format json`。
  3. 执行 `bifrost -p $PORT devtools watch --events console --duration 2s --max-events 1 --format ndjson` 并异步推送一条日志。
  4. 执行 `bifrost -p $PORT devtools cdp list --format json` 与 `bifrost -p $PORT devtools cdp call Browser.getVersion --format json`。
- **预期结果**：
  1. 未匹配超时返回退出码 `124` 且 JSON 中 `matched: false`。
  2. 异步触发日志后 `wait console` 立即退出码 `0` 并输出匹配事件。
  3. `watch` 输出单行 NDJSON 事件并自动回收临时 session（`active_sessions` 归零）。
  4. `cdp list` 与 `cdp call` 返回合法 CDP target 与浏览器版本 JSON。

### TC-DTC-08 跨刷新 `page_id` 迁移解析与规则清理

- **步骤**：
  1. 用相同 `tab_id` 再次通过代理获取新页面并完成 `hello`（模拟刷新），使用旧 `page_id` 执行 `bifrost -p $PORT devtools page <old_page_id> --format json`。
  2. 执行 `bifrost -p $PORT devtools rules disable "127.0.0.1:$FIXTURE_PORT" --format json`。
- **预期结果**：
  1. 旧 `page_id` 自动解析到刷新后的新 `page_id`，并携带 `migrated_from: "<old_page_id>"`。
  2. `rules disable` 移除匹配行并返回 `removed_lines: 1`。

## 清理步骤

1. 执行 `BIFROST_DATA_DIR=$BIFROST_DATA_DIR $BIN stop` 停止测试代理并终止本地 Fixture 进程。
2. 删除临时目录 `rm -rf $BIFROST_DATA_DIR`。
