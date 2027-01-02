# QuickJS 沙箱与进程池

[基础组件](../crates/bifrost-sandbox/src/lib.rs) 独占工作区的 `rquickjs` 依赖。每个实例创建独立的 runtime、堆和全局对象。业务模块通过 `bifrost_sandbox::js` 使用绑定类型，负责注册宿主函数、检查权限和转换业务错误。基础组件不依赖代理、存储或自动化服务。

| 调用方 | 状态生命周期 | 资源与权限 |
| --- | --- | --- |
| [请求、响应、解码和流式脚本](script-protocol-rfc.md) | 普通脚本单次执行，流式脚本在同一响应内复用实例 | 使用 SandboxConfig 的堆和超时配置。由脚本模块控制文件、网络和日志配额 |
| [插件安装与动作](plugin-center.md) | 每次 JS 预检或动作创建新实例 | 每次 16 MiB、250 ms。view.js 仅经 js::Module::declare 编译。业务脚本只得到本次动作的受限宿主接口 |
| [PAC](pac-proxy-auto-config.md) | 每次求值创建新实例 | 默认 4 MiB、50 ms。仅注入 PAC helper，脚本加载和 FindProxyForURL 共用一次预算 |
| [自动化 REPL](remote-computer-browser-use.md) | 每个会话持有独立的异步上下文 | 堆 32 MiB、栈 1 MiB。由会话控制中止开关、截止时间、异步任务取消和设备权限 |

同步入口 `Sandbox::with` 在每次调用前重置单调时钟与中断标记，保留同一实例的全局状态。PAC 单独安装 helper，避免占用用户代码的预算。同步实例初始化时移除 eval、Function、fetch、XMLHttpRequest、require 和 process 全局名称。异步入口 `async_session` 保留标准 JS 内建对象，由调用方提供中断检查。

插件的导出探测、动作执行、视图预检分别使用一次 `Sandbox::with`。同一次执行中的脚本载入、参数解析、动作调用、记录回调及序列化共用一个时钟和堆。无论闭包成功或失败，返回后均用 expired 检查超时，包括阻塞原生回调结束后没有再次触发中断的情况。失败提案不会交给持久化事务。共享组件仅重导出 js::Module，浏览器的 React 代码仍由独立 iframe 执行。

插件仍在进程内执行，使用本次动作的 SQLite 暂存事务与受限回调。下表的进程策略不改变插件及浏览器 iframe 的边界。

## 执行策略

[CLI 入口](../crates/bifrost-cli/src/entrypoint.rs) 在启动服务前注册当前可执行文件。通过环境变量 `BIFROST_SANDBOX_MODE` 选择策略，重启代理生效。独立嵌入库的宿主如果没有注册 Worker 入口，沿用进程内执行。

| 模式 | 请求和响应拦截规则，含内联规则 | PAC、解码、解析、管理端试运行 | 流式脚本和 REPL |
| --- | --- | --- | --- |
| `auto` 默认 | 进程内 | 共享进程池 | 按响应或会话独占进程 |
| `process` | 共享进程池 | 共享进程池 | 按响应或会话独占进程 |
| `in-process` | 进程内 | 进程内 | 进程内 |

auto 按用途分流，不分析源码，也不判断脚本来源是否可信。进程内快速路径适合可信、短时的请求和响应改写，省去 IPC 和对请求体的再编码。进程内发生原生崩溃可能导致代理退出，JS 中断也无法抢占阻塞的原生函数。处理不可信规则或要求故障隔离时，应选择 process。进程模式出错不会自动降级到进程内。

## 进程与资源

- [进程池](../crates/bifrost-sandbox/src/pool.rs) 按需启动同一二进制的内部 Worker，首次握手上限 10 秒。共享池容量可通过 `BIFROST_SANDBOX_WORKERS` 设置为 1 至 32，默认按可用并行度取 2 至 8。每个进程同一时间仅处理一个任务。各池分别允许最多 32 个排队者，等待上限取任务预算和 1 秒的较小值，超限返回错误。
- [普通任务](../crates/bifrost-script/src/process.rs) 每次创建独立 QuickJS 实例，完成后释放堆和全局变量。仅复用健康进程。进程处理 512 次任务或连续空闲 60 秒后退出。连续 3 次进程级故障后短暂退避，最长 3.2 秒。失败任务不自动重放，避免重复副作用。
- 长连接和会话独立计数，避免占用短任务槽位。最多 32 个进程模式的流式响应和 16 个 REPL 会话。流式回调在同一实例上按顺序执行，响应结束或取消后释放。[REPL](../crates/bifrost-automation/src/repl/process.rs) 跨轮保留变量，关闭、重置、淘汰或空闲 15 分钟后释放。独占进程不交给其他会话，进程丢失后原状态不可恢复，后续调用重新建立会话。
- 父进程通过独立监督线程约每 20 ms 检查退出、取消和单次调用的时间预算。普通 JS 超时仍由解释器先处理。发送任务起经过脚本预算和 100 ms 通信余量仍无结果时，父进程强制终止并等待回收。排队、启动、父端编码与调度延迟另计。每秒采样进程常驻内存，超过 512 MiB 时回收。采样无法限制瞬时峰值，QuickJS 堆上限仍单独生效。
- [标准输入输出协议](../crates/bifrost-sandbox/src/wire.rs) 使用长度和调用 ID 分帧，单帧编码后上限 64 MiB，单次执行最多 64 个并发宿主回调。握手采用 `bifrost-sandbox-v2` JSON 帧，显式上报真实生效的 OS 沙箱机制、模式与降级原因。父进程退出后，读取线程检测到 EOF 即退出。启动时只传递必要环境变量。脚本的 `clientApp`、`file.*` 和 `net.fetch`，以及 REPL 的设备、浏览器和代理操作均在父进程按当前请求的权限和配置校验后代理执行，Worker 进程自身不直接访问宿主文件系统或网络。终止解释器无法撤销已执行的宿主操作。
- Worker 进程默认叠加操作系统内核级硬沙箱（见下节“操作系统内核级硬沙箱”），将解释器原生存取能力（文件、网络、子进程派生）收口至内核强制拒绝边界，与进程隔离、QuickJS 堆上限和父进程配额校验共同构成纵深防御。

真实代理验证见[进程池故障与开销用例](../human_tests/quickjs-pool.md)，自动验证见[跨进程集成测试](../crates/bifrost-cli/tests/sandbox_pool.rs)与[安全攻防演练测试](../crates/bifrost-cli/tests/sandbox_hardening.rs)。

## 操作系统内核级硬沙箱

[OS 硬沙箱模块](../crates/bifrost-sandbox/src/os_sandbox/mod.rs) 为所有独立 QuickJS Worker（`script`、`repl`、`probe`）提供三端内核级强制隔离。通过环境变量 `BIFROST_SANDBOX_OS_ISOLATION` 控制策略，重启代理生效；非法取值会在 CLI 启动阶段以退出码 2 提前拒绝。

| 模式 | 行为 | 降级策略 |
| --- | --- | --- |
| `auto`（默认） | 启用目标平台最强内核沙箱 | 允许明确可控降级（如低版本 Linux 无 Landlock、Windows 二进制目录 ACL 阻止 AppContainer），在 `bifrost-sandbox-v2` 握手帧与 `WARN` 日志中记录 `degraded=true` 与具体原因 |
| `strict` | 强制要求完整、无降级的内核硬沙箱 | 任何核心隔离层不可用或发生降级均直接失败退出，绝不降级 |
| `off` | 关闭 OS 内核隔离（仅保留进程隔离与 QuickJS 限制） | 仅用于排障与红蓝对抗负向对照；握手帧明确上报 `active=false, mechanisms=["none"]` |

### 三端内核机制与安全边界

| 平台 | 内核机制 | 生效时机 | 强制拦截边界 | 降级行为（仅 `auto`） |
| --- | --- | --- | --- | --- |
| macOS | Seatbelt（`sandbox_init` 默认拒绝 SBPL）+ `setrlimit`（`RLIMIT_CORE=0`、`RLIMIT_NOFILE=64`） | Worker 初始化运行时与 `sandbox-input` 读取线程后、发送握手与执行任何 JS 之前 | 拒绝全部未打开文件读写、全部 TCP/UDP 网络、全部 `fork`/`exec` 进程派生与敏感 Mach 服务，仅保留已打开 stdio 管道、`sysctl-read` 与自身信号 | `rlimit` 或 `sandbox_init` 失败时记录原因；`strict` 直接失败 |
| Linux (`x86_64` / `aarch64`) | `PR_SET_NO_NEW_PRIVS` + `PR_SET_DUMPABLE=0` + `setrlimit`（`CORE=0`、`NOFILE=64`、`AS=2GiB`、`MEMLOCK=0`）+ Landlock（ABI v1–v5 零文件/TCP 权限）+ seccomp-bpf 系统调用白名单（`SECCOMP_FILTER_FLAG_TSYNC` 全线程同步，按架构校验 `AUDIT_ARCH_*`） | 预热阶段先启用 `NO_NEW_PRIVS`、`setrlimit` 与 Landlock（子线程继承）；创建 `sandbox-input` 与 Tokio 线程后通过 `TSYNC` 安装 seccomp-bpf 白名单 | 拦截全部路径/文件 syscall（`open`/`openat`/`openat2`/`statx`/`unlinkat` 等）、全部网络 syscall（`socket`/`connect`/`bind`/`sendto` 等）与全部进程派生 syscall（`fork`/`vfork`/`clone`/`clone3`/`execve`/`execveat`），默认返回 `EPERM`，架构不匹配直接 `KILL_PROCESS` | 内核 < 5.13 或未启用 Landlock LSM 时平滑降级为 `no_new_privs + rlimit + seccomp_bpf` 并记录 `degradation_reason`；`strict` 要求 Landlock 与 seccomp-bpf 同时生效 |
| Windows | 父进程创建阶段注入零能力 AppContainer（`STARTUPINFOEXW` + `PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES`）+ Job Object（硬内存上限 512 MiB、`ActiveProcessLimit=1`、`KILL_ON_JOB_CLOSE`、`DIE_ON_UNHANDLED_EXCEPTION`、完整 UI 限制）+ Process Mitigation Policies（`WIN32K_SYSTEM_CALL_DISABLE`、`CHILD_PROCESS_RESTRICTED`、`STRICT_HANDLE_CHECKS`、`PROHIBIT_DYNAMIC_CODE`、`EXTENSION_POINT_DISABLE`、`FONT_DISABLE`、`IMAGE_LOAD_NO_REMOTE`、`IMAGE_LOAD_NO_LOW_LABEL`）+ 最小句柄白名单（`PROC_THREAD_ATTRIBUTE_HANDLE_LIST`） | 父进程以 `CREATE_SUSPENDED` 创建，绑定 Job Object 后再 `ResumeThread`；Worker 启动后通过 `GetTokenInformation` 与 `GetProcessMitigationPolicy` 实查内核状态上报握手 | AppContainer 零能力阻止读写用户目录/临时目录、阻止一切文件写入、阻止全部 TCP/UDP 网络（`WSAEACCES`）与全部子进程创建；Job Object 与 Mitigation 强制内存上限、单进程上限与禁用 Win32k/动态可执行内存 | 若可执行文件所在目录 ACL 未向 `ALL APPLICATION PACKAGES`（`S-1-15-2-1`）授予读取与执行权限导致 AppContainer 启动失败，`auto` 降级为 Restricted Token（Untrusted/Low Integrity，`DISABLE_MAX_PRIVILEGE \| SANDBOX_INERT`）+ 同等 Job Object + Process Mitigation（仍阻断全部 Medium+ 写入、子进程派生、Win32k 与超限内存，但无法提供零能力网络/用户文件读隔离）；`strict` 直接失败不降级 |

### 可观测性与实测验证

- Worker 握手帧（`bifrost-sandbox-v2`）包含 `isolation` 对象（`platform`、`requested_mode`、`active`、`degraded`、`mechanisms`、`degradation_reason`）。父进程通过 `Lease::isolation()` 读取并在启动日志中记录生效机制（无降级 `INFO`，降级 `WARN`）。
- 隐藏探针子模式 `bifrost __sandbox-worker probe` 运行与 `script`/`repl` 完全一致的 OS 沙箱初始化路径，只返回结构化拦截结论，不返回任何文件内容。
- 运行全量攻防演练与能力覆盖测试：

```sh
cargo test -p bifrost-sandbox
cargo test -p bifrost-cli --test sandbox_hardening --test sandbox_pool --test sandbox_memory
```

## 共享内存预算

同一个宿主进程里的普通任务、流式响应、REPL 共用[内存账本](../crates/bifrost-sandbox/src/pool/memory.rs)。设置 `BIFROST_SANDBOX_MEMORY_MB` 后重启生效，默认 512 MiB，可设为 32 至 16384 的整数。代理自身、进程内任务及其他宿主各自的内存不在此账本内。

- 创建子进程前原子预留 32 MiB。此后每个 Worker 按 32 MiB 和最近一次 RSS 的较大值计费，直至退出并被父进程回收。默认最多同时预留 16 个 Worker，各池自身的槽位限制仍生效。
- 普通任务可直接复用已预留内存的空闲 Worker。独占会话需要新进程时，优先回收空闲 Worker。槽位和预算共用排队时限，耗尽时返回忙错误，不计作进程崩溃，不自动重放或切换到进程内。
- 有 Worker 时按需启用一条共享采样线程，每秒读取系统可用内存和各 Worker RSS。macOS 用总内存减去已用内存估算可用量，避免重复扣减压缩页。在 Linux 上，如果 sysinfo 读到更小的 cgroup 内存上限，同时考虑该限制及剩余额度。以可用百分比向下取整决定下一档，恢复阈值高于收缩阈值，减少频繁创建和退出。

| 状态 | 进入条件 | 恢复条件 | 新进程可用的总预算 | 空闲进程 |
| --- | --- | --- | --- | --- |
| 正常 | 初始状态 | — | 配置值 | 按原策略保留 |
| 内存紧张 | 可用比例 ≤ 10% | ≥ 15% 恢复正常 | 配置值的 1/2，最低 32 MiB | 最多保留 RSS 最小的 1 个 |
| 严重紧张 | 可用比例 ≤ 5% | ≥ 9% 转为紧张，≥ 15% 直接恢复正常 | 配置值的 1/4，最低 32 MiB | 全部回收 |

软缩容只限制新进程并回收空闲进程。若采样发现单进程 RSS 超过 512 MiB，或回收空闲进程后实测 RSS 总和仍超过原始配置值，监督线程会终止超限进程或按 RSS 从大到小终止必要的进程。此时运行中的任务可能失败，会话状态可能丢失。RSS 含共享页，采样也可能漏掉短时峰值，不能提供操作系统级内存硬限制。

普通任务的请求或最终响应编码后达到 4 MiB，或 Worker 采样 RSS 达到 48 MiB，就在返回结果后提前退出。空闲时观察到高 RSS 也会直接回收。流式脚本和 REPL 在各自的生命周期内保留状态，仍受超时及上述实测超限策略约束。

## 性能回归检查

CI 的 `QuickJS performance and memory` 使用本轮 Linux x86_64 优化构建。在仓库根目录执行以下命令可在 Linux 或 macOS 上复测。

```sh
cargo build --locked --profile ci-release --bin bifrost
python3 e2e-tests/tests/quickjs_benchmark.py
python3 scripts/ci/sandbox_perf.py
python3 -m unittest discover -s scripts/ci/tests -p test_sandbox_perf.py
```

[基准](../e2e-tests/tests/quickjs_benchmark.py) 分开测量 50 次进程启动握手、首次求值、预热后的 IPC 与脚本执行。通过真实代理交替测试 auto 和 process 的空请求体、64 KiB 和 1 MiB 负载，并测量 8 路并发、4096 次连续请求的尾延迟、各批次 RSS 和父进程内存增长。脚本校验请求结果、64 MiB 预算下的并发进程数、大帧回收、512 次轮换、空闲退出和恢复。RSS 是采样值，父进程增长按末批减首批且最低为零计算。

[门禁](../scripts/ci/sandbox_perf.py) 从第一次运行起检查固定上限和同机配对开销。process 的 P50 上限为 auto 的 1.6 倍再加按负载划分的固定余量。CI 仅在 main 推送且基准通过时写入最近 5 次样本。缓存命中且有至少 3 次时，耗时中位数上限为历史中位数的 1.5 倍加 0.05 ms，RSS 为 1.25 倍加 2 MiB。尾延迟和父进程增长只用固定上限。缺失、负数及非有限值会失败。结果见任务摘要与 `sandbox-perf-linux` 产物中的 `sandbox-perf.json` 和代理日志。共享执行器存在抖动，阈值内的小幅变化仍需观察趋势。

## 版本与升级

本次核对的 [rquickjs 0.15.0](https://docs.rs/rquickjs/0.15.0/rquickjs/) 通过 [rquickjs-sys](https://docs.rs/crate/rquickjs-sys/0.15.0/source/quickjs/quickjs.h) 内置 QuickJS-NG 0.18.0。[QuickJS-NG 0.19.0](https://github.com/quickjs-ng/quickjs/releases/tag/v0.19.0) 包含安全修复与中断相关修复。优先跟进包含这些修复的稳定绑定，避免单独替换底层 C 源码造成绑定不匹配。

升级时检查 [依赖声明](../crates/bifrost-sandbox/Cargo.toml)、Cargo.lock 和对应源码的 QJS_VERSION，使用 `cargo tree -i rquickjs` 确认唯一直接依赖。运行共享沙箱、脚本、自动化和插件宿主的测试，覆盖实例隔离、超时恢复、内存限制、REPL 取消与权限。用 test_plugin_center.sh、test_req_res_script_e2e.sh、test_response_stream_script.sh 和 test_pac_proxy_auto_config.sh 验证代理行为。
