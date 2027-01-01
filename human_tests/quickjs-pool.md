# QuickJS 进程池

使用本次构建的 CLI、独立临时数据目录和自动分配的回环端口。关闭系统代理设置、托盘和自动登录。准备一个 HTTP 回显服务，返回请求的 `x-sandbox` 头，缺失时返回 `plain`。把两个测试域名映射到该服务，仅为第一个域名配置内联 reqScript，把此头设为 `applied`。设置 `BIFROST_SANDBOX_WORKERS=1`。仅向本次代理直接启动的 `__sandbox-worker` 发送信号。

## QP-01 模式与耗时

依次以 `BIFROST_SANDBOX_MODE` 为 `auto`、`in-process`、`process` 启动前台代理。先代理普通请求，检查无 Worker。通过同一连接访问脚本域名，检查返回值，记录首次耗时。预热 10 次再测 120 次，记录中位数和 P95。只有 process 在此时应创建一个 Worker。通过管理端 `POST /_bifrost/api/scripts/test` 试运行请求脚本两次，检查成功。auto 和 process 应复用同一 Worker，in-process 应始终无子进程。

## QP-02 阻塞超时与代理连续性

在 process 模式下通过管理端 sandbox 配置把脚本超时改为 1000 ms。暂停进程池中的 Worker，发起一次试运行，等待期间访问普通域名及代理地址 API，两者应正常返回。试运行应在 4 秒内报错，旧 PID 消失。下一次脚本请求应生效并使用新 PID。

## QP-03 运行中异常退出

在 process 模式下启动带无限循环的试运行，150 ms 后对正在执行的 Worker 发送 SIGKILL。预期本次试运行失败，下一次脚本请求应正常修改头，Worker PID 更新，代理 PID 不变且管理 API 可用。

## QP-04 轮换和回收

在恢复后的进程上再执行 512 次脚本请求，每次检查修改结果。确认旧进程被轮换。停止请求 60 秒，允许数秒调度余量，检查无空闲 Worker。再发请求应按需重建。停止测试代理和回显服务，清理数据目录。

## QP-05 跨池预算与大任务提前回收

从仓库根目录设置 `BIFROST_BIN` 指向本次优化构建，运行 `python3 e2e-tests/tests/quickjs_benchmark.py`。该脚本另起临时代理，使用 4 个普通任务槽位。确认 64 MiB 预算下 4 个并发改写请求全部成功，期间出现的 Worker 总计不超过 2 个。默认预算下，分别通过试运行接口输入 4 MiB 请求体并返回长度、生成 4 MiB 输出。每次都应返回正确内容，4 秒内不再有空闲子进程。后续脚本请求正常，空闲回收后再次执行也能成功。

运行 `cargo test -p bifrost-cli --test sandbox_memory`，检查 32 MiB 预算已被普通任务占用时，流式和 REPL 也会被限流，同池等待者能复用原进程，归还后独占流能获取预算。压力档位与恢复用 `cargo test -p bifrost-sandbox pool::memory` 注入内存读数验证，避免耗尽宿主内存。

## QP-06 性能门禁

使用 QP-05 输出的 `target/sandbox-perf.json` 执行 `python3 scripts/ci/sandbox_perf.py`，检查实测数据通过门禁。运行 `python3 -m unittest discover -s scripts/ci/tests -p test_sandbox_perf.py`，确认缺失、超限、相对同机或主分支基线退化均被拒绝，无增长和正常数据通过。
