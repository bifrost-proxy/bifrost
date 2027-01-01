# Rust Dependency Audit CI

## 背景

Rust workspace 里 crate 数量长期上涨，很容易出现两类隐蔽膨胀：

- **未使用的直接依赖**：`[dependencies]`/`[dev-dependencies]` 声明了但源码里没人真正 `use`，`cargo check` 不会报警，长年不清理会拖慢编译、放大 Dependabot/`cargo audit` 攻击面。
- **重复版本**：多个上游 crate 各自锁在不同 minor version 上（`rand 0.8` / `0.9` / `0.10`、`glib 0.18/0.20`），锁文件里同时存在多份，编译时间和二进制体积一起放大。

同时，GitHub Security 面板会持续下发 Dependabot Rust `security` 与 `quality` 告警。历史修复通常靠一次性手工升级，缺少每 PR 都跑一次的 CI gate；一旦上游放出新的漏洞或 unmaintained 通告，只能等下一个人手动巡检。

本方案把三件事统一到一条 CI job：
1. `cargo-udeps` 基于真实编译图检查未使用直接依赖。
2. `cargo-deny bans` 持续把重复版本作为 warning 曝光（第一版不强制 fail，避免大批传递依赖被强行拉齐引发运行时行为变化）。
3. 通过 `human_tests/rust-dependency-audit-ci.md` 记录 Dependabot 修复的历次审计，把“暂时无法安全关闭”的项也留痕。

## 用户目标验证清单

### 必须实现

- 提供统一入口脚本 `scripts/ci/rust-dependency-audit.sh`，本地和 CI 用同一份逻辑。
- 脚本必须显式检查 `cargo`、`cargo-deny`、`cargo-udeps`、`rustup` 与 nightly toolchain；缺任何一个立刻报错并给 hint。
- `cargo-deny bans` 使用 `deny.toml` 的 `all-features = true` graph；`multiple-versions = "warn"` 保持可见但不 fail。
- `cargo-udeps` 使用 nightly toolchain + `--workspace --all-targets --all-features --locked`，并设置 `SKIP_FRONTEND_BUILD=1` 跳过前端构建。
- GitHub Actions `.github/workflows/ci.yml` 新增独立 `dependency-audit` job，装固定版本的 `cargo-deny 0.19.6` 与 `cargo-udeps 0.1.61` 后调用脚本。
- `scripts/ci/local-ci.sh` 复用同一脚本，暴露 `--skip-deps-audit` 供本地快速通道。
- 每一轮 Dependabot 修复的成功/未能安全关闭项都要在设计文档和 `human_tests/rust-dependency-audit-ci.md` 中留痕。

### 必须不破坏

- workspace `cargo test --workspace --all-features`、`cargo clippy` 现有语义不变。
- CI 其他 job（fmt、clippy、test、e2e、coverage）继续独立运行；`dependency-audit` 失败不阻塞其他 job 的可见度。
- Tauri 桌面锁文件 (`desktop/src-tauri/Cargo.lock`) 与根锁文件分别审计，不合并。

### 必须真实验证

- 本地 `bash scripts/ci/rust-dependency-audit.sh` 全流程通过。
- 裁剪 `PATH` 后重跑，工具缺失路径必须报出显式错误。
- `bash scripts/ci/local-ci.sh --skip-e2e --skip-deps-audit` 能真正跳过审计并 `SKIP` 打点。
- 根与 desktop 双 lock 的 `cargo audit --no-fetch` 输出 `vulnerabilities=0`（在有 advisory DB 缓存的机器上）。

## 产品语义

### 三种审计的语义边界

| 工具 | 意图 | 失败策略 |
|---|---|---|
| `cargo-udeps` | 未使用直接依赖 | fail |
| `cargo-deny bans` | 重复版本 / 通配符版本 | warn |
| `cargo audit`（人工/Dependabot） | RustSec advisories | 人工每期收敛，记录在 human_tests |

### 脚本失败即 CI 失败

`rust-dependency-audit.sh` 使用 `set -euo pipefail`：任何依赖工具缺失、`cargo deny check bans` non-zero、`cargo udeps` 检出未使用直接依赖，都会退出非零。CI 侧 job 直接 fail。

### 本地开发豁免

工具链不齐（例如没装 nightly、没装 `cargo-udeps`）的开发机可以显式 `--skip-deps-audit`，仍能跑其他 static/e2e 步骤。这条豁免只对本地生效，CI 里无对应开关。

## 技术细节

### `scripts/ci/rust-dependency-audit.sh`

关键结构（`crates/../scripts/ci/rust-dependency-audit.sh:1`）：

```bash
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.."
require_command cargo
require_command cargo-deny
require_command cargo-udeps
require_command rustup
rustup toolchain list | grep -q '^nightly' || {
  echo "error: rust nightly toolchain is required for cargo-udeps" >&2
  echo "hint: rustup toolchain install nightly --profile minimal" >&2
  exit 1
}
cargo deny check bans --hide-inclusion-graph
nightly_rustc="$(rustup which --toolchain nightly rustc)"
RUSTUP_TOOLCHAIN=nightly \
  RUSTC="$nightly_rustc" \
  SKIP_FRONTEND_BUILD=1 \
  cargo udeps --workspace --all-targets --all-features --locked
```

要点：
- 显式解析 `rustup which --toolchain nightly rustc`，避免 `rustup` shim 在 CI 上因缓存 miss 触发额外网络下载。
- `SKIP_FRONTEND_BUILD=1` 是 workspace build.rs 已经识别的开关，跳过 web 前端构建以缩短 udeps 时间。

### `deny.toml`

```toml
[graph]
all-features = true

[bans]
multiple-versions = "warn"
wildcards = "allow"
highlight = "all"
```

- `all-features=true` 让 bans 检查覆盖真实特性组合（默认只算 default features 会漏 admin/desktop 场景）。
- `multiple-versions="warn"` 保留信号但不强制统一。真的要收敛某一路（例如 `rand 0.9`）时，可以在具体 crate 侧独立升级并让 warning 消失。

### GitHub Actions job

[`dependency-audit`](../.github/workflows/ci.yml) 与 Clippy、单元测试并行。审计使用固定版本的 cargo-deny、cargo-udeps 和独立的 nightly 工具链，实际版本以工作流为准。

- 审计任务设置 `CARGO_UDEPS_JOBS=1` 和 `CARGO_PROFILE_DEV_DEBUG=0`，避免同时编译大型 crate 的库和测试目标，降低峰值内存。此设置不改变其他构建任务或本地默认值。
- 依赖相关变更仍执行完整的 `cargo udeps --workspace --all-targets --all-features --locked` 和 `cargo deny check bans`。无依赖相关变更时沿用工作流的路径分类。

### `scripts/ci/local-ci.sh` 集成

`local-ci.sh` 命令行接受 `--skip-deps-audit`；`run_step "Rust dependency audit" bash scripts/ci/rust-dependency-audit.sh` 与 fmt/clippy/test 相同的 `register_result` 机制打点，SKIP 分支也会显式记录。

## CLI / Web / Admin API 边界

依赖审计模块不引入运行时代码，因此不新增：
- CLI 子命令
- Admin API endpoint
- Web UI 面板

它只影响 CI 报告与本地 `local-ci.sh` 的输出章节。

## Sync 边界

依赖审计与 Bifrost sync 协议无关。

## Phase 拆分

- **Phase 1**：新增 `rust-dependency-audit.sh`、`deny.toml`、CI job；本地/CI 双通道跑通。
- **Phase 2**：清理已确认低风险的未使用直接依赖（`tokio-test`、`env_logger`、`is-terminal`、`async-compression`、`bifrost-core in bifrost-power`）。
- **Phase 3**：整期性 Dependabot 修复（2026-06-17、2026-06-19 已完成）；每期在 human_tests 中新增章节。
- **Phase 4**：把无法安全关闭的项（`glib`、`rand 0.7.3`、`unic-*`、`fxhash`、`paste`、`proc-macro-error2`）作为“上游追踪”条目，等待上游迁移或单独设计专项。

## 测试方案

### 单元测试

无 Rust 运行时代码；通过 workspace 聚合命令覆盖：

- `cargo test --workspace --all-features`
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`

### 脚本级验证

- `bash -n scripts/ci/rust-dependency-audit.sh`
- `bash -n scripts/ci/local-ci.sh`
- `bash scripts/ci/rust-dependency-audit.sh`
- `bash scripts/ci/local-ci.sh --skip-e2e`
- `bash scripts/ci/local-ci.sh --skip-e2e --skip-deps-audit`

### 真实场景测试 human_tests

`human_tests/rust-dependency-audit-ci.md` 覆盖：

- TC-RDA-01：无参直接执行脚本，观察 `cargo-deny` warn 与 `cargo-udeps` OK。
- TC-RDA-02：`local-ci.sh --skip-e2e` 全流程通过并含 audit 步骤。
- TC-RDA-03：`local-ci.sh --skip-e2e --skip-deps-audit` 打点 SKIP。
- TC-RDA-04：`PATH=` 裁剪掉 `cargo-udeps` 后重跑，脚本立即失败且提示明确。
- TC-RDA-05：Dependabot 复核章节记录每期 open alerts 的处置结果与剩余上游路径。

### CI 侧真实执行

- `.github/workflows/ci.yml` PR 触发即执行 `dependency-audit` job。
- 失败输出必须包含 `cargo deny` 的重复版本表和 `cargo udeps` 的未使用依赖行。

## Dependabot 修复留痕

历史修复在 human_tests 里以日期分节维护，本设计文档保留“方法与门槛”，具体 CVE/RUSTSEC ID 走 human_tests：

- 2026-06-17：`hickory-proto` DoS、`rustls-webpki` CRL/URI/wildcard、`rand` unsound、`lru` unsound、`serial` unmaintained、`rustls-pemfile` unmaintained、`bincode` unmaintained（Traffic DB detail blob 改 postcard）。
- 2026-06-19：`jsonwebtoken` 升级到 10.4 + `aws_lc_rs` provider、`tar 0.4.46`、`openssl 0.10.80`、`tauri 2.11.1+`、desktop `rand 0.7.3` 通过 Tauri 升级消除。
- 未能安全关闭：`glib 0.18.5`（GTK/Tauri Linux stack）、`fxhash 0.2.1`（`bm25`）、`paste 1.0.15`（ASR/tokenizers/netstat2）、`proc-macro-error2 2.0.1`（`local-ip-address`）、桌面 `rand 0.7.3`（`tauri-utils/phf_codegen 0.8`）、桌面 `unic-*`（Tauri Linux stack）。

### 2027-01-01 双锁文件升级

- 根工作区与桌面端分别定向更新网络、JSON、证书根和撤回版本。根工作区同步升级 Zstd 组件，桌面端通过单实例插件更新 D-Bus 依赖。复核步骤见 [TC-RDA-14](../human_tests/rust-dependency-audit-ci.md)。
- Admin 继承工作区的 `rusqlite 0.41.1`，保留 `bundled` 和 `backup`。启用 `fallible_uint` 以保留 IM 等模块的 `u64` 读写和越界错误。内置 SQLite 由 `libsqlite3-sys 0.39.1` 提供。两份锁文件统一到 `lru 0.18.5`。
- Tauri 2.12.7 与 CLI 托盘均解析到 Tao 0.37.3。单独升级 CLI 到 Tao 0.38 会与旧版菜单库引入的 GTK 0.18 产生原生链接冲突。该阶段依赖 [glib 回移补丁](https://github.com/bifrost-proxy/bifrost/blob/9248fe80e/vendor/glib/BIFROST.md)，下文记录移除过程。
- 本轮未新增审计忽略项。依赖维护边界和复核步骤见下节与 [TC-RDA-15](../human_tests/rust-dependency-audit-ci.md#tc-rda-15-自维护依赖与兼容性)。

### 停止维护的依赖

- 九个 crate 直接使用时间处理，涉及 UTC、本地时钟、跨平台转换、日期运算、格式化和 Serde 历史数据。保留同一套类型，统一指向私有包 [bifrost-chrono](../vendor/bifrost-chrono/BIFROST.md)。由项目负责回移和测试。独立测试锁文件不参与产品构建，Linux CI 单独运行该库测试。注册表扫描不能替代对上游公告的跟踪。
- IM 定时任务从 chrono-tz 迁到 cron 0.18 和 Jiff，预览与执行共享计算逻辑。Jiff 内置 IANA 数据，更新依赖时需一起复核 jiff-tzdb，验证夏令时重复与缺失的本地时间。
- Agent 和 Skills 仅需读写 SKILL.md 元数据。在 skills 内共用分隔符和正文保留逻辑。使用 serde-saphyr 处理 YAML 引号、嵌套、多行字段与序列化，移除 serde_yaml 和 unsafe-libyaml。
- macOS 系统代理只需按来源地址查接口。复用 getifaddrs 移除 interfaces 和 pin-utils 依赖链。升级 fontdue，统一到一份 ttf-parser 0.25.1。
- 该阶段根锁文件仍提示 paste（Linux netstat2 网络统计）、proc-macro-error（GTK3 宏）和 ttf-parser（字体栈）。桌面锁文件仍提示 proc-macro-error、zbus_names、zvariant、zvariant_derive（Linux 单实例插件的 D-Bus 栈）和 chrono（serde_with 可选功能，当前所有目标平台均未启用）。后续跟随上游升级，保留告警。

### 2027-01-01 全量升级与回归

- 同步升级 CLI 的 Tao 0.38、Muda 0.22、tray-icon 0.29 和桌面端 Tauri 2.13。两个锁文件均解析到注册表 glib 0.22，已删除 0.18 补丁和旧 GTK 宏链。桌面构建工具 cargo-platform 0.3.5 要求 Rust 1.97，当时保留支持 Rust 1.95 的 0.3.3。
- reqwest 0.13 的远端、下载和出站客户端显式使用 Mozilla 根证书，按原有策略加载系统根和额外 CA。Admin 的阻塞请求通过 [统一适配层](../crates/bifrost-core/src/admin_http.rs) 使用 ureq 3，绕过环境代理，保留非成功状态和错误正文。没有正文的 POST、PUT 和 PATCH 显式发送 `Content-Length: 0`，避免对端提前关闭时仍在写入分块结束标记。etcd 独立使用指定 CA 和客户端证书，禁止重定向和连接复用。
- rustls 统一使用显式加密提供程序，默认选择 AWS-LC。保留嵌入方已安装的默认实现。同步升级 HTTP、WebSocket、DNS、QUIC、SQLite、JWT、加密库、平台进程和文件监听依赖。验证见 [TC-RDA-16](../human_tests/rust-dependency-audit-ci.md#tc-rda-16-全量升级和私有包上游复核)。
- 根锁文件的停维护告警剩两种。Linux 网络进程归属由 netstat2 经 netlink-packet-utils 使用 paste。托盘字体 fontdue 和管理端 ab_glyph 经两条路径使用 ttf-parser。桌面端的单实例插件仍要求 zbus 5，间接引入 zbus_names、zvariant、zvariant_derive。保留当前能力和审计输出，后续优先更新这些直接依赖，避免接管整个字体解析器、网络统计库或 D-Bus 栈。

### 2027-01-02 Rust 1.101.0 和间接依赖复核

以 `08a95ccea` 为基线，[逐项复核表](rust-dependency-review-2027-01-02.csv)覆盖此前 205 条包名与版本组合，另列 5 条 RustSec 停维护告警。对根目录、桌面和私有时间库分别运行 `cargo metadata --locked --all-features --format-version 1`，合并所有平台的解析结果，按父包、依赖类型和目标条件回查版本要求。以 crates.io 未撤回的最高稳定版对照每条引用，用 Cargo 的 semver 规则验证。表中路径仅举一条，父包约束列保留多条引用。锁文件覆盖可选功能和非当前平台，不能由此推断某个发布包实际包含的依赖。

- 三份锁共 952 个注册表包名与版本组合。154 个由仓库内包直接引用的组合均已对齐稳定版。移除 `crates/bifrost-core` 下已失效的独立旧锁，该成员解析到根工作区。
- 原清单中升级 cron、cc、find-msvc-tools 和 cargo-platform，删除 windows-bindgen。sysproxy 直接使用 thiserror 2、winreg 0.56 和 windows-sys 0.101。私有时间库改用同版 windows-sys。第三方仍要求旧版 thiserror、winreg 和 windows-link，表中单列其余引用。
- 199 条较旧的间接依赖均存在拒绝最新版的父包，其中 7 条有等号约束。crypto-common、cfg-expr 和 wasm-bindgen-test 分别固定 generic-array 0.14.7、target-lexicon 0.13.5、minicov 0.3.8。route_manager 另要求 netlink-packet-route 1.0.0-rc3，保留预发布版。三个工作区的 `cargo update --dry-run -v` 均无兼容更新。
- 前述 5 条停维护告警仍来自平台必需依赖。netstat2 的 Linux/Android netlink、fontdue 和 owned_ttf_parser 的字体解析、单实例插件的 Linux zbus 都没有可独立关闭这些引用的功能开关。保留进程识别、字体显示和单实例行为，不用全局补丁强改第三方版本。
- mise 和 CI Clippy 采用 Rust 1.101.0。cargo-udeps 单独使用 CI 指定的 nightly。cron 0.20 显式配置星期编号、日期与星期同时匹配、可选年份、跳过缺失时刻和两次触发重复时刻。五字段的周日 0 或 7 先转换到六字段的 1，保留已保存任务的触发语义。旧版允许六字段任务在列表、范围、步长的操作符旁有一个空白分隔，例如 `0 1, 15 9 * * *`。在原有七段输入上限内先合并这一处，再交给解析器验证。

## Review / Fix / Test 闭环

### 第 1 轮

- 复核 diff：`scripts/ci/rust-dependency-audit.sh`、`scripts/ci/local-ci.sh`、`.github/workflows/ci.yml`、`deny.toml`、`Cargo.toml` / `Cargo.lock`、`human_tests/rust-dependency-audit-ci.md`。
- 执行 `bash scripts/ci/rust-dependency-audit.sh`、`bash scripts/ci/local-ci.sh --skip-e2e`。
- 检查 GitHub Actions log 中 `dependency-audit` 是否输出 bans warning 和 udeps clean。

### 第 2 轮

- 复核 target-specific dependency 修改（`netstat2` 非 macOS、`sha1` Windows）没有影响其他平台。
- 复跑 `cargo audit` 根与 desktop lockfile：均需 `vulnerabilities=0`。
- 确认 CI 上 `dependency-audit` 缓存命中率，如果每次都重装工具则调整 `rust-cache` key。

## 风险与决策

- **不强制统一重复版本**：短期收益低、回归风险高；用 warn 维持可见度，等上游主要 crate 升级窗口再单独处置。
- **定期审计**。PR 继续执行 cargo-deny 和 cargo-udeps。[每周独立任务](../.github/workflows/rust-dependency-review.yml) 对三份锁文件执行 cargo audit，并核对 chrono 上游版本、撤回状态、归档校验值和 RustSec 公告变化。任务失败时先复核受影响代码与回移需求，再更新基准，不自动接受变化。
- **`cargo-udeps` 需要 nightly**：nightly 频繁变化，选择安装固定 `cargo-udeps 0.1.61` 而不是 `cargo install cargo-udeps --git`；上游发新版本时再统一升级。
- **本地不跑 `make coverage`**：遵循 workspace no-local-coverage 规则，coverage 门禁交给远端 CI。
