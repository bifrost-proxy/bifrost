# 全套调试、重放与运维 CLI（Agent 优先）

面向 Agent 的完整命令行能力覆盖实时断点、HTTP/cURL 重放工作区、WebSocket/SSE 帧查看、规则校验与路由测试、真实流量脚本测试、Worker/通知/诊断运维、CA 信任探针与移动设备查询，以及服务端 Agent Skills 管理。

## 统一设备路由与机器可读输出

- 统一 `--device <target>`：本机默认或 `--device local` 直连本机 Admin API；传入已保存 Client 目标名、已配对 Remote Invoke Relay 设备名/ID 或 `https://...`（及本机 loopback `http://127.0.0.1:...`）地址时，通过同一参数路由到对应远端 Admin API（`bifrost --device <dev> <cmd>` 与 `<cmd> --device <dev>` 均支持）。已配对 Relay 设备会自动建立本机临时 loopback 桥接并通过端到端加密 `admin.http` 通道透明转发全套 Admin API CLI。
- 远端 Fail-Closed 保护：传入非本机 `--device` 时会先执行远端能力校验，`start` / `stop` / `restart` / `system-proxy` / `vpn` / `agent external-runner-worker` 等本机专属命令会直接拒绝，未显式信任的非 loopback 明文 `http://` URL 也会拒绝。
- 机器可读格式：新增命令统一提供 `--format text|json|json-pretty|ndjson` 与 `--json` 快捷参数；超时类等待命令（如 `breakpoint wait`）在超时时返回标准退出码 `124`。
- 存量高频与长尾查询命令均已支持 `--json`：`rule list|active|show`、`value list|show`、`script list|show|run`、`config performance|websocket|connections|memory`、`metrics summary|apps|hosts|history`、`whitelist list|status|pending`、`sync status`、`group list|show`、`group rule list|show`、`port list|show|active`、`ca info`。
- `im` 与 `agent`（除本机内部 `agent external-runner-worker`）均已接入统一 `--device` / `bifrost client` 远端路由。

## 实时断点（`bifrost breakpoint` / `bp`）

- 开关与配置：`bifrost breakpoint status --json` / `enable` / `disable` / `config --enabled true --max-body-bytes 1048576`
- 查看与阻塞等待：`bifrost breakpoint pending --json` / `bifrost breakpoint wait --phase request|response --host <串> --path <串> --method GET --timeout 30s --json`
- 放行与改写：`bifrost breakpoint resume <request_id> [--phase request|response] [--method POST] [--url <url>] [--status 200] [--set-header Name:Value] [--del-header Name] [--body <文本>|--body-file <路径>|--stdin] --json`

## 重放工作区（`bifrost replay` / `rp`）

- 临时执行请求：`bifrost replay exec <METHOD> <url> [-H Name:Value] [-d <body文本>|--body-file <路径>|--stdin] [--rule <名>|--no-rules] --json`（上游返回 `text/event-stream` SSE 时自动有界采集事件并返回结构化 `streaming: true` + `events` JSON；`replay request run <id>` 完整支持 `raw`、`x-www-form-urlencoded` 与 `form-data` 已保存请求体）
- cURL 解析、执行或保存：`bifrost replay import-curl "<curl命令>" [--file <路径>|--stdin] [--save <名> --group <group_id>] [--run] --json`
- 分组、收藏请求与历史：`bifrost replay group list|add|rename|delete`、`bifrost replay request list|get|save|run|delete`、`bifrost replay history list|delete|clear`、`bifrost replay stats --json`

## WebSocket/SSE 帧、规则验证与脚本实测

- 帧检查：`bifrost traffic frames <traffic_id> [--frame-id <id>] [--after <seq>] [--limit 50] [--direction send|receive] [--opcode text|binary|sse] [--max-bytes 65536] --json`
- 规则语法与变量冲突校验：`bifrost rule validate (-c <规则>|-f <文件>|--name <规则名>) --json`
- 规则命中模拟测试：`bifrost rule test <url> [--method GET] --json`
- 共享规则预览环境：`bifrost rule share-env status|exit --json`
- 用真实抓包或自定义 JSON 测试脚本：`bifrost script run <type> <name> [--traffic-id <id>|--input-file <json>] --json`

## 运维、通知、诊断、CA 与服务端 Skills

- 托管 Worker 与后台作业：`bifrost workers list|modes|status <kind>|start|stop|restart`、`bifrost workers jobs list|get|cancel|events|artifacts|artifact`
- 通知与客户端信任告警：`bifrost notify list|unread|client-trust|read <id>|read-all`（别名 `notifications`）
- 运行时诊断：`bifrost diagnostics [all|process-resolver|workers] --json`（别名 `diag`）
- CA 信任探针与 USB 移动设备：`bifrost ca trust-probe list|create|get <id> --json`、`bifrost ca mobile-devices list [--refresh]|session <id> --json`
- 服务端 Agent Skills：`bifrost agent skills list|get|add|update|delete|validate|test --json`
