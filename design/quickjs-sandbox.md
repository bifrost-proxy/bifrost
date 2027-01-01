# QuickJS 进程内沙箱

[基础组件](../crates/bifrost-sandbox/src/lib.rs) 独占工作区的 `rquickjs` 依赖。每个实例创建独立的 runtime、堆和全局对象。业务模块通过 `bifrost_sandbox::js` 使用绑定类型，负责注册宿主函数、检查权限和转换业务错误。基础组件不依赖代理、存储或自动化服务。

| 调用方 | 状态生命周期 | 资源与权限 |
| --- | --- | --- |
| [请求、响应、解码和流式脚本](script-protocol-rfc.md) | 普通脚本单次执行，流式脚本在同一响应内复用实例 | 使用 SandboxConfig 的堆和超时配置。由脚本模块控制文件、网络和日志配额 |
| [插件安装与动作](plugin-center.md) | 每次 JS 预检或动作创建新实例 | 每次 16 MiB、250 ms。view.js 仅经 js::Module::declare 编译。业务脚本只得到本次动作的受限宿主接口 |
| [PAC](pac-proxy-auto-config.md) | 每次求值创建新实例 | 默认 4 MiB、50 ms。仅注入 PAC helper，脚本加载和 FindProxyForURL 共用一次预算 |
| [自动化 REPL](remote-computer-browser-use.md) | 每个会话持有独立的异步上下文 | 堆 32 MiB、栈 1 MiB。由会话控制中止开关、截止时间、异步任务取消和设备权限 |

同步入口 `Sandbox::with` 在每次调用前重置单调时钟与中断标记，保留同一实例的全局状态。PAC 单独安装 helper，避免占用用户代码的预算。同步实例初始化时移除 eval、Function、fetch、XMLHttpRequest、require 和 process 全局名称。异步入口 `async_session` 保留标准 JS 内建对象，由调用方提供中断检查。

插件的导出探测、动作执行、视图预检分别使用一次 `Sandbox::with`。同一次执行中的脚本载入、参数解析、动作调用、记录回调及序列化共用一个时钟和堆。无论闭包成功或失败，返回后均用 expired 检查超时，包括阻塞原生回调结束后没有再次触发中断的情况。失败提案不会交给持久化事务。共享组件仅重导出 js::Module，浏览器的 React 代码仍由独立 iframe 执行。

这些限制只作用于进程内的解释器。删除全局名称无法彻底禁用动态代码，堆上限不涵盖宿主分配，JS 中断也无法抢占阻塞的原生函数。宿主必须自行限制 I/O 和权限。需要操作系统级隔离的任务仍需独立进程和系统权限约束。

## 版本与升级

本次核对的 [rquickjs 0.15.0](https://docs.rs/rquickjs/0.15.0/rquickjs/) 通过 [rquickjs-sys](https://docs.rs/crate/rquickjs-sys/0.15.0/source/quickjs/quickjs.h) 内置 QuickJS-NG 0.18.0。[QuickJS-NG 0.19.0](https://github.com/quickjs-ng/quickjs/releases/tag/v0.19.0) 包含安全修复与中断相关修复。优先跟进包含这些修复的稳定绑定，避免单独替换底层 C 源码造成绑定不匹配。

升级时检查 [依赖声明](../crates/bifrost-sandbox/Cargo.toml)、Cargo.lock 和对应源码的 QJS_VERSION，使用 `cargo tree -i rquickjs` 确认唯一直接依赖。运行共享沙箱、脚本、自动化和插件宿主的测试，覆盖实例隔离、超时恢复、内存限制、REPL 取消与权限。用 test_plugin_center.sh、test_req_res_script_e2e.sh、test_response_stream_script.sh 和 test_pac_proxy_auto_config.sh 验证代理行为。
