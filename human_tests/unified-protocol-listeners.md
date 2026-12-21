# 统一协议监听管理、策略中心设备账号修复与观测全协议统计

## 功能模块说明

验证以下三项用户可感知能力的端到端行为与亮暗双主题一致性：
1. **统一协议监听表（设置 → 代理）**：普通启动/桌面端下可直接启停全部 6 种协议监听（`HTTPS`、`TUIC`、`Hysteria 2`、`WireGuard`、`Trojan`、`Shadowsocks`）并修改端口；主代理端口（HTTP / SOCKS5）合并至同一表格顶部，启停开关锁定不可停止、端口可在线编辑且不中断已开启的协议监听。
2. **策略中心 → 设备账号（仅 TCP 主代理 / 桌面端 Origin）**：在桌面端（`tauri://localhost` / `http(s)://tauri.localhost`）及仅启用主 TCP 代理、其余模式均未开启时，不再出现 CORS/重连报错，正常展示友好引导并可直接跳转至协议监听开启，同时继续拒绝非信任跨站 Origin。
3. **观测 → 协议与应用**：完整统计并展示全部 13 种传输与代理/VPN 接入协议（`HTTP`、`HTTPS`、`隧道`、`WS`、`WSS`、`H3`、`SOCKS5`、`HTTPS 代理`、`Shadowsocks`、`Trojan`、`Hysteria 2`、`TUIC`、`WireGuard`），外层代理模式统计不重复计入全局总量。

## 前置条件

- 构建包含最新前端资源的当前分支二进制：
  ```bash
  pnpm --dir web run build
  SKIP_FRONTEND_BUILD=1 cargo build --bin bifrost
  ```
- 所有测试均使用独立临时数据目录（`mktemp -d`）和动态非 `9900` 端口，并设置启动护栏：
  ```bash
  export BIFROST_DISABLE_TRAY=1
  export BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT=1
  ```

## 测试用例列表

### TC-UPL-01 · 普通/桌面启动下统一协议监听热启停、改端口与主端口热重绑

- **背景（原 Bug）**：修复前，未携带 `--vpn`/`--https` 的桌面端或普通启动下「协议监听」表格完全只读且无法启停或修改端口，主代理端口拆在下方独立卡片中。
- **操作步骤**：
  1. 使用隔离数据目录和临时端口 `<PORT>` 启动 `./target/debug/bifrost start -H 127.0.0.1 -p <PORT> --no-system-proxy --skip-cert-check`。
  2. 确认初始状态下 `GET /_bifrost/api/config/vpn` 返回 `mode: null` 且未提前生成 `vpn/credentials.json`，`GET /_bifrost/api/config/vpn/listeners/manage` 返回 `manageable: true` 与 `main_port_editable: true`。
  3. 打开 WebUI `http://127.0.0.1:<PORT>/_bifrost/settings?tab=proxy`，检查顶部「协议监听」表格：第 1 行为主代理（开关锁定为开启且不可点击，端口输入框可编辑），其余 6 行为 `HTTPS`、`TUIC`、`Hysteria 2`、`WireGuard`、`Trojan`、`Shadowsocks`。
  4. 通过 `PUT /_bifrost/api/config/vpn/listeners/manage`（或 UI 开关与端口应用按钮）开启 `https` 与 `tuic`、修改端口、验证端口冲突回滚，并在两项协议运行期间调用 `PUT /_bifrost/api/config/server` 热切换主代理端口至 `<NEW_PORT>`。
  5. 关闭 `tuic` 与 `https`，确认端口释放、`mode` 回到 `null`。
- **预期结果**：
  - 主代理行开关不可停但支持热改端口；与活跃协议端口冲突时返回明确错误，切换至空闲端口成功且 `https`/`tuic` 监听保持不中断。
  - 首次开启协议时才按需生成权限为 `0600` 的 `vpn/credentials.json` 并持久化 `enabled` 与端口配置；关闭后立即释放 socket 并从 `vpn_listeners` 注销。

### TC-UPL-02 · 策略中心「设备账号」桌面端 Origin 与无 VPN 监听回归

- **背景（原 Bug）**：修复前，`/api/policy/devices` 排除了 CORS 且拒绝 `Origin: tauri://localhost`，导致桌面端进入「策略中心 → 设备账号」出现红色报错「Bifrost 核心正在启动，界面重连中…」。
- **操作步骤**：
  1. 在仅启动主 TCP 代理（0 个 VPN 监听开启）的隔离实例上，分别带 `Origin: tauri://localhost` 与 `Origin: https://evil.example` 请求 `OPTIONS` 和 `GET /_bifrost/api/policy/devices`。
  2. 在浏览器打开 `http://127.0.0.1:<PORT>/_bifrost/settings?tab=policy`，验证空监听状态页面表现。
  3. 在协议监听中开启 `tuic` 后再次查询 `/_bifrost/api/policy/devices`，关闭 `tuic` 后再次查询。
- **预期结果**：
  - `Origin: tauri://localhost` 返回 `204`（预检）与 `200`（GET）并携带 `Access-Control-Allow-Origin: tauri://localhost`，响应 `listeners: []`、`rows: []`。
  - `Origin: https://evil.example` 返回 `403 Forbidden` 且不包含 `Access-Control-Allow-Origin`。
  - UI 无红色错误提示，展示友好信息条及「前往协议监听开启」跳转链接；开启 `tuic` 后即时挂载为可用监听，关闭后即时解绑。

### TC-UPL-03 · 观测页「协议与应用」全 13 种协议统计与防双算

- **背景（原 Bug）**：修复前，观测页仅硬编码 7 种协议（还包含无效的 `h3s`），`HTTPS Proxy`、`Shadowsocks`、`Trojan`、`Hysteria 2`、`TUIC`、`WireGuard` 完全未统计、未展示。
- **操作步骤**：
  1. 开启 `https` 协议监听并通过该 HTTPS Proxy 发送一次带鉴权的真实代理请求。
  2. 查询 `GET /_bifrost/api/metrics`，检查全部 13 个协议字段及全局总量。
  3. 在浏览器打开 `http://127.0.0.1:<PORT>/_bifrost/settings?tab=metrics&view=breakdown` 查看「协议」列表。
- **预期结果**：
  - `/_bifrost/api/metrics` 返回 `http`、`https`、`tunnel`、`ws`、`wss`、`h3`、`socks5`、`https_proxy`、`shadowsocks`、`trojan`、`hysteria2`、`tuic`、`wireguard` 全部 13 个协议桶，`https_proxy.requests >= 1` 且收发字节大于 0，同时全局 `total_requests` 未被重复累加。
  - UI 表格完整展示全部 13 行协议，不包含无效 `H3S`。

### TC-UPL-04 · 亮暗双主题 UI 视觉与交互验收

- **操作步骤**：
  1. 在 Playwright 中分别以普通启动模式和 `BIFROST_UI_TEST_VPN=1` 模式执行：
     ```bash
     BIFROST_UI_TEST_SERVE_BUILT_FRONTEND=1 BIFROST_UI_TEST_PREBUILT_BINARY="./target/debug/bifrost" \
       pnpm --dir web exec playwright test tests/ui/vpn-ports.spec.ts tests/ui/policy-center.spec.ts
     BIFROST_UI_TEST_VPN=1 BIFROST_UI_TEST_SERVE_BUILT_FRONTEND=1 BIFROST_UI_TEST_PREBUILT_BINARY="./target/debug/bifrost" \
       pnpm --dir web exec playwright test tests/ui/vpn-ports.spec.ts tests/ui/policy-center.spec.ts
     ```
- **预期结果**：
  - 在亮色（Light）与暗色（Dark）双主题下，「协议监听」统一表格、「策略中心 → 设备账号」引导与管理、「观测 → 协议与应用」13 种协议表格均排版清晰、对比度正常、交互无控制台错误，所有用例全部通过。

### TC-UPL-05 · 既有协议与契约无回归验收

- **操作步骤**：
  1. 运行 `BIFROST_BIN="./target/debug/bifrost" bash e2e-tests/tests/test_socks5_tls_rules.sh` 与 `BIFROST_BIN="./target/debug/bifrost" python3 -B e2e-tests/tests/test_admin_https.py`。
  2. 运行 `cargo test -p bifrost-storage vpn`、`cargo test -p bifrost-admin --lib vpn_ports_http_contract_has_no_credentials_and_limits_updates` 与 `cargo test -p bifrost-proxy --lib https_listener::vpn::tests::`。
- **预期结果**：
  - 既有 `/api/config/vpn`、`GET /api/config/vpn/listeners`、SOCKS5 TLS 规则与 Admin HTTPS 契约全部通过，无回归。

## 清理步骤

- 停止本次测试启动的临时 `bifrost` 与回显服务进程，删除 `mktemp -d` 创建的临时数据目录；确认正式端口 `9900` 与 `~/.bifrost` 未被触碰。
