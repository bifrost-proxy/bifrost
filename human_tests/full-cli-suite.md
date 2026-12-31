# 全套 Agent 优先 CLI 真实场景验证（`full-cli-suite`）

## 前置条件

1. 已构建最新 `bifrost` 二进制（`./target/debug/bifrost`）
2. 使用隔离临时数据目录（如 `BIFROST_DATA_DIR=/tmp/bifrost-full-cli-human-test`）与非默认端口（如 `18871`）启动后台代理服务，不干扰正式环境端口 `9900`

## 测试用例

### TC-FCS-01 实时断点全流程（`breakpoint` / `bp`）
- **步骤**：
  1. 执行 `bifrost -p <PORT> breakpoint status --json`
  2. 执行 `bifrost -p <PORT> breakpoint enable --json` 与 `bifrost -p <PORT> breakpoint config --max-body-bytes 262144 --json`
  3. 执行 `bifrost -p <PORT> breakpoint pending --json`
  4. 执行 `bifrost -p <PORT> breakpoint wait --host never.match --timeout 300ms --json` 验证超时退出码
  5. 执行 `bifrost -p <PORT> bp disable --json` 恢复关闭状态
- **预期结果**：
  - `status`/`enable`/`config`/`pending`/`disable` 均返回合法 JSON 且 `ok == true`
  - `breakpoint wait` 超时后返回退出码 `124` 与结构化超时错误

### TC-FCS-02 重放工作区与 cURL 导入（`replay` / `rp`）
- **步骤**：
  1. 执行 `bifrost -p <PORT> replay group add smoke-grp --json`，获取返回的分组 ID
  2. 执行 `bifrost -p <PORT> replay request save smoke-req GET http://127.0.0.1:<PORT>/_bifrost/api/system/overview --group-id <GID> --json`，获取请求 ID
  3. 执行 `bifrost -p <PORT> replay request list --json` 与 `bifrost -p <PORT> replay request get <RID> --json`
  4. 执行 `bifrost -p <PORT> replay import-curl "curl -s -X GET -H 'X-Agent: 1' http://127.0.0.1:<PORT>/_bifrost/api/system/overview" --save curl-req --json`
  5. 执行 `bifrost -p <PORT> rp stats --json` 与 `bifrost -p <PORT> replay history list --json`
  6. 清理创建的请求与分组（`replay request delete` / `replay group delete`）
- **预期结果**：
  - 分组、请求、cURL 导入、统计与历史命令均返回合法 JSON 且 `ok == true`
  - 删除后列表不再包含已删除对象

### TC-FCS-03 规则验证、路由模拟、共享预览与 WebSocket/SSE 帧入口
- **步骤**：
  1. 执行 `bifrost -p <PORT> rule add demo-test -c "api.demo.test host://127.0.0.1:8080" --json`
  2. 执行 `bifrost -p <PORT> rule validate -c "api.demo.test host://127.0.0.1:8080" --json`
  3. 执行 `bifrost -p <PORT> rule test https://api.demo.test/v1/items --method GET --json`
  4. 执行 `bifrost -p <PORT> rule share-env status --json`
  5. 执行 `bifrost -p <PORT> traffic frames non-existent-id --json` 验证结构化错误返回
- **预期结果**：
  - `rule validate` 返回 `valid == true`
  - `rule test` 命中 `demo-test` 并返回解析出的协议与目标
  - `rule share-env status` 返回合法 JSON 且 `ok == true`
  - `traffic frames` 对不存在的记录返回非零退出码及 JSON 错误包

### TC-FCS-04 真实脚本接口测试（`script run --input-file --json`）
- **步骤**：
  1. 执行 `bifrost -p <PORT> script add request demo_req -c 'request.headers["x-cli"] = "ok";'`
  2. 写入临时 JSON 文件 `{"mock_request":{"url":"https://api.demo.test/v1","method":"GET","headers":{}}}`
  3. 执行 `bifrost -p <PORT> script run request demo_req --input-file <FILE> --json`
- **预期结果**：
  - 返回合法 JSON，`ok == true` 且 `result.success == true`，响应体体现脚本修改后的请求头

### TC-FCS-05 运维、通知、诊断、CA 探针/设备与服务端 Skills
- **步骤**：
  1. 执行 `bifrost -p <PORT> workers list --json`、`workers modes --json`、`workers jobs list --json`
  2. 执行 `bifrost -p <PORT> notify list --json`、`notify unread --json`、`notify client-trust --json`
  3. 执行 `bifrost -p <PORT> diagnostics all --json`、`diag process-resolver --json`
  4. 执行 `bifrost -p <PORT> ca trust-probe list --json` 与 `ca mobile-devices list --json`
  5. 执行 `bifrost -p <PORT> agent skills list --json`
- **预期结果**：
  - 以上全部命令均返回退出码 `0` 及合法 JSON（`ok == true`）

### TC-FCS-06 存量高频查询命令 `--json` 全覆盖
- **步骤**：
  1. 执行 `bifrost -p <PORT> rule list --json`、`rule active --json`、`rule show demo-test --json`
  2. 执行 `bifrost -p <PORT> value add demo_val hello` 后执行 `value list --json` 与 `value show demo_val --json`
  3. 执行 `bifrost -p <PORT> script list --json` 与 `script show request demo_req --json`
  4. 执行 `bifrost -p <PORT> config performance --json`、`config websocket --json`、`config connections --json`、`config memory --json`
  5. 执行 `bifrost -p <PORT> metrics summary --json`、`metrics apps --json`、`metrics hosts --json`、`metrics history --limit 5 --json`
  6. 执行 `bifrost -p <PORT> whitelist list --json`、`whitelist status --json`、`whitelist pending --json`
  7. 执行 `bifrost -p <PORT> sync status --json`
- **预期结果**：
  - 全部命令 stdout 均可直接被 `jq` / Python `json.loads` 解析，不混入非 JSON 文本

### TC-FCS-07 统一 `--device` 路由（本机默认与 `--device local`）
- **步骤**：
  1. 执行 `bifrost --device local -p <PORT> breakpoint status --json`
  2. 执行 `bifrost -p <PORT> workers list --device local --json`
  3. 执行 `bifrost -p <PORT> devtools status --device local --format json`
  4. 执行 `bifrost -p <PORT> devtools storage list --help` 验证默认明文与 `--redact` 参数展示
- **预期结果**：
  - 顶层 `--device local` 与子命令级 `--device local` 均正常路由到本机实例
  - `devtools storage list --help` 显示默认明文输出并提供 `--redact` 可选参数

## 清理步骤

1. 执行 `BIFROST_DATA_DIR=<TMP_DIR> ./target/debug/bifrost -p <PORT> stop` 停止测试代理进程
2. 删除临时目录 `<TMP_DIR>` 与临时 JSON 输入文件
