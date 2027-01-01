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
- [标准输入输出协议](../crates/bifrost-sandbox/src/wire.rs) 使用长度和调用 ID 分帧，单帧编码后上限 64 MiB，单次执行最多 64 个并发宿主回调。父进程退出后，读取线程检测到 EOF 即退出。启动时只传递必要环境变量。脚本按需读取 clientApp，REPL 的设备、浏览器和代理操作仍在父进程按当前请求的权限执行。终止解释器无法撤销已执行的宿主操作。
- Worker 与代理使用相同 OS 用户权限。进程隔离用于限制解释器故障传播，无法替代操作系统权限隔离。删除全局名称无法彻底禁用动态代码，堆上限不涵盖宿主分配，宿主仍须独立限制 I/O 和权限。

真实代理验证见[进程池故障与开销用例](../human_tests/quickjs-pool.md)，自动验证见[跨进程集成测试](../crates/bifrost-cli/tests/sandbox_pool.rs)。

## 版本与升级

本次核对的 [rquickjs 0.15.0](https://docs.rs/rquickjs/0.15.0/rquickjs/) 通过 [rquickjs-sys](https://docs.rs/crate/rquickjs-sys/0.15.0/source/quickjs/quickjs.h) 内置 QuickJS-NG 0.18.0。[QuickJS-NG 0.19.0](https://github.com/quickjs-ng/quickjs/releases/tag/v0.19.0) 包含安全修复与中断相关修复。优先跟进包含这些修复的稳定绑定，避免单独替换底层 C 源码造成绑定不匹配。

升级时检查 [依赖声明](../crates/bifrost-sandbox/Cargo.toml)、Cargo.lock 和对应源码的 QJS_VERSION，使用 `cargo tree -i rquickjs` 确认唯一直接依赖。运行共享沙箱、脚本、自动化和插件宿主的测试，覆盖实例隔离、超时恢复、内存限制、REPL 取消与权限。用 test_plugin_center.sh、test_req_res_script_e2e.sh、test_response_stream_script.sh 和 test_pac_proxy_auto_config.sh 验证代理行为。
