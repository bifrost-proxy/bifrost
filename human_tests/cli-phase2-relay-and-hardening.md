# Phase 2 CLI 同构远端路由与 Review 加固真实场景测试

## 前置条件

1. 已构建最新 `bifrost` 二进制（`target/debug/bifrost` 或 `target/release/bifrost`）
2. 使用隔离临时数据目录（`BIFROST_DATA_DIR=<TMP_DIR>`）与非默认端口（如 `18873`）启动后台代理服务，避免影响正式环境端口 `9900`
3. 启动一个本地 Python 临时 HTTP/SSE 靶标服务用于验证 SSE 重放与表单请求体回显

## 测试用例列表

### TC-CLI2-01 非本机 `--device` 远端能力校验与明文 HTTP 拒绝（回归）

**步骤**

1. 执行 `BIFROST_DATA_DIR=<TMP_DIR> bifrost --device http://127.0.0.1:18873 stop`
2. 执行 `BIFROST_DATA_DIR=<TMP_DIR> bifrost --device http://127.0.0.1:18873 agent external-runner-worker`
3. 执行 `BIFROST_DATA_DIR=<TMP_DIR> bifrost --device http://198.51.100.10:9900 breakpoint status --json`
4. 执行 `BIFROST_DATA_DIR=<TMP_DIR> bifrost -p 18873 status --format json` 确认本机测试服务仍在线

**预期结果**

- 步骤 1 与步骤 2 返回非零退出码并输出 `not supported in Client mode` 提示
- 步骤 3 返回非零退出码并输出 `plain HTTP` 安全拒绝错误
- 步骤 4 返回正常状态 JSON，后台代理未被误停

---

### TC-CLI2-02 `im` 与 `agent` 接入统一 `--device` 远端路由

**步骤**

1. 执行 `BIFROST_DATA_DIR=<TMP_DIR> bifrost --device http://127.0.0.1:18873 im provider list --json`
2. 执行 `BIFROST_DATA_DIR=<TMP_DIR> bifrost --device http://127.0.0.1:18873 agent list --json`
3. 执行 `BIFROST_DATA_DIR=<TMP_DIR> bifrost --device http://127.0.0.1:18873 agent skills list --json`

**预期结果**

- 三条命令均通过 `--device` 路由到运行中节点的 Admin API 并成功返回合法 JSON

---

### TC-CLI2-03 `rule test` 展开禁用规则中的 `@ref` 引用（回归）

**步骤**

1. 新增并禁用共享规则 `shared_ref`，内容为 `*.phase2ref.test http://127.0.0.1:18999`
2. 新增并启用入口规则 `entry_ref`，内容为 `@shared_ref`
3. 执行 `BIFROST_DATA_DIR=<TMP_DIR> bifrost -p 18873 rule test https://api.phase2ref.test/v1 --json`

**预期结果**

- 命令退出码为 `0`
- 输出 JSON 中 `matched_count >= 1` 且 `matched_rules` 包含 `*.phase2ref.test` 命中记录

---

### TC-CLI2-04 `replay exec` 采集真实 SSE 流与 `replay request run` 表单体序列化（回归）

**步骤**

1. 针对本地 SSE 靶标执行 `BIFROST_DATA_DIR=<TMP_DIR> bifrost -p 18873 replay exec GET http://127.0.0.1:<TARGET_PORT>/sse --no-rules --json`
2. 通过 Admin API 保存一条 `body.type = "x-www-form-urlencoded"` 的 Replay 请求，再执行 `bifrost -p 18873 replay request run <REQ_ID> --no-rules --json`
3. 通过 Admin API 保存一条 `body.type = "form-data"` 的 Replay 请求，再执行 `bifrost -p 18873 replay request run <REQ_ID_2> --no-rules --json`

**预期结果**

- 步骤 1 返回合法 JSON 且包含 `result.streaming == true` 与解析后的 `result.events` 数组
- 步骤 2 上游靶标回显收到 `a=1+2&b=x%26y` 表单编码正文
- 步骤 3 上游靶标回显收到 JSON 序列化后的启用字段对象，禁用字段被忽略

---

### TC-CLI2-05 `agent skills test --input` 使用 `TestSkillRequest.inputs` 格式（回归）

**步骤**

1. 通过 `bifrost -p 18873 agent skills add` 或验证命令构造请求，并执行 `bifrost -p 18873 agent skills test demo --input '{"city":"Beijing"}' --json`

**预期结果**

- 请求体以 `{"inputs":{"city":"Beijing"}}` 发送，服务端反序列化 `TestSkillRequest` 时不再丢弃用户输入参数

---

### TC-CLI2-06 `traffic frames --max-bytes` 截断原始与嵌套预览字段（回归）

**步骤**

1. 通过单元与真实二进制路径校验 `traffic frames <id> --frame-id <fid> --max-bytes 8 --json`

**预期结果**

- 顶层 `full_payload`、`raw_full_payload` 与嵌套 `frame.payload_preview`、`frame.raw_payload_preview` 均按 UTF-8 字节上限截断并标记 `truncated: true`

---

### TC-CLI2-07 长尾查询命令 `--json` 补齐（`port` / `group` / `ca info`）

**步骤**

1. 执行 `BIFROST_DATA_DIR=<TMP_DIR> bifrost -p 18873 port bind --port 0 --rule-text 'demo.port.test status://200'`
2. 依次执行 `port list --json`、`port show <TEMP_PORT> --json`、`port active <TEMP_PORT> --json` 并销毁临时端口
3. 执行 `BIFROST_DATA_DIR=<TMP_DIR> bifrost ca generate` 后执行 `BIFROST_DATA_DIR=<TMP_DIR> bifrost ca info --json`
4. 验证 `group list --json`、`group show --help`、`group rule list --help`、`group rule show --help` 均暴露 `--json`

**预期结果**

- `port list|show|active --json` 均输出合法 JSON 且包含绑定的临时端口信息
- `ca info --json` 输出包含 `ok: true`、`certificate.is_ca: true`、`paths` 与 `system_trust` 的合法 JSON
- `group` 对应子命令均支持 `--json` 选项

---

### TC-CLI2-08 Relay `admin.http` 接收端与 Loopback 桥接通路

**步骤**

1. 运行 `SKIP_FRONTEND_BUILD=1 cargo test -p bifrost-admin --lib -- admin_http_proxy`
2. 运行 `SKIP_FRONTEND_BUILD=1 cargo test -p bifrost-cli --lib -- relay_admin_bridge`

**预期结果**

- 接收端 `RemoteInvokeExecutor` 正确分发 `admin.http`、严格拦截路径遍历并有界转发 HTTP/SSE
- 调用端 Loopback HTTP/1.1 桥接正确透传 GET/POST/chunked/非 2xx 状态码并在 WebSocket 升级请求时立即返回 `501` JSON 错误

## 清理步骤

1. 停止测试代理进程（`BIFROST_DATA_DIR=<TMP_DIR> bifrost stop`）并终止本地临时 HTTP/SSE 靶标进程
2. 删除临时目录 `<TMP_DIR>`
