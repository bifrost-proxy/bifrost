# Bifrost 规则端到端测试框架

本目录包含用于测试 Bifrost 代理规则的端到端测试框架。

## 设计原则

**测试即需求规范** - 测试用例定义了代理服务应该具备的能力，测试失败表明代理服务存在缺陷需要修复，而非测试问题。

## 目录结构

```
tests/                      # E2E / Admin API / 回归测试脚本
│   ├── test_frames_admin_api.sh    # Frames API 测试 (11 tests)
│   ├── test_rules_admin_api.sh     # Rules API 测试 (10 tests)
│   ├── test_values_admin_api.sh    # Values API 测试 (9 tests)
│   ├── test_whitelist_admin_api.sh # Whitelist API 测试 (14 tests)
│   ├── test_cert_admin_api.sh      # Cert API 测试 (7 tests)
│   ├── test_proxy_admin_api.sh     # Proxy API 测试 (6 tests)
│   ├── test_system_admin_api.sh    # System API 测试 (10 tests)
│   ├── test_scripts_admin_api.sh   # Scripts API 测试 (12 tests)
│   ├── test_admin_same_port_proxy.sh # 同端口远端 IP 管理路径转发与本机防伪回归
│   ├── test_admin_cross_site_security.sh # Desktop/Tauri Admin CORS 与 CSRF 回归
│   ├── test_replay_rules.sh        # Replay custom rules 回归测试
│   ├── test_tls_logic_simple.sh    # TLS 逻辑测试脚本
│   └── test_tls_intercept_e2e.sh   # TLS 拦截 E2E 测试脚本

mock_servers/               # Echo 服务器 (返回请求详情用于验证)
│   ├── http_echo_server.py     # HTTP Echo 服务器
│   ├── https_echo_server.py    # HTTPS Echo 服务器 (自签名证书)
│   ├── ws_echo_server.py       # WebSocket Echo 服务器
│   └── start_servers.sh        # 服务器管理脚本

test_utils/                 # 测试工具库
│   ├── assert.sh               # 断言库
│   ├── http_client.sh          # HTTP 请求封装
│   └── admin_client.sh         # Admin API 客户端封装

rules/                      # 规则测试用例 (按类别组织)
    ├── forwarding/             # 转发测试
    │   ├── http_to_http.txt        # HTTP→HTTP 转发
    │   ├── https_to_http.txt       # HTTPS→HTTP (TLS 终止)
    │   ├── http_to_https.txt       # HTTP→HTTPS (TLS 建立)
    │   └── ws_forward.txt          # WebSocket 转发
    │
    ├── request_modify/         # 请求修改测试
    │   ├── headers.txt             # 请求头增删改
    │   ├── method.txt              # 请求方法修改
    │   ├── ua.txt                  # User-Agent 修改
    │   ├── referer.txt             # Referer 修改
    │   └── cookies.txt             # 请求 Cookie 修改
    │
    ├── response_modify/        # 响应修改测试
    │   ├── status.txt              # 状态码修改
    │   ├── headers.txt             # 响应头增删改
    │   ├── cookies.txt             # Set-Cookie 设置
    │   ├── cors.txt                # CORS 头添加
    │   └── delay.txt               # 请求/响应延迟
    │
    ├── replay/                 # Replay custom rules 测试
    │   ├── request_body_mutations.txt # reqPrepend/reqAppend/reqReplace
    │   └── full_modify_matrix.txt     # 请求/响应修改规则矩阵
    │
    ├── redirect/               # 重定向测试
    │   └── redirect.txt            # 301/302 重定向
    │
    ├── priority/               # 规则优先级测试
    │   ├── exact_vs_wildcard.txt   # 精确匹配 vs 通配符
    │   ├── wildcard_level.txt      # 通配符层级
    │   ├── order.txt               # 规则顺序优先级
    │   └── ip_vs_cidr.txt          # IP vs CIDR 匹配
    │
    └── control/                # 控制规则测试
        ├── ignore.txt              # passthrough 透传规则（兼容旧 ignore 命名）
        └── filter.txt              # 过滤规则
```

## 前置条件

- Rust 工具链 (用于编译 Bifrost)
- Python 3 (用于运行 Echo 服务器)
- curl (用于发送 HTTP 请求)
- jq (可选，用于 JSON 断言)
- lsof (用于检测端口占用)
- macOS 系统代理权限（仅 macOS）：启用/关闭系统代理可能需要管理员权限。建议在终端使用 sudo 运行 CLI：`sudo bifrost start --system-proxy --proxy-bypass "localhost,127.0.0.1,::1,*.local"`。非管理员运行时，CLI 会提示是否通过 sudo 授权设置系统代理；选择授权后终端将出现密码提示，由系统处理。

## 快速开始

```bash
# 运行真正的统一 E2E 入口（规则 + shell + bifrost-e2e runner + Playwright）
bash ../scripts/run_all_e2e.sh

# CI 全量入口
bash ../scripts/run_all_e2e.sh --ci

# 只跑规则夹具套件
./run_all_tests_parallel.sh -c forwarding

# 运行单个规则文件
./test_rules.sh rules/forwarding/http_to_http.txt

# 运行单个 shell Admin API 测试
./tests/test_rules_admin_api.sh      # 运行 Rules API 测试
./tests/test_values_admin_api.sh     # 运行 Values API 测试
./tests/test_whitelist_admin_api.sh  # 运行 Whitelist API 测试

# 隔离 external-runner Stop/Queue/替代 ownership 回归
SKIP_BUILD=true BIFROST_BIN=../target/debug/bifrost \
  bash ./tests/test_external_runner_worker_stop.sh

# 运行 bifrost-e2e 自定义 runner
cargo run -p bifrost-e2e -- --list

# 运行 Web Playwright E2E
pnpm --dir ../web run test:ui

# 运行 Desktop Rules syntax 启动失败恢复与智能提示回归
pnpm --dir ../web exec playwright test tests/ui/admin-rules-values.spec.ts \
  --grep '首次 syntax 请求失败后恢复协议智能提示' --workers=1
```

## test_rules.sh - 单文件测试

```bash
# 基本用法
./test_rules.sh <规则文件>

# 示例
./test_rules.sh rules/forwarding/http_to_http.txt
./test_rules.sh rules/request_modify/headers.txt

# 指定代理端口
./test_rules.sh -p 9090 rules/redirect/redirect.txt

# 跳过编译步骤
./test_rules.sh --no-build rules/forwarding/http_to_http.txt

# 测试完成后保持代理运行 (用于调试)
./test_rules.sh --keep-proxy rules/forwarding/http_to_http.txt
```

### 选项

| 选项              | 说明                      |
| ----------------- | ------------------------- |
| `-h, --help`      | 显示帮助信息              |
| `-p, --port PORT` | 指定代理端口 (默认: 8080) |
| `-l, --list`      | 列出所有可用的规则文件    |
| `--no-build`      | 跳过编译步骤              |
| `--keep-proxy`    | 测试完成后保持代理运行    |

## run_all_tests_parallel.sh - 规则批量测试

```bash
# 运行所有规则文件
./run_all_tests_parallel.sh

# 只运行指定分类
./run_all_tests_parallel.sh -c forwarding
./run_all_tests_parallel.sh -c request_modify
./run_all_tests_parallel.sh -c response_modify

# 详细输出
./run_all_tests_parallel.sh -v
```

### 选项

| 选项                 | 说明                               |
| -------------------- | ---------------------------------- |
| `-h, --help`         | 显示帮助信息                       |
| `-j, --jobs N`       | 并行任务数                         |
| `-c, --category CAT` | 只运行指定分类的规则文件           |
| `--no-build`         | 跳过 release 二进制编译            |
| `--base-port PORT`   | 并行执行时的起始代理端口           |
| `-v, --verbose`      | 详细输出                           |

### 可用分类

- `forwarding` - 转发测试 (HTTP/HTTPS/WebSocket)
- `request_modify` - 请求修改测试
- `response_modify` - 响应修改测试
- `redirect` - 重定向测试
- `priority` - 规则优先级测试
- `control` - 控制规则测试

## 超级性能模式与 VPN 用量

在仓库根目录将 `BIFROST_BIN` 指向待测二进制。运行 `bash e2e-tests/tests/test_super_performance_mode.sh` 验证 HTTP 元数据和磁盘隔离。使用支持 TLS 1.3 的 Python 3 运行 `python3 e2e-tests/tests/test_super_performance_usage.py`，以本机临时证书、三个临时 Trojan 账号和回环站点验证 TCP、UDP、设备归属、网速衰减、清空、SSE 和 WebSocket。无需外部 VPN 或账号。另运行 `python3 -B e2e-tests/tests/test_usage_restart.py` 验证双实例重启、周期保存、计数口径和清空。

运行 `python3 -B e2e-tests/tests/test_vpn_network_flows.py` 启动三台同版本 Bifrost，以回环 TCP 和 UDP 验证两跳的账号、设备、来源、目的、连接状态、上下行字节、组合查询、汇总与磁盘隔离。安装 WebUI 依赖后设置 `BIFROST_VPN_EDGE=1` 可同时验证 Microsoft Edge 实时列表、筛选和刷新，以及设置中的观测页、真实用量和上下行、四维跳转与返回、单次刷新失败恢复、协议与应用和运行状况。可用 `PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH` 指向 Edge 可执行文件，用 `BIFROST_VPN_SCREENSHOTS` 指定截图目录。测试结束会关闭临时实例。

要验证策略中心签发的设备账号，设置 `SING_BOX_BIN` 为本地 sing-box 可执行文件，运行 `python3 e2e-tests/tests/test_policy_devices.py` 和 `BIFROST_TEST_SUPER_PERFORMANCE=1 python3 e2e-tests/tests/test_policy_devices.py`。两次均使用回环 SOCKS 入口，逐一核对 TUIC、Hysteria 2、WireGuard、Trojan 和 Shadowsocks 的账号与设备用量、TCP/UDP 转发和撤销。

## Hysteria 2 页面、QUIC 诊断与恢复

使用 Python 3、aioquic 和 h2。将 `BIFROST_BIN`、`HYSTERIA_BIN`、`TUIC_BIN` 分别设为候选程序、官方 Hysteria 2 和 TUIC v5 参考客户端的绝对路径。没有 `TUIC_BIN` 时可使用 `SING_BOX_BIN`。所有目标都由回环夹具创建，客户端校验各自的测试 CA。

```bash
python3 e2e-tests/tests/test_quic_web_health.py
python3 e2e-tests/tests/test_quic_recovery.py
python3 e2e-tests/tests/test_hysteria_status.py
```

如需验证界面，请预先打包并嵌入 WebUI，准备好 Playwright Chromium，运行第一条命令时设置 `BIFROST_QUIC_UI=1`。`PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH` 可指定浏览器，`BIFROST_QUIC_SHOTS` 可指定截图目录。恢复测试默认等待 92 秒越过 UDP 空闲期限，`--idle 2` 仅供快速调试。详见[真实场景](../human_tests/quic-health.md)。

## Admin API 测试

Admin API 测试脚本位于 `tests/` 目录，用于测试 Bifrost 的管理 API 接口。

### 测试脚本列表

| 脚本                          | 测试数 | 覆盖 API                             |
| ----------------------------- | ------ | ------------------------------------ |
| `test_frames_admin_api.sh`    | 11     | 流量帧列表、详情、WebSocket 连接管理 |
| `test_rules_admin_api.sh`     | 10     | 规则 CRUD、启用/禁用                 |
| `test_values_admin_api.sh`    | 9      | 预定义值 CRUD                        |
| `test_whitelist_admin_api.sh` | 14     | 白名单管理、授权管理、临时白名单     |
| `test_cert_admin_api.sh`      | 7      | 证书信息、下载、二维码               |
| `test_proxy_admin_api.sh`     | 6      | 系统代理状态、设置                   |
| `test_system_admin_api.sh`    | 10     | 系统信息、概览、指标历史             |
| `test_im_gateway_prompt_passthrough.sh` | 4 | IM 动态外发上下文、飞书 P2P/群精确路由、Base 首轮生命周期、消息级指令组合与 CLI help 完整性 |
| `test_im_gateway_local_session_resume.sh` | 10 | Codex、Traex、Claude Code 本地 session 列表、选择、provider 隔离与下一轮原生 resume 参数；Traex app-server `excludeTurns` 与后续 `turn/start` |
| `test_im_gateway_live_model_switch.sh` | 1 | 运行中的 IM `/model` 经隔离 worker、主进程 broker 与 external worker 下发 Codex app-server `thread/settings/update`，并验证 set/clear、持久化、进度卡 thread 有效模型实时刷新且不被 Runner 配置回退，以及后续轮次语义 |
| `test_feishu_slash_choice_cards.sh` | 7 | 飞书 `/resume`、`/model`、`/effort` Card 2.0 按钮、单聊/群聊点击、默认值清除、越权拒绝与带参数文本命令兼容 |
| `test_feishu_group_session_context.sh` | 1 | 飞书群/私聊隔离、多机器人路由、引用消息图片与文件自动落盘，并向 Runner 注入会话附件绝对路径 |
| `test_feishu_progress_terminal_notification.sh` | 1 | 飞书任务过程卡成功/失败终态折叠、独立终态卡引用链、本地文件自动上传发送，以及出站 100 MiB 上限/上传失败的非阻塞提示 |
| `test_im_outbound_send_e2e.sh` | 1 | IM provider 能力发现、provider/飞书 bot ID/名称选择、owner/target/直达群聊、Markdown/图片/文件/原生卡片有序发送、超过旧 32 MiB worker 门槛的大文件 raw binary upload、危险附件文件名拒绝与严格 CLI 参数校验 |
| `test_im_gateway_subagent_event_boundary.sh` | 3 | Codex/Traex 根 thread/turn 隔离与 Claude Code 普通工具事件；子协作完成不提前结束根任务 |
| `test_network_policy.py` | 6 | 独立开关、WebUI 校验与保存、动态集合更新回滚、节点切换、三实例路由、六类 DNS 传输、双栈、UDP 与非标准端口识别 |
| `test_route_continuity.py` | 3 | CONNECT、WebSocket 目标改写与热更新、订阅离线重启。Linux 和 macOS 规则 CI 自动执行 |
| `test_automatic_proxy_recovery.py` | 1 | 节点故障反馈、冷却恢复、禁止意外直连与 SOCKS5 半关闭。Linux 和 macOS 规则 CI 自动执行 |
| `test_process_demand.py` | 3 | 无关匹配脚本、动态读取应用名、CLI 应用筛选和同一连接 23 条记录 |
| `test_process_attribution.py` | 6 | CLI、独立全局指令、同连接切换、TLS 策略与持久化，可选真实 Edge 设置和规则编辑器 |
| `test_process_resolution_fast_path.py` | 1 | macOS 连续新建 CONNECT 和 SOCKS5 连接，核对双向字节、实时进程识别、按需归因、超级性能模式与应用策略优先级 |
| `test_process_resolution_performance.sh` | 8 | 管理请求跳过进程识别、外部 Admin-like path 防误伤、诊断计数、主指标隔离、普通代理回归、并发连接共享 snapshot generation、有界缓存诊断与可选 18k 高基数真实连接压力 |
| `test_auxiliary_worker_isolation.sh` | 13 | 六类附加能力 lazy worker、NDJSON/大帧边界、Job/Artifact、External CLI 取消，以及逐 worker kill 后代理存活 |
| `test_remote_invoke_ssh_e2e.sh` | 1 | 本地 relay、SSH grant 权限升降级、File/Shell/Query stdout、Remote Execution、双 caller、traffic/search/replay 与 revoke |
| `test_scripts_admin_api.sh`   | 12     | 脚本 CRUD、列表、内置脚本            |
| `test_replay_rules.sh`        | 28     | Replay custom rules、请求/响应修改矩阵 |
| `test_host_rule_path_rewrite.sh` | 4 | Host path 前缀、精确 path、正则精确资源与正则 origin-only 转发回归 |
| `test_site_docs_sync.sh`      | 1      | 文档站点同步完整性、未来新增 docs 文档自动生成、真实 VitePress 构建与静态首页覆盖 |

### 运行 Admin API 测试

```bash
cd e2e-tests

# 运行单个测试脚本
./tests/test_rules_admin_api.sh

# 运行 CI shell 套件（由统一入口代管）
bash ../scripts/run_all_e2e.sh --ci --skip-rules --skip-runner --skip-ui
```

### 网络策略隔离测试

在支持 IPv6 回环的主机安装 OpenSSL 3，并在隔离的 Python 环境中安装 `h2` 和 `aioquic`。从仓库根目录运行以下命令。所有代理、订阅源、解析器和目标服务只监听回环地址。签发的临时测试证书只提供给测试进程。

```bash
cargo build --locked --release -p bifrost-cli
BIFROST_BIN="$PWD/target/release/bifrost" python3 -Bu e2e-tests/tests/test_network_policy.py
BIFROST_BIN="$PWD/target/release/bifrost" python3 -Bu e2e-tests/tests/test_route_continuity.py
BIFROST_BIN="$PWD/target/release/bifrost" python3 -Bu e2e-tests/tests/test_automatic_proxy_recovery.py
BIFROST_BIN="$PWD/target/release/bifrost" python3 -Bu e2e-tests/tests/test_process_attribution.py --socks-tls
BIFROST_BIN="$PWD/target/release/bifrost" python3 -Bu e2e-tests/tests/test_process_demand.py
# macOS 安装 Microsoft Edge 并完成 WebUI 构建后，可在临时配置中实测亮暗主题
BIFROST_BIN="$PWD/target/release/bifrost" python3 -Bu e2e-tests/tests/test_process_attribution.py --edge "$(mktemp -d)"
```

`--socks-tls` 使用临时 CA 和严格的主机名校验，核对 SOCKS 传输中应用策略按需等待。请求和响应完成后再等待后台任务排空，避免采样前关闭测试连接。`test_process_demand.py` 必须核对真实 PID 和应用筛选结果。在不能提供套接字归属的环境中，应把 unknown 回退与真实 PID 验收分开记录。

给 `test_network_policy.py` 可追加 `--case dns`、`--case quic`、`--case routing`、`--case reload`、`--case three` 或 `--case forwarding` 逐组复跑。三实例用例使用同一可执行文件，每个目标域名只有预期出口具备回环改写。HTTP/3 在这里用于实际 DNS 传输，不能据此推断浏览器协议。

## 统一入口

仓库当前存在 4 类端到端资产：

- `e2e-tests/rules/**`：规则夹具，通过 `test_rules.sh` / `run_all_tests_parallel.sh` 执行
- `e2e-tests/tests/test_*.sh`：shell 端到端与 Admin API 场景
- `crates/bifrost-e2e`：Rust 自定义 E2E runner
- `web/tests/ui/*.spec.ts`：Playwright UI E2E

建议统一使用仓库根目录的脚本：

```bash
# 本地默认：规则 + 稳定 shell + bifrost-e2e + Playwright
bash scripts/run_all_e2e.sh

# CI 模式：规则 + 全量 shell（按平台跳过不适用脚本）+ bifrost-e2e + Playwright
bash scripts/run_all_e2e.sh --ci

# 本地扩展 shell 覆盖
bash scripts/run_all_e2e.sh --full-shell
```

说明：

- `--ci` 会在流水线中执行规则夹具、shell 套件、`bifrost-e2e` runner 和 Playwright；shell 脚本会按平台跳过明确不适用的场景，例如 macOS 专属系统代理脚本
- 新增 shell E2E 默认必须放在 `e2e-tests/tests/` 并命名为 `test_*.sh`；GitHub Actions 的 `e2e-shell` / `e2e-macos-shell` job 会通过 `scripts/run_all_e2e.sh --ci --full-shell` 自动收集。禁止把关键链路脚本只作为手工脚本保留。
- 如果某个 `test_*.sh` 因外部模型、硬件、系统代理或平台限制不能在 CI 执行，必须把它加入 `scripts/run_all_e2e.sh` 的 `SKIP_IN_CI_TESTS` 并在相邻注释说明原因。`scripts/ci/check-e2e-shell-ci-coverage.sh` 会在 local-ci 和 GitHub CI 中检查新增脚本是否已被 CI 选中或显式跳过。
- `--full-shell` 会在本地尝试更广的 shell 套件；默认本地入口仍保留稳定 shell 集合作为更快的日常回归
- 当前稳定 shell 集合已包含多行规则过滤器专项回归 `test_multiline_rule_filter_e2e.sh`
- 旧文档中的 `run_all_tests.sh` 已废弃，实际可执行入口为 `run_all_tests_parallel.sh` 和 `scripts/run_all_e2e.sh`

常用 shell E2E CI 自检：

```bash
# 查看 CI full-shell 会执行哪些脚本
bash scripts/run_all_e2e.sh --ci --full-shell --skip-rules --skip-runner --skip-ui --skip-build --list-shell-tests

# 检查所有 e2e-tests/tests/test_*.sh 都已进入 CI shell job 或显式跳过
bash scripts/ci/check-e2e-shell-ci-coverage.sh
```

### 可审计能力与结果清单

- `e2e-tests/capabilities.json` 是代理核心功能的机器可读能力矩阵；运行
  `python3 scripts/ci/check-e2e-capabilities.py` 校验 P0 测试层、平台、失败模式和证据文件。
- 统一入口结束时在 `$BIFROST_E2E_REPORT_DIR/summary.json` 生成机器可读结果，包含每个
  suite 的状态、耗时、日志和跳过原因。CI 成功与失败都会上传该报告。
- PR 的 Rust 新增/修改生产行由 `scripts/ci/coverage-diff.py` 执行 95% changed-lines
  门禁，主 Coverage 以 proxy E2E 子集执行 `bifrost-proxy` production 90% 绝对门禁；
  每周/手动任务额外生成 unit+integration、E2E-only、union 三层覆盖报告。
- 完整 Playwright suite 由独立 `E2E UI (Playwright)` job 执行，不再依赖其他 Shell
  测试间接覆盖管理端页面。

### Admin API 客户端工具

`test_utils/admin_client.sh` 提供 Admin API 的封装函数，可在自定义测试中使用：

```bash
source "$SCRIPT_DIR/test_utils/admin_client.sh"

# 示例：测试规则 CRUD
rule_id=$(create_rule '{"name":"test","content":"*.test.com http://localhost"}' | jq -r '.id')
get_rule "$rule_id"
update_rule "$rule_id" '{"name":"updated"}'
delete_rule "$rule_id"
```

## 规则文件约定

- 规则行为相关的测试规则必须存放在 `rules/` 下，不能直接写死在 `tests/` 中
- 所有 shell 测试脚本统一放在 `tests/`；`e2e-tests/scripts/` 已移除
- `rules/` 下按模块功能分目录，再按测试目标拆分 `.txt` 文件
- 每个规则文件顶部先写测试目标说明，再写规则内容
- 若脚本需要按运行时端口渲染规则，可在规则文件中使用占位符，由脚本读取后替换，但规则本体仍应保存在 `rules/`

## Echo 服务器

Echo 服务器返回 JSON 格式的请求详情，便于验证代理行为：

```bash
# 手动启动服务器
./mock_servers/start_servers.sh start

# 后台启动
./mock_servers/start_servers.sh start-bg

# 停止服务器
./mock_servers/start_servers.sh stop

# 查看状态
./mock_servers/start_servers.sh status
```

### Echo 服务器响应格式

```json
{
  "request": {
    "method": "GET",
    "path": "/test",
    "headers": {
      "Host": "example.com",
      "User-Agent": "curl/8.0"
    },
    "body": "",
    "cookies": {}
  },
  "server": {
    "protocol": "HTTP",
    "port": 3000,
    "tls_info": null
  },
  "timestamp": "2024-01-01T00:00:00Z"
}
```

### 默认端口

| 服务                  | 端口 | 环境变量          |
| --------------------- | ---- | ----------------- |
| HTTP Echo             | 3000 | `ECHO_HTTP_PORT`  |
| HTTPS Echo            | 3443 | `ECHO_HTTPS_PORT` |
| WebSocket Echo        | 3020 | `ECHO_WS_PORT`    |
| WebSocket Secure Echo | 3021 | `ECHO_WSS_PORT`   |

### 启动命令可选参数（系统代理）

- 通过环境变量控制脚本在启动代理时传入 CLI 选项：
  - ENABLE_SYSTEM_PROXY=true 启用系统代理（对应 CLI `--system-proxy`）
  - SYSTEM_PROXY_BYPASS=localhost,127.0.0.1,::1,\*.local 设置绕过列表（对应 CLI `--proxy-bypass`）
  - 例如：
    - `ENABLE_SYSTEM_PROXY=true SYSTEM_PROXY_BYPASS="localhost,127.0.0.1,::1,*.local" ./test_rules.sh rules/forwarding/http_to_http.txt`
    - `ENABLE_SYSTEM_PROXY=true PROXY_PORT=19900 ./test_pattern.sh`

## 断言库

`test_utils/assert.sh` 提供丰富的断言函数：

### HTTP 状态码断言

```bash
assert_status "200" "$HTTP_STATUS" "请求应成功"
assert_status_2xx "$HTTP_STATUS" "应返回成功状态码"
assert_status_3xx "$HTTP_STATUS" "应返回重定向状态码"
assert_status_4xx "$HTTP_STATUS" "应返回客户端错误"
assert_status_5xx "$HTTP_STATUS" "应返回服务器错误"
```

### 响应头断言

```bash
assert_header_exists "Content-Type" "$HTTP_HEADERS"
assert_header_not_exists "X-Removed" "$HTTP_HEADERS"
assert_header_value "X-Custom" "expected-value" "$HTTP_HEADERS"
assert_header_contains "Content-Type" "json" "$HTTP_HEADERS"
```

### 响应体断言

```bash
assert_body_equals "$expected" "$HTTP_BODY"
assert_body_contains "keyword" "$HTTP_BODY"
assert_body_not_contains "forbidden" "$HTTP_BODY"
assert_body_matches "pattern.*regex" "$HTTP_BODY"
```

### JSON 断言 (需要 jq)

```bash
assert_json_field ".request.method" "GET" "$HTTP_BODY"
assert_json_field_exists ".request.headers" "$HTTP_BODY"
```

### 后端验证断言

```bash
assert_backend_received_header "X-Custom" "value" "$HTTP_BODY"
assert_backend_received_method "POST" "$HTTP_BODY"
assert_backend_received_path "/api/test" "$HTTP_BODY"
assert_backend_protocol "HTTP" "$HTTP_BODY"
```

## 规则文件格式

规则文件使用简单的文本格式，每行一条规则：

```
# 这是注释
pattern protocol://target
```

### 操作符值格式

操作符后的值支持以下格式：

| 格式             | 能否包含空格 | 说明                       | 示例                                |
| ---------------- | ------------ | -------------------------- | ----------------------------------- |
| `{name}`         | ✓            | 引用值，内容定义在代码块中 | `ua://{mobile_ua}`                  |
| `` `template` `` | ✓            | 模板字符串，支持变量替换   | `` resHeaders://`X-Id: ${reqId}` `` |
| `(content)`      | ✗            | 内联值，直接使用字面内容   | `file://({"ok":true})`              |
| 简单值           | ✗            | 普通值                     | `statusCode://200`                  |
| 文件路径         | -            | 从本地文件加载             | `file:///path/to/file`              |
| URL              | -            | 从远程加载                 | `resBody://https://...`             |

**重要**: 如果值包含空格，必须使用 `{name}` 引用值方式。

````
# 错误 - 值包含空格会导致解析错误
test.local ua://Mozilla/5.0 (iPhone; CPU iPhone OS 15_0 like Mac OS X)

# 正确 - 使用引用值
test.local ua://{mobile_ua}
``` mobile_ua
Mozilla/5.0 (iPhone; CPU iPhone OS 15_0 like Mac OS X) AppleWebKit/605.1.15
````

### 支持的协议类型

| 协议            | 说明            | 示例                                    |
| --------------- | --------------- | --------------------------------------- |
| `http://`       | HTTP 转发       | `example.com http://127.0.0.1:3000`     |
| `https://`      | HTTPS 转发      | `example.com https://127.0.0.1:3443`    |
| `host://`       | 保持原协议转发  | `example.com host://localhost:8080`     |
| `ws://`         | WebSocket 转发  | `example.com ws://127.0.0.1:3020`       |
| `wss://`        | WebSocket (TLS) | `example.com wss://127.0.0.1:3021`      |
| `redirect://`   | 302 重定向      | `old.com redirect://https://new.com`    |
| `reqHeaders://` | 修改请求头      | `example.com reqHeaders://{...}`        |
| `resHeaders://` | 修改响应头      | `example.com resHeaders://{...}`        |
| `statusCode://` | 修改状态码      | `example.com statusCode://201`          |
| `method://`     | 修改请求方法    | `example.com method://POST`             |
| `ua://`         | 修改 User-Agent | `example.com ua://CustomUA`             |
| `referer://`    | 修改 Referer    | `example.com referer://https://ref.com` |
| `reqDelay://`   | 请求延迟 (ms)   | `example.com reqDelay://500`            |
| `resDelay://`   | 响应延迟 (ms)   | `example.com resDelay://1000`           |
| `resCors://`    | 添加 CORS 头    | `example.com resCors://*`               |
| `reqCookies://` | 修改请求 Cookie | `example.com reqCookies://{...}`        |
| `resCookies://` | 设置响应 Cookie | `example.com resCookies://{...}`        |

## 测试流程

脚本执行以下步骤：

1. **检查依赖** - 验证 curl, python3, jq 等工具
2. **编译代理** - 自动编译最新的 Bifrost 二进制文件
3. **启动 Echo 服务器** - 启动 HTTP/HTTPS/WebSocket Echo 服务器
4. **启动代理** - 使用指定规则文件启动 Bifrost
5. **执行测试** - 发送请求并验证代理行为
6. **输出结果** - 显示通过/失败的断言统计

## 环境变量

| 变量              | 说明                  | 默认值      |
| ----------------- | --------------------- | ----------- |
| `PROXY_PORT`      | 代理服务器监听端口    | `8080`      |
| `PROXY_HOST`      | 代理服务器主机地址    | `127.0.0.1` |
| `ECHO_HTTP_PORT`  | HTTP Echo 服务器端口  | `3000`      |
| `ECHO_HTTPS_PORT` | HTTPS Echo 服务器端口 | `3443`      |
| `ECHO_WS_PORT`    | WebSocket Echo 端口   | `3020`      |
| `ECHO_WSS_PORT`   | WebSocket Secure 端口 | `3021`      |

## 添加新测试

### 1. 在现有分类中添加规则

```bash
# 编辑现有规则文件
vim rules/forwarding/http_to_http.txt

# 添加新规则
echo "new-test.local http://127.0.0.1:3000" >> rules/forwarding/http_to_http.txt
```

### 2. 创建新的测试文件

```bash
# 创建新规则文件
cat > rules/forwarding/custom_forward.txt << 'EOF'
# 自定义转发测试
custom-domain.local http://127.0.0.1:3000
EOF

# 运行测试
./test_rules.sh rules/forwarding/custom_forward.txt
```

### 3. 创建新的测试分类

```bash
# 创建新分类目录
mkdir -p rules/my_category

# 创建测试文件
cat > rules/my_category/test.txt << 'EOF'
# My Category Tests
test.local http://127.0.0.1:3000
EOF

# 运行该分类的所有规则测试
./run_all_tests_parallel.sh -c my_category
```

## 故障排查

### 遗留进程清理

测试运行后可能会有 mock server 或代理进程未正确清理，导致后续测试失败或端口占用。只能按本次测试记录的 PID、进程组、端口或带有 `.bifrost-e2e-owned` 标记的数据目录定向清理。

```bash
# 推荐：让测试 trap 调用共享 helper，只回收测试沙箱内 PID 文件指向的进程
source e2e-tests/test_utils/process.sh
kill_bifrost_in_data_root "$BIFROST_E2E_SANDBOX_DIR"

# 检查进程是否清理干净
ps aux | grep -E "(echo_server|bifrost)" | grep -v grep
```

**禁止**：不得使用 `pkill -f bifrost`、`killall bifrost` 或 Windows 全映像名 `taskkill /IM bifrost.exe`。这些命令会停止开发者正在使用的正式 9900 服务及其他 worktree 实例。

### 代理启动失败

```bash
# 检查端口占用
lsof -i :8080

# 使用其他端口
./test_rules.sh -p 9090 rules/forwarding/http_to_http.txt
```

### Echo 服务器启动失败

```bash
# 检查 Python 环境
python3 --version

# 手动启动查看错误
python3 mock_servers/http_echo_server.py

# 检查端口占用
lsof -i :3000
```

### 测试超时

```bash
# 增加 TIMEOUT 环境变量
TIMEOUT=30 ./test_rules.sh rules/forwarding/http_to_http.txt
```

## check_rules.py - 规则语法检查

检查规则文件中操作符后的值是否符合语法要求。

```bash
# 检查所有规则文件
python3 check_rules.py

# 检查单个文件
python3 check_rules.py rules/request_modify/ua.txt

# 仅显示错误
python3 check_rules.py --errors-only
```

### 检测的问题

| 问题类型     | 示例                       | 说明              |
| ------------ | -------------------------- | ----------------- |
| 值包含空格   | `ua://Mozilla/5.0 (iPhone` | 空格导致值被截断  |
| 内联值空格   | `file://(hello world)`     | `()` 内不能有空格 |
| 括号不匹配   | `resBody://{incomplete`    | 引用值括号未闭合  |
| 反引号不匹配 | ``ua://`template``         | 模板字符串未闭合  |

### 选项

| 选项               | 说明                         |
| ------------------ | ---------------------------- |
| `-h, --help`       | 显示帮助信息                 |
| `--errors-only`    | 仅显示错误，不显示通过的文件 |
| `--base-path PATH` | 指定规则文件基础路径         |

### 输出示例

```
检查规则文件...

✗ rules/request_modify/ua.txt:11
   错误: 值中包含未闭合的括号 (，可能因空格被截断，请使用引用值 {name}
   当前: ua://Mozilla/5.0(iPhone
   建议: 定义引用值 {ua_value} 并使用 ua://{ua_value}

──────────────────────────────────────────────────
检查完成: 39 个文件
  ✓ 通过: 38 个
  ✗ 错误: 1 个 (1 处问题)
```
