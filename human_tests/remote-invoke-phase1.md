# Remote Invoke 流式退出与执行进程回收

使用当前构建的 CLI，设置 `BIFROST_BIN="$PWD/target/debug/bifrost"`、`SKIP_BUILD=true` 并导出环境变量。使用独立临时目录和本地端口，无需修改系统证书、系统代理或已有授权。

## TC-RI-P1-01 私有 CA 与 Admin 登录

运行 `bash e2e-tests/tests/test_remote_relay_tls_trust_e2e.sh`。检查无信任配置时连接被拒绝，指定 Relay CA 后可配对。用同一测试 CA 作为 `SSL_CERT_FILE`，在独立数据目录执行 `client target add` 和 `client target login --password-stdin`，确认登录成功。只有脚本中独立的应急开关用例可跳过证书验证。

## TC-RI-P1-02 流式输出与关停

在 Linux 或 macOS 使用默认 worker 模式，构建本地 sync server，运行 `bash e2e-tests/tests/test_remote_shell_exec_streaming_e2e.sh`。检查实际配对后 `remote exec --stream` 在退出前显示首段，最终输出为 `shell-oneshell-two`，退出码为 0，Recent Calls 的摘要等于完整 stdout 的 SHA-256。完成后确认主进程仍持有空闲的 remote_execution 子进程，调用 `POST /_bifrost/api/workers/remote_invoke/stop` 返回 200 时该 PID 已退出，不必等待 60 秒。检查测试实例清理结果。
