# Upgrade TLS Trust 真实场景测试

## 功能模块说明

验证外部 HTTPS 请求使用对应的信任配置，以及 `bifrost upgrade` 的手动/脚本安装模式会在替换前校验发布归档。归档传输和升级授权是两个边界：镜像连接可使用受控的 CA 设置；正式升级的 SHA-256 清单只能从官方 GitHub 发布通过严格 HTTPS 取得，不使用镜像、私有 CA 或 unsafe SSL 设置。

## 前置条件

- 在仓库根目录执行。
- 在隔离的 Unix 测试环境安装 `openssl`、`python3`、`tar`、`curl` 和 Cargo/Rust，允许绑定临时环回端口。
- TC-UTT-01–03 只测试下载与摘要校验组件，不安装程序。
- TC-UTT-09–11 使用编译时仅存在于 Rust 测试二进制的清单输入和环回下载源，执行与正式二进制同一套 CLI 参数解析、`upgrade` 命令分发与安装逻辑。只使用临时数据目录、旧 CLI 测试替身和自己生成的正常归档，不下载或安装线上构件，不修改任何真实安装路径或证书信任设置。

## 测试用例列表

### TC-UTT-01：归档下载组件默认不信任私有 CA 镜像

操作步骤：

1. 执行 `bash e2e-tests/tests/test_upgrade_tls_trust_e2e.sh`。
2. 脚本生成私有 CA、环回 HTTPS 镜像、只含文本的归档，以及单独存放的测试摘要清单。
3. 查看 `mirrored_release_archive_transport_with_independent_trust_fixture` 的第一项断言。

预期结果：

- 未配置该 CA 时，归档下载组件返回证书验证错误；断言通过时小测试整体 0 退出。
- 没有调用 CLI `upgrade`，没有替换任何二进制。

### TC-UTT-02：显式 `BIFROST_GITHUB_CA_BUNDLE` 仅允许归档传输

操作步骤：

1. 继续执行 `bash e2e-tests/tests/test_upgrade_tls_trust_e2e.sh`。
2. 查看设置测试 CA 后的归档下载、独立摘要比对及压缩包读取断言。

预期结果：

- 下载成功，下载内容必须匹配单独提供的 SHA-256，归档可读。
- 这不是 `Upgrade completed successfully`，不证明正式官方清单客户端接受私有 CA。

### TC-UTT-03：`BIFROST_UPGRADE_UNSAFE_SSL=1` 只影响受控归档传输

操作步骤：

1. 继续执行 `bash e2e-tests/tests/test_upgrade_tls_trust_e2e.sh`。
2. 查看仅在测试进程中设置 `BIFROST_UPGRADE_UNSAFE_SSL=1` 后的下载和摘要比对断言。

预期结果：

- 归档可下载且仍必须匹配与 TC-UTT-02 相同的独立摘要。
- 不需要 `BIFROST_REMOTE_UNSAFE_SSL`；不会因此跳过归档完整性检查，正式官方清单客户端也不接受该开关。

### TC-UTT-04：使用说明包含 scoped/global CA 与 unsafe 排障入口

操作步骤：

1. 执行：
   ```bash
   rg -n "BIFROST_GITHUB_CA_BUNDLE|BIFROST_UPGRADE_CA_BUNDLE|BIFROST_CA_BUNDLE|BIFROST_UNSAFE_SSL|BIFROST_REMOTE_UNSAFE_SSL" README.md SKILL.md skill_remote.md design/upgrade-tls-trust.md
   ```

预期结果：

- README、SKILL、skill_remote 和 design 文档均能检索到 TLS trust 相关环境变量。
- 说明文字明确优先使用系统 CA/CA bundle，unsafe 仅作为受控环境最终兜底。

### TC-UTT-05：外部 HTTPS 调用点使用统一 trust builder

操作步骤：

1. 执行：
   ```bash
   rg -n "github_blocking_reqwest_client_builder|github_reqwest_client_builder|outbound_reqwest_client_builder|outbound_blocking_reqwest_client_builder" \
     crates/bifrost-cli/src/commands/install_skill.rs \
     crates/bifrost-sync/src/client.rs \
     crates/agent/src/client.rs \
     crates/agent/src/mcp/oauth.rs \
     crates/agent/src/mcp/mod.rs \
     crates/bifrost-admin/src/handlers/asr.rs \
     crates/bifrost-admin/src/handlers/asr_jobs/diarization.rs \
     crates/bifrost-admin/src/handlers/voice/wake.rs \
     crates/bifrost-admin/src/handlers/im_gateway \
     crates/bifrost-admin/src/im_gateway \
     crates/bifrost-script/src \
     crates/bifrost-core/src/rule/value_source.rs
   ```

预期结果：

- `install_skill.rs` 使用 GitHub scoped builder。
- Sync、AI provider、MCP OAuth、ASR/voice/IM/script/rule value 等外部 HTTPS 调用点使用 outbound builder。

### TC-UTT-06：安装脚本桥接 Bifrost CA/unsafe 环境变量到下载工具

操作步骤：

1. 执行：
   ```bash
   bash -n install-binary.sh
   rg -n "select_ca_bundle_file|select_ca_bundle_dir|unsafe_ssl_enabled|--cacert|--ca-certificate|--ca-directory|--capath|--insecure|--no-check-certificate|--check-certificate=false" install-binary.sh
   ```

预期结果：

- `install-binary.sh` shell 语法检查通过。
- `curl`、`wget`、`aria2c` 下载/probe/API/redirect 路径能看到 CA/unsafe 参数桥接。

### TC-UTT-07：规则 URL 字面量在异步代理路径中不可达时安全 fallback

操作步骤：

1. 执行：
   ```bash
   cargo test -p bifrost-core rule::value_source::tests::test_remote_url_fallback_inside_tokio_runtime_does_not_panic -- --nocapture
   cargo test -p bifrost-e2e tests::request_modification::tests::test_combined -- --nocapture
   ```
2. 观察 `referer://https://combined.test.com` 这类 URL 字面量规则在代理异步请求路径中的解析结果。

预期结果：

- 两个测试均 0 退出。
- 不出现 `Cannot drop a runtime in a context where blocking is not allowed` panic。
- 远程 URL 拉取不可达时按既有语义 fallback 为原始 URL 字面量。

### TC-UTT-08：安装脚本无 CA 环境变量时不触发 `set -u` 空数组错误

操作步骤：

1. 执行：
   ```bash
   bash e2e-tests/tests/test_install_binary_adaptive_download.sh
   bash -n install-binary.sh
   ```
2. 观察 `visible curl progress`、`quiet race candidate progress` 等未配置 CA bundle 的 install-binary 测试路径。

预期结果：

- 两个命令均 0 退出。
- 不出现 `curl_ca_args[@]: unbound variable`、`wget_ca_args[@]: unbound variable` 或 `aria2_ca_args[@]: unbound variable`。
- 证明 GitHub mirror probe、latest redirect、API 和下载工具参数桥接在无自定义 CA 时仍兼容 macOS bash 3.2 / `set -u`。

### TC-UTT-09：清单不可得时升级命令停止，不访问归档源

操作步骤：运行：

```bash
cargo test --locked -p bifrost-cli --bin bifrost cli_upgrade_checksum_acceptance::missing_manifest -- --nocapture
```

预期结果：测试子进程调用同一个 CLI `upgrade -y` 命令入口。独立清单读取失败时，命令非 0 退出，提示无法取得校验清单；环回下载端没有收到请求，临时已安装 CLI 的原始内容和备份状态不变。测试不尝试替代正式 GitHub 的信任锚。

### TC-UTT-10：摘要匹配时升级命令替换临时已安装 CLI

操作步骤：运行：

```bash
cargo test --locked -p bifrost-cli --bin bifrost cli_upgrade_checksum_acceptance::matching_archive -- --nocapture
```

预期结果：独立测试清单给出精确版本、目标平台和归档名的 SHA-256。当环回源返回匹配的正常归档时，`upgrade -y` 子进程 0 退出，输出 `Upgrade completed successfully`。临时目标字节等于归档内生成的 CLI 测试替身，`--version` 返回目标版本，安装成功后无遗留备份。

### TC-UTT-11：摘要不匹配时升级命令保留临时已安装 CLI

操作步骤：运行：

```bash
cargo test --locked -p bifrost-cli --bin bifrost cli_upgrade_checksum_acceptance::nonmatching_archive -- --nocapture
```

预期结果：唯一归档源返回另一份正常的本地测试归档，不符合独立清单的预期摘要。`upgrade -y` 子进程非 0 退出，报告 `SHA-256 mismatch`，未进入解包或成功安装；临时已安装 CLI 内容及 `--version` 保持原样，没有产生备份。

### TC-UTT-12：用真实 CLI 连升两次，校验清单失败后原命令可恢复

执行 [CLI Upgrade Chain](../.github/workflows/cli-upgrade-chain.yml) 中的 Linux 真实升级任务。它下载并独立核对历史正式包，使用仅在隔离构建中改版本号的 PR 二进制作为中间版本，不发布测试版本。

1. 在临时安装目录用真实 v0.0.203 的显式本地归档入口安装候选 v0.0.204；核对已安装文件字节、版本及其命令入口。
2. 让刚装上的 v0.0.204 执行网络升级。测试只在这个进程内让 GitHub 域名解析失败，并验证镜像仍可达。应在下载归档前非零退出，安装文件和旧版本仍可用。
3. 恢复解析后执行同一升级命令。必须通过正常官方 HTTPS 取清单、在镜像下载 v0.0.205、安装并运行正确版本，安装字节与官方包一致，临时数据不丢失。不允许关闭 TLS 验证或使用 Apple Developer 证书、公证或签名账号。

4. 在仍不能直连 GitHub 的情况下给 CLI 设置 HTTPS_PROXY 指向透明 CONNECT 转发代理，再执行相同网络升级。代理只建立隧道，不替换 TLS 证书。必须观察到官方主机 CONNECT，且安装文件与正式发布包一致。

该用例的网络路径需要可直连 GitHub 的 Linux x86_64 GNU runner。仅证明指定真实二进制和历史资产间的连续升级，不替代 macOS/Windows 原生升级、未来正式发布制品或长期只可通过代理访问 GitHub 的验收。

## 清理步骤

- `test_upgrade_tls_trust_e2e.sh` 通过 `trap` 自动停止本地 HTTPS mirror 并删除临时目录。
- TC-UTT-09–11 的测试进程使用临时目录和环回监听，退出后自动清理。
- 无需清理系统代理或真实 Bifrost 数据目录。

## 执行记录

2026-07 的记录对应旧版脚本；当前 TC-UTT-01–03 不执行 CLI 安装，由 TC-UTT-09–11 单独验证命令行为。

| 日期 | 用例 | 结果 | 证据 |
| --- | --- | --- | --- |
| 2026-12-04 | TC-UTT-01 / TC-UTT-02 / TC-UTT-03 | 通过 | 云端 Linux 使用 `test_upgrade_tls_trust_e2e.sh` 的环回夹具和已编译的 Rust CLI 测试二进制，独立私有 CA 传输测试 1/1 通过；默认拒绝证书，显式测试 CA 或 transport-only unsafe 配置下可下载且均通过独立摘要校验；未安装归档内容。 |
| 2026-12-04 | TC-UTT-09 / TC-UTT-10 / TC-UTT-11 | 通过 | 云端 Linux、Rust 1.95，执行三个 CLI 命令场景，3/3 通过：无清单不访问归档源；匹配归档替换临时 CLI 并核对版本；另一正常归档摘要不匹配，禁止解包且原 CLI 的内容与版本均不变。正式 GitHub 清单网络请求未参与。 |
| 2026-07-18 | TC-UTT-01 / TC-UTT-02 / TC-UTT-03 | 通过 | 执行 `BIFROST_BIN=target/release/bifrost bash e2e-tests/tests/test_upgrade_tls_trust_e2e.sh`。私有 CA mirror 在随机端口 `50699` 启动；归档内 CLI 的 `--version` 精确报告目标 `99.99.99-test`。无 CA 路径因证书信任失败，`BIFROST_GITHUB_CA_BUNDLE` 与 `BIFROST_UPGRADE_UNSAFE_SSL=1` 均下载 tar.gz、完成安装并通过目标版本强校验；最终 `Passed: 3`、`Failed: 0`。 |
| 2026-07-02 | TC-UTT-01 / TC-UTT-02 / TC-UTT-03 | 通过 | 执行 `bash e2e-tests/tests/test_upgrade_tls_trust_e2e.sh`。脚本构建当前 release binary，生成私有 CA HTTPS mirror `https://127.0.0.1:64244`，未配置 CA 的 upgrade 下载因证书信任失败；设置 `BIFROST_GITHUB_CA_BUNDLE=<ca.pem>` 后 upgrade 成功；设置 `BIFROST_UPGRADE_UNSAFE_SSL=1` 后 upgrade 成功。最终输出 `Passed: 3`、`Failed: 0`。 |
| 2026-07-02 | TC-UTT-04 | 通过 | 执行 `rg -n "BIFROST_GITHUB_CA_BUNDLE\|BIFROST_UPGRADE_CA_BUNDLE\|BIFROST_CA_BUNDLE\|BIFROST_UNSAFE_SSL\|BIFROST_REMOTE_UNSAFE_SSL" README.md SKILL.md skill_remote.md design/upgrade-tls-trust.md`，README、SKILL、skill_remote 与 design 文档均包含 scoped/global CA 与 unsafe 说明。 |
| 2026-07-02 | TC-UTT-05 | 通过 | 执行外部 HTTPS 调用点 builder 扫描，`install_skill.rs` 命中 GitHub builder，Sync、AI provider、MCP OAuth、ASR/voice/IM/script/rule value 等路径命中 outbound builder。 |
| 2026-07-02 | TC-UTT-06 | 通过 | 执行 `bash -n install-binary.sh` 与 CA/unsafe 参数扫描，脚本语法通过，curl/wget/aria2c/axel 相关下载/probe/API/redirect 路径包含 CA/unsafe 桥接参数。 |
| 2026-07-02 | TC-UTT-07 | 通过 | 执行 `cargo test -p bifrost-core rule::value_source::tests::test_remote_url_fallback_inside_tokio_runtime_does_not_panic -- --nocapture` 与 `cargo test -p bifrost-e2e tests::request_modification::tests::test_combined -- --nocapture`，均通过；验证 URL 字面量规则在 async 代理路径中不会因 reqwest blocking runtime drop panic。 |
| 2026-07-02 | TC-UTT-08 | 通过 | 远端 CI run `28563744504` 首次暴露 `install-binary.sh: line 584: curl_ca_args[@]: unbound variable` 后，修复 optional CA 参数空数组展开；本地执行 `bash e2e-tests/tests/test_install_binary_adaptive_download.sh` 输出 `Passed: 11`，并执行 `bash -n install-binary.sh` 通过。 |
