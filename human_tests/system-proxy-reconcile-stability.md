# 系统代理 Reconcile 稳定性真实场景测试

## 功能模块说明

验证已收敛系统代理不会在每个检查周期重复执行接管或重写 manager 附着信息。首次获取、接管或恢复完成后，协调器仍按周期对当前 generation 的所有受管字段执行真实 OS 读回；检查本身不写 OS 配置、不迁移 journal、不改变恢复快照。focused macOS E2E 同时验证一次状态转换、持续只读检查、真实 ownership 与逐服务快照恢复。

## 前置条件

- 仅限已授权、可回滚且隔离的临时 macOS 环境；禁止在个人机器、自托管共享机或依赖系统代理的管理链路上执行。原生脚本仅在受保护的 GitHub 托管 runner 入口运行。
- 执行前 `scutil --proxy` 的 HTTP/HTTPS/SOCKS 状态已记录。
- `127.0.0.1:18889` 空闲；正式 9900 服务 PID 已记录。
- 使用 `target/debug/bifrost`、隔离数据目录和脚本内 snapshot/cleanup trap。

## 测试用例列表

### TC-SPRS-01：收敛决策、ownership 和 bypass 单元回归

**操作步骤**：

```bash
cargo test -p bifrost-core system_proxy -- --nocapture
cargo test -p bifrost-admin handlers::proxy::tests -- --nocapture
cargo test -p bifrost-cli system_proxy_reconcile -- --nocapture --test-threads=1
cargo test -p bifrost-core system_proxy::verification -- --nocapture
cargo test -p bifrost-cli repeated_healthy_inspections_verify_without_repeating_acquire_adopt_or_resume -- --nocapture
```

**预期结果**：

- 获取、接管或恢复后，连续健康检查只验证已附着的 generation，不重复调用获取或接管，也不改写 journal 与原始恢复快照。
- generation 替换、manager 脱离或尚未完成的 journal 不能误入已附着的只读路径；恢复和 retarget 完成后，附着信息必须指向实际 generation。
- 只读检查逐字段验证 HTTP、HTTPS 和受管 bypass；即使聚合状态仍指向 Bifrost，其他受管字段或 service 的变化也必须被发现。同 generation 的字段漂移回到逐字段协调，仅 relinquish 被手动修改的字段，不能覆盖它们；其余受管字段仍可 suspend/resume。
- generation 替换、journal 消失或读回失败不能触发字段协调或重新获取代理。
- 读取失败保留 intent 并允许重试；检查期间出现更高 revision 的 disable，仍按 generation 执行清理。
- disable 仍保留外部代理，不把它误判成 Bifrost ownership。

### TC-SPRS-02：macOS 真实系统代理 focused 性能与恢复回归

**操作步骤**：

```bash
BIFROST_BIN=target/debug/bifrost \
PROXY_PORT=18889 \
e2e-tests/tests/test_system_proxy_reconcile_stability.sh
```

**预期结果**：

- 隔离代理成功启用系统代理，Admin API 报告 `managed_by_bifrost=true`。
- 已收敛系统代理跨两个 3 秒 reconcile 周期只出现一次 `system proxy transition verified`。
- 同一窗口至少出现两次 `system proxy ownership verified without transition`；脚本开启协调器 debug 日志，避免停止检查的假收敛。
- 脚本成功或失败退出都恢复执行前系统代理状态。
- 每个 network service 的 disabled server/port 也必须与执行前逐字段一致，不能只验证 `Enabled: No`。

### TC-SPRS-04：disabled dormant endpoint 精确恢复回归

**操作步骤**：

```bash
cargo test -p bifrost-core --all-features \
  macos_networksetup_proxy_parser_preserves_disabled_endpoint
```

随后在 macOS CI 的隔离端口执行 `e2e-tests/tests/test_system_proxy_reconcile_stability.sh`，比较脚本记录的 `macos-proxy-before.tsv` 与 `macos-proxy-after.tsv`。

**预期结果**：

- 解析器在 `Enabled: No` 时仍保留 `Server` 与 `Port`，用于恢复 dormant 配置。
- 原 server/port 为空时，停止隔离代理后不能残留 `127.0.0.1:<PROXY_PORT>`。
- 原 server/port 非空但 disabled 时，恢复后值不变且仍为 disabled。

### TC-SPRS-03：正式服务与 OS 状态不受测试残留影响

**操作步骤**：

```bash
scutil --proxy
lsof -nP -iTCP:9900 -sTCP:LISTEN
lsof -nP -iTCP:18889 -sTCP:LISTEN || true
```

**预期结果**：

- HTTP/HTTPS/SOCKS enable 状态与测试前一致。
- 9900 仍由测试前同一 PID 监听。
- 18889 没有测试进程残留。

### TC-SPRS-05：SystemConfiguration 逐服务读取一致性

**操作**：在受控 runner 执行原生 focused 套件，启动前、激活后、压力暂停后，独立以 `networksetup` 逐服务取值，对照产品一次 SC 快照与 journal 的 ID；定位缺少 Proxies、空 bypass、不同 HTTP/HTTPS、禁用及离线服务。连续 30 次只读检查。加入系统 API 返回额外已启用、有序且协议有效的服务，以及已选服务在持久化后被移出原命令清单的情况。

**断言**：产品可见清单与原命令一致；名称中的权限提示文字不影响正常读取；隐藏服务的不可解析配置不阻断已列出服务的清理。额外服务不是新代理目标，已归属但暂不可见时不误作删除。所有可比服务的启用位、端点、认证标记、bypass 一致；无代理协议不遮蔽之后的服务。检查不写设置、不迁移 journal、不触发授权。测试夹具二进制必须拒绝原生模式。

### TC-SPRS-06：重命名、同名复建、删除和位置切换

**操作**：在隔离测试位置接管两个虚拟服务；重命名原服务、再以旧名另建不同 ID 的服务；切换到共享其中一个服务的位置并暂停，返回后恢复和退出。另测删除已接管服务。

**断言**：按 ID 跟随重命名，不接管同名替换；跨位置缺席保留证据且仍撤回可达字段。只有全局确认删除才放弃该 ID。旧的无 ID 退役记录不能成为新服务的写入基线。再模拟降级形成同名的无 ID 冲突记录，不能因此回到更早的同 ID 过期基线。

### TC-SPRS-07：并发编辑与提交中断

**操作**：使用隔离 VM 的外部调试器在测试进程写前、Commit 之后 Apply 之前、Apply 之后回包之前分别暂停或终止；另在写前更改 HTTP、HTTPS 或 bypass，包含外部写入恰与目标相同的情况。将 PAC/SOCKS 在接管后启用，另测接管后单独给 HTTP 或 HTTPS 添加认证（包括空用户名）以及未知扩展键。

**断言**：写前冲突不提交；结果不明保留全向量 pending，不能自动提权或改走旧命令。相同值只请求 Apply，已变字段逐个放弃；旧 generation 不影响新 generation。认证与未知键不被清空，共享 bypass 不被覆盖，仍归属己方的另一协议可撤回，PAC/SOCKS 不被关闭，清理不遗留可撤回的失效 HTTP(S) 代理。

### TC-SPRS-08：授权、超时、锁和父进程退出

**操作**：分别测原有 root Direct、非 root Direct、已授权的非交互 sudo、GUI 同意和取消。让锁被另一个测试进程占用，或在授权和操作期间让来源进程退出；让 SC 调用阻塞超过调用方截止时间，确认工作线程尚未退出。使用相同隔离数据目录，再发起替代 generation。

**断言**：无新增特权安装或常驻服务。仅已是 root 且持锁的 Direct 使用事务；其他路径在写前选择旧命令。取消后不自行重复授权；绝对截止时间后不启动新写入，锁未释放前新 generation 不越过旧写入，迟到的结果不授予归属、不触发命令回退。写后读回失败、读取时被拒绝权限或服务名包含权限提示文本，都不能自动触发 GUI。没有真实交互会话则 GUI 未验证。

### TC-SPRS-09：睡眠、压力、重启和升级交接

**操作**：在支持休眠及重启的隔离 Mac 上，记录初始配置、intent、lease、helper 和进程身份。让网络在唤醒后暂不可用；运行压力暂停及稳定恢复，再依次执行 restart、测试版本升级和冷启动。检查生命周期 helper 与原 cleanup LaunchDaemon 的行为。

**断言**：readiness 不误删；同一 generation 下高负载暂停恢复保留原基线，接管成功前不清理新运行时；无效 PID、已撤销字段、取消授权不被复用。采集 loopback canary、逐服务及有效代理、进程身份、UI 和清理前后的证据。

**重启专项回归（隔离 macOS）**：先记录有效代理，使用正常二进制原样跑 `test_cli_proxy_environment_e2e.sh` 和 `test_stop_restart_shutdown_marker.sh`。检查 `Restart scheduled` 在旧 daemon 停止前返回，worker 的 exec 与快照记录 PID 相同，替代进程 PID 不同且监听就绪；前后有效代理未改变、无 `performForkChildInitialize` 崩溃。另用明确启用测试 I/O 的专用副本，在关闭 lifecycle helper 后仅对 fixture 持有代理，观察阶段移走临时副本令第二次 exec 失败，核对旧进程已退出、同一代的 HTTP/HTTPS/绕过字段精确恢复且无残留 handoff。第一阶段就不能 exec 时旧实例必须存活。另测延迟启动、同代新 PID / 旧 PID 被重用、更新的同名重启及显式停止标记：拒绝旧 worker 清理或覆盖。专门在第二次 exec 后、发布新 runtime 前替换为同 revision 和 generation 的不同回执；要求不能继承、消费或清理。停止进入升级窗口后模拟 PID 复用、启动时间不明与 30 秒仍未退出，不得对未验证进程发信号、删除标记或报告成功。另以 --force 指向已占用的不同端口，原实例与无关监听均须保留。无标记重启须通过 test_status_runtime_discovery_e2e.sh，拒绝仅凭取整 uptime 向进程发信号。模拟关闭旧系统代理时授权拒绝、读回不明或归属已变，不得消费回执、补写、发布新 runtime 或报告接管成功。fixture 不能替代真实代理写入、GUI、机器重启或升级验收。

#### 已验证旧实例正在退出时的重启交接

在隔离 macOS runner 使用独立数据目录、loopback 测试端口和 `--no-system-proxy` 启动后台 CLI。执行 `bifrost restart`，等待新 PID 的 Admin API 就绪并确认旧 PID 退出；不得只依赖命令返回“已调度”。可使用 `e2e-tests/tests/test_stop_restart_shutdown_marker.sh` 的同名真实用例。

单元回归 `restart_handoff::stop::tests` 验证退出观察不可判定的场景：第一次信号前仍须通过精确身份核验；TERM 后短暂不可判定只等待，既不视为退出，也不能据此发送 KILL。持续不可判定按原 30 秒上限失败；凭证失效或 PID 已复用立即停止。只有在原 25 秒宽限后再次精确验证旧实例，才可发送 KILL；拿到旧实例退出证明才允许推进交接。

### TC-SPRS-10：成对桌面性能矩阵

**操作**：见[配对基准脚本及输入要求](../scripts/ci/macos_proxy_benchmark.md)。按 1/4/12/24 个真实启用服务、每动作每授权路径至少 30 对，在相同隔离环境轮换 main 和候选；授权等待单列，不混用 CLI、Web 和桌面。保留脱敏原始记录。

**断言**：报告 P50/P95/P99、CPU、进程树调用数、UI 从用户操作到正确状态渲染，以及 API 至收敛时间。12 服务真实 UI 排除人工等待的 P50 ≤ 1 秒、P95 ≤ 2 秒。缺项、超时和未复原都不算通过。

**#574 初始执行记录**：Linux 状态机和采集器合成用例不代表以上原生验收；未获得隔离 Mac、真实 GUI 或性能分片时，05–10 均不可记为已通过。保留原有历史记录，不将其用作本次结果。

### TC-SPRS-11：非 root macOS `IncompleteRestore` 停服、显式关闭与桌面端升级退出取消回归

**操作**：
1. 在 macOS 非 root 场景下（空/零原始休眠代理基线），触发 `bifrost stop` 前置清理（`recover_from_crash` 与 `disable_if_matches`）、CLI 离线 `bifrost system-proxy disable`（`direct_disable`）以及 Admin API `PUT /_bifrost/api/proxy/system {"enabled": false}` 与并发抢占补偿关闭。
2. 分别覆盖 `IncompleteRestore` 伴随活跃 ownership 已退休（`read_managed_ownership() == Ok(None)` 且实测不再指向 Bifrost）、活跃 ownership 仍残留（`Ok(Some(_))`）、以及普通权限/I/O 错误（如 `RequiresAdmin`）。
3. 模拟桌面端自动更新交接期间 `cancel_desktop_shutdown` 取消退出，以及 `relaunch helper` 轮询期间 marker 被清除或旧 App/core/端口超时未释放。

**断言**：
1. `bifrost-core` 仍保持既有契约：先持久化 `system_proxy_incomplete_restores.json`，再移除活动 `proxy_state.json` 并返回 `IncompleteRestore`。
2. `bifrost stop`、`direct_disable`、Admin `PUT /_bifrost/api/proxy/system`（仅 `enabled=false`）与补偿关闭在确认 `IncompleteRestore` 且活跃 ownership 已退休（`stop` 额外复核实测代理不再为活跃 Bifrost 代理）后记警告并放行，不再阻断桌面端退出或误返 HTTP 500；若活跃 ownership 未退休、实测代理仍活跃、或为 `enabled=true` 回滚/其他错误，仍 fail-closed 报错。
3. 桌面端取消升级关机时立即终止并回收本进程 `upgrade_relaunch_helper`、只清理本进程拥有的 `desktop-upgrade-relaunch.json`（不触碰其他 PID/新尝试 marker），并立即将 `upgrade-progress.json` 置为 `Failed`；`relaunch helper` 在 marker 清除时立即退出，超时未释放时不盲目 `open -n` 启动冲突实例。

**2026-12-21 执行记录**：
- 自动化回归全部通过（macOS arm64，未修改个人设备真实系统代理）：
  - `bifrost-core`：`error::tests`（6/6）、`system_proxy::macos_restoration::tests`（21/21）、`--lib` 全量（1311/1311）
  - `bifrost-cli`：`commands::stop::tests`（12/12）、`commands::system_proxy::explicit_command`（12/12）、`system_proxy_reconcile::driver::tests`（29/29）、`tests/daemon_shutdown.rs`（4/4）、`--lib` 全量（1660/1660）
  - `bifrost-admin`：`handlers::proxy`（30/30）
  - `bifrost-desktop`：`cargo test --manifest-path desktop/src-tauri/Cargo.toml`（127/127，含 `upgrade_shutdown` 4 项新增用例 5× 重复验证通过）
- 真实隔离 macOS 宿主机 `networksetup` 写入仍按本文件约定仅在一次性 CI runner 上验收，不在个人设备执行。

## 空 dormant endpoint 恢复范围与验收限制

- 已具备 root 权限、持有当前 ownership 文件锁的 Direct 路径，现通过受支持的 SystemConfiguration preferences API 尝试恢复 disabled HTTP/HTTPS 的空 host 或 0 port。只修改所选协议的 endpoint 键，持有 SCPreferences 锁完成比较、提交、请求 apply 和读回；不保证文件字节布局相同，也不承诺外网一定可用。`TC-SPRS-04` 与 E2E 的精确字段快照断言保持不变。
- 原配置若已启用但 host 为空或 port 为 0，则与认证代理一样不接管该服务，保留其阻断或企业策略。已有异常 journal 无法精确恢复时保留活动证据并报错，不自行将此配置改为直连，也不重新启用残留端点。
- 暂停用于 fail-open 时，HTTP/HTTPS 路由保持禁用，原始与最后写入的逐服务快照保留在活动 journal 中；正常恢复继续受 generation 与逐字段所有权检查约束。
- 非 root Direct、Gui、Sudo 和纯假 I/O 适配器目前不执行此精确清空操作，仍保留安全禁用与不完整恢复分支。最终清理在无未完成写入时先将完整恢复证据原子、持久地保存到 `system_proxy_incomplete_restores.json`，再退出活动 ownership，并返回 `IncompleteRestore`；不能当作精确恢复成功。保存恢复证据失败、无法表达的认证元数据或原生事务部分失败时保留活动 journal。
- 恢复记录按 generation 去重，相邻记录的原始与最后写入证据完全相同时合并为最新 generation；仅在最终清理与新 acquisition 时读取，不参与周期性协调。已有记录保留供后续恢复检查。新 acquisition 只在该服务字段最新记录中的最后写入值仍与当前值一致、且未放弃所有权时继承原始 baseline；手动或外部修改使用当前配置作为新 baseline。
- Direct 的一次性同二进制子进程继承已持有 flock 的同一 open-file-description，验证 fd0 的文件身份后才访问 SystemConfiguration；父进程不显式 LOCK_UN，最后一个引用关闭才释放所有权。父进程退出不能让同数据目录的新 generation 越过仍在工作的子进程。子进程另有绝对截止时间、8 秒本地预算及来源 PID/启动身份检查，不安装持久 helper，也不新增 GUI/Sudo 授权路径。
- Commit 已生效但 Apply 失败或崩溃时，pending 的 `needs_apply` 证据保留；后续不能仅凭配置读回相同就声称完成，必须重新请求 Apply 并读回。Apply 成功表示系统已接受应用请求，不代表所有应用即时完成动态更新。
- 认证元数据采用保守拒绝：包括空的 HTTPUser/HTTPSUser 提示也保留活动证据而不清空。`networksetup` 在认证关闭时是否遗留这些空键，仍需原生验证；不能把纯模拟通过当作所有真实配置均可恢复。
- 本次原生验收尚未执行。Linux 模拟与 Darwin metadata/type 检查不能替代已授权 GitHub macOS 临时 runner 的真实逐字段恢复；普通 GUI/Sudo 的精确清空仍是明确限制。测试必须在产品 suspension/stop 后、fallback cleanup 前取样，不能用清理脚本掩盖产品残留。
- API 依据：[SCPreferences 锁/提交/应用](https://github.com/apple-oss-distributions/configd/blob/main/SystemConfiguration.fproj/SCPreferences.h)、[preferences path API](https://github.com/apple-oss-distributions/configd/blob/main/SystemConfiguration.fproj/SCPreferencesPath.h)、[flock 共享描述符语义](https://developer.apple.com/library/archive/documentation/System/Conceptual/ManPages_iPhoneOS/man2/flock.2.html)。

## 清理步骤

- 如脚本被外部终止，执行其 trap 并根据 snapshot 恢复系统代理。
- 只清理脚本记录的测试 PID 和临时目录，禁止使用 `pkill -f bifrost`。

## 2026-10-07 收敛修复验证状态

- 当前断言对应 generation 附着与逐字段只读验证实现，不再使用旧的 5 分钟 full reconcile 门槛。
- Rust 格式检查、shell 语法检查、E2E 启动护栏检查、99 项 CI 脚本契约测试和 diff 空白检查通过。
- Linux 插桩验证通过：core 系统代理 174 项、完整 core 1229 项；完整 CLI lib 1432 项、binary 1448 项，包含修正 HTTP 请求分段夹具后的新回归。真实 Linux 压力与 listener handoff E2E 通过。Linux 结果不能替代 macOS manager 路径验证。
- 当前代码的 macOS manager mock、focused E2E 与原生逐服务快照恢复验证待集中执行；本次收敛修改尚未获得原生运行结果。
- 以下 2026-07-31 记录仅描述历史实现，不能作为本次修改已通过验证的证据。

## 2026-07-31 历史执行记录

- `TC-SPRS-01`：通过，core 65、admin 5、CLI reconcile 12×2、收敛决策 1×2 全部成功。
- `TC-SPRS-02`：通过，focused macOS E2E 最新复测 24.4s 完成，两个 3 秒周期内 full reconcile 计数为 1，ownership 保持 `managed_by_bifrost=true`，执行前后逐服务快照一致。
- `TC-SPRS-03`：通过，HTTP/HTTPS/SOCKS 均恢复为 off，18889 无监听残留，共享 9900 仍为 PID 5988。
- 额外诊断：历史全生命周期脚本执行 21 项时 15 项通过、6 项失败，暴露出脚本内部 Desktop ownership 环境泄漏和失败退出恢复不完整；已立即按执行前快照恢复 OS 状态。本次性能门禁使用独立 focused E2E，不削弱 Desktop ownership 保护。
- `TC-SPRS-04`：本地纯解析回归 1/1 PASS；真实空 dormant endpoint 场景由 macOS CI focused E2E 执行，首次运行准确捕获 `Enabled: No` 但 server/port 残留隔离端口的缺陷，修复后结果以同 MR 最新 CI 为准。

## 空 bypass 列表回归（Issue #559）

- 自动化：`cargo test -p bifrost-core --all-features system_proxy::macos_command` 与 `python3 -m unittest discover -s scripts/ci/tests -p test_native_proxy_acceptance.py`。成功的空白输出和英文无 bypass 提示均应读为 `[]`；非零退出码（包括无输出）、权限错误、超时、成功退出但含错误文本、非 UTF-8 输出仍须报错。非空列表顺序和值保持不变。
- 原生验收仅在一次性 macOS runner 执行，不在个人设备执行：记录 Wi-Fi HTTP/HTTPS/bypass 原值，以空 bypass 为前置条件，使用隔离目录与端口执行上述 TC-SPRS-02；确认启用、停用均成功，停用后 bypass 仍为空，HTTP/HTTPS 原值恢复。随后以非空 bypass 重复，确认原列表恢复。所有修改必须由已有 snapshot/cleanup trap 兜底。
- 本次云端环境为 Linux，未执行此原生验收；命令响应注入测试不能证明具体 macOS 版本的真实 `networksetup` 行为。
- 生命周期回归 `newline_only_bypass_survives_acquire_and_release` 通过注入命令 runner 驱动真实适配器与 ownership 引擎，覆盖目标 bypass 为空及非空；首次快照和恢复后的空列表均读回精确 `"\n"`，接管后两协议启用并指向目标，释放后 HTTP/HTTPS 原 endpoint、禁用状态及空 bypass 恢复，pending 写入清空。该测试不执行原生命令，不验证 manager 的 journal 文件持久化或删除。
