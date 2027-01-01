# Rust Dependency Audit CI 真实场景测试

## 功能模块说明

验证 Rust 依赖审计能力：未使用依赖通过 `cargo-udeps` 检查，重复版本依赖通过 `cargo-deny` 检查，并接入 GitHub Actions 与本地 `local-ci`。同时覆盖 Dependabot Security and quality 中 Rust 告警的本地修复回归：根工作区与桌面锁文件必须没有 `cargo audit` vulnerabilities，可安全处理的 Security/Quality 告警必须从漏洞范围或依赖图移除，剩余 upstream GTK/Tauri informational warning 必须有明确上游归因。

## 前置条件

1. 当前目录为仓库根目录。
2. 已安装 Rust stable 与 nightly toolchain。
3. 已安装 `cargo-deny` 与 `cargo-udeps`。
4. 已安装 `cargo-audit`。
5. 当前工作区依赖已可正常解析。

## 测试用例列表

### TC-RDA-01 直接执行 Rust 依赖审计脚本

操作步骤：

1. 执行 `bash scripts/ci/rust-dependency-audit.sh`。

预期结果：

1. 命令退出码为 0。
2. 输出包含 `Checking duplicate Rust dependencies with cargo-deny`。
3. 输出包含 `Checking unused Rust dependencies with cargo-udeps`。
4. `cargo-udeps` 输出未报告 unused dependencies。

### TC-RDA-02 local-ci 默认静态路径执行依赖审计

操作步骤：

1. 执行 `bash scripts/ci/local-ci.sh --skip-e2e`。

预期结果：

1. 命令退出码为 0。
2. Local CI Report 中包含 `Rust dependency audit`。
3. `Rust dependency audit` 结果为 PASS。

### TC-RDA-03 local-ci 可显式跳过依赖审计

操作步骤：

1. 执行 `bash scripts/ci/local-ci.sh --skip-e2e --skip-deps-audit`。

预期结果：

1. 命令退出码为 0。
2. Local CI Report 中包含 `Rust dependency audit (skipped)`。
3. 其他静态检查仍正常执行。

### TC-RDA-04 工具缺失时给出明确错误

操作步骤：

1. 执行 `PATH="/usr/bin:/bin" bash scripts/ci/rust-dependency-audit.sh`。

预期结果：

1. 命令退出码非 0。
2. stderr 输出包含 `required command not found`。
3. 错误信息包含缺失工具名称。

### TC-RDA-05 根工作区 Rust Security 告警清零

操作步骤：

1. 执行 `cargo audit --json --no-fetch > /tmp/bifrost-root-audit.json`。
2. 执行 `python3 - <<'PY'
import json
data = json.load(open('/tmp/bifrost-root-audit.json'))
print(len(data['vulnerabilities']['list']))
PY`。

预期结果：

1. `cargo audit` 命令退出码为 0。
2. Python 输出为 `0`。
3. 审计结果不再包含 `RUSTSEC-2026-0119`、`RUSTSEC-2022-0013`、`RUSTSEC-2022-0006`、`RUSTSEC-2026-0104`、`RUSTSEC-2026-0098` 或 `RUSTSEC-2026-0099`。

### TC-RDA-06 桌面 Tauri 锁文件 Rust Security 告警清零

操作步骤：

1. 执行 `cargo audit --file desktop/src-tauri/Cargo.lock --json --no-fetch > /tmp/bifrost-desktop-audit.json`。
2. 执行 `python3 - <<'PY'
import json
data = json.load(open('/tmp/bifrost-desktop-audit.json'))
print(len(data['vulnerabilities']['list']))
PY`。

预期结果：

1. `cargo audit` 命令退出码为 0。
2. Python 输出为 `0`。
3. 审计结果不再包含 `rustls-webpki 0.103.10` 相关 security advisories。

### TC-RDA-07 可安全处理的 Rust Quality 告警已从根依赖图移除

操作步骤：

1. 执行 `cargo tree -i bincode`。
2. 执行 `cargo tree -i rustls-pemfile`。
3. 执行 `cargo tree -i serial`。
4. 执行 `cargo tree -i lru@0.12.5`。
5. 执行 `cargo tree -i rand@0.8.5`。
6. 执行 `cargo tree -i rand@0.9.2`。

预期结果：

1. 每条命令均以非 0 退出或输出明确说明没有匹配 package。
2. 根依赖图中不再包含 `bincode`、`rustls-pemfile`、`serial`、`lru 0.12.5`、`rand 0.8.5` 或 `rand 0.9.2`。

### TC-RDA-08 剩余 Rust Quality warning 有明确分类

操作步骤：

1. 执行 `cargo audit --json --no-fetch > /tmp/bifrost-root-audit.json`。
2. 执行 `cargo audit --file desktop/src-tauri/Cargo.lock --json --no-fetch > /tmp/bifrost-desktop-audit.json`。
3. 打开 `design/rust-dependency-audit-ci.md` 的 `剩余 informational quality 告警` 小节。

预期结果：

1. 根工作区与桌面锁文件的 `vulnerabilities.list` 均为空。
2. 根工作区和桌面锁文件剩余 warnings 中的 GTK3/glib/proc-macro-error、`fxhash`、`paste`、`proc-macro-error2`、桌面 `unic-*` 均能在设计文档中找到上游来源和本轮不直接替换的原因；桌面 build-time `rand 0.7.3` 已由 Tauri 升级移除，不再作为剩余 warning 分类项。
3. 本轮没有新增 cargo-audit ignore 来隐藏剩余 warning。

### TC-RDA-09 TLS PEM 迁移保持证书功能可用

操作步骤：

1. 执行 `cargo test -p bifrost-tls`。

预期结果：

1. 命令退出码为 0。
2. 测试覆盖 CA 证书、私钥与安装相关 PEM 解析路径。
3. `Cargo.toml` 中不再通过 workspace 直接依赖 `rustls-pemfile`。

### TC-RDA-10 Traffic DB detail blob 改用 postcard 后读写正常

操作步骤：

1. 执行 `cargo test -p bifrost-admin traffic_db --lib`。

预期结果：

1. 命令退出码为 0。
2. Traffic DB 详情写入、读取、搜索和清理相关测试通过，其中 `test_get_by_id_loads_detail_fields_from_split_table` 覆盖 headers/body_ref/socket_status 经 postcard 编解码后的往返一致性。
3. `bifrost-admin` 不再直接依赖 `bincode`，detail blob 编解码统一走 `encode_detail_blob`/`decode_detail_blob`（postcard）。

### TC-RDA-11 Admin 与 Agent 依赖升级后仍可编译

操作步骤：

1. 执行 `cargo check -p bifrost-agent -p bifrost-admin`。

预期结果：

1. 命令退出码为 0。
2. `portable-pty 0.9` 与 Windows target `local-ip-address 0.6.13` 相关编译图可正常解析。
3. 输出中没有 `serial 0.4.0` 相关依赖链。

### TC-RDA-12 postcard 迁移不引入新安全告警

操作步骤：

1. 执行 `cargo audit --no-fetch --json > /tmp/bifrost-root-audit.json`。
2. 执行 `python3 - <<'PY'
import json
d = json.load(open('/tmp/bifrost-root-audit.json'))
print('vulns', d['vulnerabilities']['count'])
kinds = {k: len(v or []) for k, v in d.get('warnings', {}).items()}
print('warnings', kinds)
PY`。
3. 执行 `cargo tree -i atomic-polyfill`。
4. 执行 `cargo tree -i heapless`。

预期结果：

1. `vulns` 输出为 `0`。
2. `warnings` 与未引入 postcard 前的基线一致（`unmaintained=13`、`unsound=1`），即 postcard 链没有新增 advisory warning。
3. `cargo tree -i atomic-polyfill` 与 `cargo tree -i heapless` 均报告没有匹配 package，证明 `postcard` 以 `default-features = false` + `alloc` 引入，未带入 `heapless`/`atomic-polyfill`（RUSTSEC-2023-0089）。

### TC-RDA-13 2026-06-19 Dependabot Rust open alerts 修复回归

操作步骤：

1. 执行 `cargo audit --json > /tmp/bifrost-root-audit.json`。
2. 执行 `cargo audit --file desktop/src-tauri/Cargo.lock --json > /tmp/bifrost-desktop-audit.json`。
3. 执行 `python3 - <<'PY'
import json
root = json.load(open('/tmp/bifrost-root-audit.json'))
desktop = json.load(open('/tmp/bifrost-desktop-audit.json'))
print('root_vulns', root['vulnerabilities']['count'])
print('desktop_vulns', desktop['vulnerabilities']['count'])
PY`。
4. 执行 `python3 - <<'PY'
from pathlib import Path

def versions(lock_path, names):
    result = {name: [] for name in names}
    name = version = None
    for raw in Path(lock_path).read_text().splitlines():
        line = raw.strip()
        if line == '[[package]]':
            if name in result and version:
                result[name].append(version)
            name = version = None
        elif line.startswith('name = '):
            name = line.split('=', 1)[1].strip().strip('"')
        elif line.startswith('version = '):
            version = line.split('=', 1)[1].strip().strip('"')
    if name in result and version:
        result[name].append(version)
    for key, values in result.items():
        print(lock_path, key, sorted(set(values)))

versions('Cargo.lock', ['jsonwebtoken', 'tar', 'glib'])
versions('desktop/src-tauri/Cargo.lock', ['openssl', 'tauri', 'rand', 'glib'])
PY`。
5. 执行 `SKIP_FRONTEND_BUILD=1 cargo test -p bifrost-admin admin_auth --lib`。
6. 打开 `design/rust-dependency-audit-ci.md` 的 `2026-06-19 Dependabot Rust open alerts 复核` 小节。

预期结果：

1. 根工作区与 desktop 锁文件的 `vulnerabilities.count` 均为 `0`。
2. 根锁文件中 `jsonwebtoken` 版本不低于 `10.3.0`，`tar` 版本不低于 `0.4.46`。
3. desktop 锁文件中 `openssl` 版本不低于 `0.10.80`，`tauri` 版本不低于 `2.11.1`，且不再包含 `rand 0.7.x`。
4. `cargo test -p bifrost-admin admin_auth --lib` 通过，证明 JWT HS256 发放、校验、撤销路径在 `jsonwebtoken 10` + `aws_lc_rs` provider 下可用。
5. `glib 0.18.5` 如仍存在，必须在设计文档中说明它来自 `tao` / Tauri Wry / GTK3 上游平台栈，且本轮没有新增 cargo-audit ignore 或强行跨 gtk-rs major patch 来隐藏风险。

### TC-RDA-14 双锁文件安全审计与 SQLite 无符号整数兼容性

1. 执行 `bash scripts/ci/sync-cargo-lockfiles.sh --check`，确认两份锁文件与清单一致。
2. 执行 `cargo audit --deny unsound --deny yanked` 和 `cargo audit --no-fetch --deny unsound --deny yanked --file desktop/src-tauri/Cargo.lock`，用同一份 RustSec 数据库审计两个工作区。两条命令均应成功，单独记录停止维护的警告。
3. 执行 `cargo tree --locked -e features -i rusqlite`，确认启用了 `bundled`、`backup` 和 `fallible_uint`。
4. 执行 `SKIP_FRONTEND_BUILD=1 cargo test --locked -p bifrost-admin --lib im_gateway::group_context`，确认群聊上下文测试实际执行并通过，覆盖 SQLite 消息读写与时间戳转换。

### TC-RDA-15 自维护依赖与兼容性

1. 执行 `cargo test --manifest-path vendor/bifrost-chrono/Cargo.toml --locked --features serde --lib --test bifrost`，确认上游单元测试与历史时间字符串、时区转换和日志日期回归通过。执行 `cargo audit --file vendor/bifrost-chrono/Cargo.lock --deny unmaintained --deny unsound --deny yanked`，独立测试依赖应通过审计。
2. 在 macOS 执行 `cargo test --manifest-path vendor/sysproxy/Cargo.toml --lib finds_loopback_without_touching_system_proxy`，只读查询应将回环地址映射到 lo0。
3. 执行 `cargo tree --manifest-path desktop/src-tauri/Cargo.toml --all-features --target all --locked -i chrono`，预期无活动依赖。将包名替换为 `bifrost-chrono` 后应看到本地包及使用它的 crate。
4. 执行 `SKIP_FRONTEND_BUILD=1 cargo test --locked -p skills -p bifrost-agent --lib frontmatter`，验证正常、非法和多行 YAML，正文应保留。
5. 执行 `SKIP_FRONTEND_BUILD=1 cargo test --locked -p bifrost-admin --lib im_gateway::scheduler`，确认预览与执行一致，夏令时跳时、回拨、非法时区和越界时间的测试全部通过。

### TC-RDA-16 全量升级和私有包上游复核

1. 分别以根目录和 `desktop/src-tauri` 为工作目录执行 `cargo metadata --locked --all-features --format-version 1`。确认两份图都使用注册表 glib 0.22，均无 glib 路径补丁，chrono 来自 bifrost-chrono。
2. 对 `Cargo.lock`、`desktop/src-tauri/Cargo.lock` 和 `vendor/bifrost-chrono/Cargo.lock` 逐一执行 `cargo audit --deny unsound --deny yanked --file <锁文件>`，确认没有漏洞、不健全或撤回告警。复核其他告警的传递依赖来源。
3. 下载 `https://index.crates.io/ch/ro/chrono` 到临时文件，执行 `python3 scripts/ci/check_chrono_upstream.py "$HOME/.cargo/advisory-db" <临时文件>`。预期校验通过。追加一条版本号更高的未撤回模拟记录后重跑，必须非零退出并提示复核新版本。删除测试文件。
4. 运行 `actionlint .github/workflows/rust-dependency-review.yml` 和 `python3 scripts/ci/tests/test_chrono_upstream.py`，确认定期任务有效，新增、撤销、变更公告均触发复核。

### TC-RDA-17 升级 flate2 后回放分片压缩消息

1. 在仓库根目录构建当前 CLI。使用临时数据目录执行 `BIFROST_BIN=target/debug/bifrost bash e2e-tests/tests/test_replay_websocket_frames.sh`。
2. 检查 `/ws/deflate_frag` 用例。上游通过两个帧发送去掉同步刷新尾部的消息，接收帧预览和完整载荷中都应出现 `hello-deflate-frag`。仅连接成功不算通过。
3. 确认脚本汇总为 `PASSED=10 FAILED=0`，同时覆盖普通帧、WSS、控制帧、超长载荷及子协议协商。

### TC-RDA-18 Windows 空请求和远程执行拒绝响应

1. 在 Windows 11 隔离目录放入当前代码构建的 bifrost-core、bifrost-cli、bifrost-admin 三个库测试程序及所需运行库。运行 core 的 `admin_http::tests::direct_requests_preserve_verbs_bodies_and_error_diagnostics`，通过真实 TCP 请求核对无正文 POST、PUT、PATCH 均发送零长度且没有分块传输头。
2. 在 Windows 11 连续运行 20 轮 CLI 的 `test_toggle_single_rule_calls_admin_api_for_disable_then_enable`、`tray_mock_waits_for_complete_headers_after_an_empty_probe` 和 Admin 的 `broker_client_streams_chunked_stdin_stdout_and_terminal_frames`。每轮均应按顺序收到禁用 alpha、启用 beta 两个 PUT，空探测不消耗响应，分块输入和输出完整，拒绝请求时收到 `rejected`，无连接重置。
3. 测试结束后删除本次创建的隔离目录。

### TC-RDA-19 Rust 1.101 和跨平台依赖

1. 用 `rustc -V` 核实构建版本为 1.101.0。构建调试 CLI，在仓库根执行 `SKIP_BUILD=true BIFROST_BIN="$PWD/target/debug/bifrost" bash e2e-tests/tests/test_im_manager_schedules_e2e.sh`。验证本地模拟服务上的上海工作日任务可预览、创建、立即执行和删除，脚本必须实际执行并成功退出。
2. 运行 `cargo test --locked -p bifrost-admin --lib im_gateway::scheduler`，核对五、六、七字段、周日编号、日期与星期交集、夏令时前跳与回拨的预览和调度一致性。
3. 在 Windows 隔离目录运行 `cargo test --manifest-path vendor/sysproxy/Cargo.toml --lib` 和 `cargo test --locked --manifest-path vendor/bifrost-chrono/Cargo.toml --features serde --lib --test bifrost` 或同一源码交叉编译的测试程序。断言临时注册表键的开关、地址、Unicode 例外、缺省值和非法地址按预期读写，退出后无临时键。对照系统时区转换结果。不要写入真实 Internet Settings。
4. 在宿主与 macOS、Ubuntu、Windows 三台来宾使用隔离数据目录和动态端口启动 CLI，禁用系统代理。通过本地回显服务核对 HTTP、HTTPS CONNECT、SOCKS5、流量查询、规则启停和正常停止。清理本次创建的目录，保留已有系统服务及 VPN。

## 清理步骤

TC-RDA-17 的脚本退出时会停止代理和模拟服务，并清理自行创建的数据目录。`/tmp/bifrost-root-audit.json` 与 `/tmp/bifrost-desktop-audit.json` 可在验证完成后删除。若本地执行过程中产生 Cargo 编译缓存，可保留在标准 `target/` 目录中。
