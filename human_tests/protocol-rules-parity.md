# 全接入协议规则对齐测试（Protocol Rules Parity）

## 功能模块说明

验证 Bifrost 支持的全部 8 种设备接入协议（`HTTP Proxy`、`SOCKS5`、`HTTPS Proxy (--https)`、`Shadowsocks 2022`、`Trojan`、`Hysteria 2`、`TUIC v5`、`WireGuard`）在连接后，转发、请求/响应改写、TLS/HTTP2/HTTP3 解码、各类伪造响应（`statusCode`、`resBody`、`file://(inline)`、`file:///disk`、`tpl://(inline)`、`rawfile://(inline)`）、重定向（`redirect`）、`tlsPassthrough` 与 Traffic 抓包记录均完整生效，且不破坏既有默认透传和隔离契约。

## 前置条件

- 在项目根目录先编译当前分支最新二进制：
  ```bash
  cargo build --bin bifrost
  ```
- 准备 `sing-box`（带 WireGuard 支持）以及安装了 `h2`、`aioquic` 且 OpenSSL 支持 TLS 1.3 的 Python 3.11+ 环境。
- 所有命令必须使用隔离数据目录、非 `9900` 端口，并设置护栏变量：
  ```bash
  export BIFROST_BIN="./target/debug/bifrost"
  export BIFROST_DISABLE_TRAY=1
  export BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT=1
  ```

## 测试用例列表

### TC-PRP-01 · HTTPS/H2/H3 解码伪造与 `resHeaders` 对齐回归

- **背景（原 Bug）**：修复前，HTTPS/H2/H3 解码路径 `handle_decoded_request` 对 `file://(...)` / `tpl://(...)` / `rawfile://(...)` 内联值按磁盘路径读取返回 500，且 `redirect://` / `file://` / `tpl://` / `rawfile://` 响应未统一叠加 `resHeaders://`。
- **操作步骤**：
  1. 使用隔离数据目录和临时端口启动 `./target/debug/bifrost start -H 127.0.0.1 -p <PORT> --no-system-proxy --unsafe-ssl --intercept --skip-cert-check --rules-file <RULES_FILE>`，加载覆盖 `file://(inline)`、`file:///disk`、`tpl://(inline)`、`rawfile://(inline)`、`redirect://301:...`、`statusCode://201` + `resBody://(...)` 且同时携带 `resHeaders://(...)` 的规则。
  2. 通过 HTTP CONNECT（HTTP/1.1 与 HTTP/2）及 UDP 原生 HTTP/3 分别请求各伪造/重定向域名：
     - `https://mock-file-inline.parity.test/get`
     - `https://mock-file-disk.parity.test/get`
     - `https://mock-tpl.parity.test/get`
     - `https://mock-rawfile.parity.test/get`
     - `https://mock-redirect.parity.test/old`
     - `https://mock-status.parity.test/get`
- **预期结果**：
  - `file://(inline)` 返回 `200`，正文匹配内联内容，响应头包含 `X-Rule-Mock: file-inline`。
  - `file:///disk` 返回 `200`，正文匹配磁盘文件内容，响应头包含 `X-Rule-Mock: file-disk`。
  - `tpl://(inline)` 返回 `200`，`${host}` / `${method}` 模板变量完成替换，响应头包含 `X-Rule-Mock: tpl`。
  - `rawfile://(inline)` 返回 `201`，响应头包含 `X-Raw: yes` 与 `X-Rule-Mock: rawfile`，正文为 `rawfile-inline-body`。
  - `redirect://301:...` 返回 `301`，`Location` 指向目标地址且包含 `X-Rule-Mock: redirect`。
  - `statusCode://201` + `resBody://(...)` 返回 `201`，正文匹配 `resBody` 内容且包含 `X-Rule-Mock: status`。

### TC-PRP-02 · HTTPS Proxy (`--https`) 默认透传与按需解码回归

- **背景（原 Bug）**：修复前，`SecureProxy` 扩展被无条件放入 `force_passthrough`，导致即便显式开启全局 TLS 解码或 `intercept_include` 白名单，通过 `--https` 接入的 HTTPS CONNECT 流量也始终透传，规则全部失效。
- **操作步骤**：
  1. 使用 `--https <HTTPS_PORT>` 启动隔离 Bifrost 实例，创建临时代理账号，先保持 `enable_tls_interception=false` 且白名单为空，通过带代理鉴权的 HTTPS Proxy 发送加密 HTTPS 请求。
  2. 通过 Admin API 开启 `enable_tls_interception=true`，复用同一 `--https` 端口分别发起 HTTP/1.1 与 HTTP/2 HTTPS 请求覆盖转发、头/正文改写、伪造、重定向与 `tlsPassthrough`。
- **预期结果**：
  - 默认关闭解包时，HTTPS Proxy 保持透传，上游原始证书与原始响应直通返回（不触发自动解包）。
  - 开启解包后，HTTPS Proxy 支持 HTTP/1.1 与 HTTP/2 解码，转发、请求/响应头与正文替换、`statusCode`/`resBody`/`file`/`tpl`/`rawfile`/`redirect` 与 `tlsPassthrough` 全部生效。

### TC-PRP-03 · SOCKS5 明文 HTTP 全规则与虚拟域名回归

- **背景（原 Bug）**：修复前，SOCKS5 明文 HTTP 仅支持简单 `host://` 头改写和流式转发，对 `reqHeaders`/`resHeaders`/`reqReplace`/`resReplace`/`statusCode`/`resBody`/`file`/`tpl`/`rawfile`/`redirect` 不生效，且对无真实 DNS/上游监听的虚拟域名在 TCP 建连阶段即报错返回。
- **操作步骤**：
  1. 启动带 SOCKS5 监听（或同端口多路复用）的隔离 Bifrost 实例并加载 `e2e-tests/rules/udp_tunnels/protocol_rules_parity.txt`。
  2. 使用 `curl --socks5-hostname 127.0.0.1:<PORT>` 分别访问明文 HTTP 虚拟域名：
     - `http://fwd-http.parity.test/echo`（转发 + `reqHeaders` + `resHeaders` + `reqReplace` + `resReplace`）
     - `http://mock-status.parity.test/get`（`statusCode://201` + `resBody` + `resHeaders`）
     - `http://mock-file-inline.parity.test/get`、`http://mock-tpl.parity.test/get`、`http://mock-rawfile.parity.test/get`、`http://mock-redirect.parity.test/old`
- **预期结果**：
  - SOCKS5 对命中的虚拟域名不因无真实上游连接而失败，全部返回规则对应的转发/改写/伪造/重定向结果。

### TC-PRP-04 · SOCKS5 HTTPS HTTP/2 ALPN 与解码规则回归

- **背景（原 Bug）**：修复前，SOCKS5 TLS 拦截强制传入空 ALPN 列表且仅使用 HTTP/1.1 服务构建器，导致客户端无法协商 HTTP/2，且 H2 转发至 HTTP/1.1 上游时缺少版本归一化与 `Host` 补齐。
- **操作步骤**：
  1. 使用隔离 Bifrost 实例并启用 TLS 拦截，执行：
     ```bash
     curl --socks5-hostname 127.0.0.1:<PORT> --cacert <TEMP_DATA_DIR>/certs/ca.crt --http2 -sv https://fwd-https.parity.test/echo
     ```
  2. 额外运行既有脚本回归：
     ```bash
     BIFROST_BIN="./target/debug/bifrost" bash e2e-tests/tests/test_socks5_tls_rules.sh
     ```
- **预期结果**：
  - TLS 握手协商 `ALPN: h2`，返回 `HTTP/2 200`，转发目标、请求/响应头及正文改写全部生效；`test_socks5_tls_rules.sh` 全部通过。

### TC-PRP-05 · SOCKS5 UDP 原生 HTTP/3 解码与规则回归

- **背景（原 Bug）**：修复前，SOCKS5 UDP relay 未接入 `Inspector` 与 `encrypted::inspect::h3_in::Sessions`，原生 QUIC/HTTP/3 流量无法在 SOCKS5 UDP 通道解码和执行规则。
- **操作步骤**：
  1. 启动隔离 Bifrost 实例并开启 TLS 拦截，通过 SOCKS5 `UDP ASSOCIATE` 向 `198.51.100.10:443` 发送带 SNI 的原生 HTTP/3（QUIC）请求，分别覆盖转发改写、`statusCode`/`resBody`、`file://(inline)`、`file:///disk`、`tpl://(inline)`、`rawfile://(inline)`、`redirect://301` 与 `tlsPassthrough`。
  2. 运行既有 SOCKS5 UDP 规则脚本回归：
     ```bash
     BIFROST_BIN="./target/debug/bifrost" BIFROST_DATA_DIR="$(mktemp -d)" bash e2e-tests/tests/test_socks5_udp_rules.sh
     ```
- **预期结果**：
  - SOCKS5 UDP 原生 HTTP/3 解码成功，上述全部规则按预期返回响应并记录到 Traffic 列表；`test_socks5_udp_rules.sh` 全部通过。

### TC-PRP-06 · 8 种接入协议全规则矩阵端到端验收与既有套件回归

- **操作步骤**：
  1. 执行全 8 协议矩阵 E2E 脚本：
     ```bash
     BIFROST_BIN="./target/debug/bifrost" SING_BOX_BIN="$SING_BOX_BIN" \
       "$PYTHON_BIN" -B e2e-tests/tests/test_protocol_rules_parity.py
     ```
  2. 执行相关既有协议与监听回归套件：
     ```bash
     BIFROST_BIN="./target/debug/bifrost" SING_BOX_BIN="$SING_BOX_BIN" \
       "$PYTHON_BIN" -B e2e-tests/tests/test_vpn_inspection.py
     BIFROST_BIN="./target/debug/bifrost" SING_BOX_BIN="$SING_BOX_BIN" \
       "$PYTHON_BIN" -B e2e-tests/tests/test_listener_routing.py
     BIFROST_BIN="./target/debug/bifrost" \
       "$PYTHON_BIN" -B e2e-tests/tests/test_admin_https.py
     ```
- **预期结果**：
  - `test_protocol_rules_parity.py` 输出 8 种协议（`http_proxy`、`socks5`、`https_proxy`、`shadowsocks`、`trojan`、`hysteria2`、`tuic`、`wireguard`）在 HTTP/1.1、HTTPS H1.1、HTTPS H2 与 6 种 UDP 协议原生 HTTP/3 下的全部规则用例及 Traffic 记录断言全部 PASS。
  - `test_vpn_inspection.py`、`test_listener_routing.py`、`test_admin_https.py` 全部 PASS，无默认透传或既有能力回归。

## 清理步骤

- 停止本次测试派生的临时 `bifrost`、`sing-box` 与回显服务进程（禁止触碰 `9900` 端口及 `~/.bifrost`）。
- 删除本次测试创建的临时数据目录（如 `mktemp -d` 目录）。
