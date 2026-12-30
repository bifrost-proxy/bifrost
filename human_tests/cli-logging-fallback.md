# CLI 默认日志目录不可用回退

验证目标：所有 CLI 命令在未显式指定 `--log-output` 或 `--log-dir` 时，若默认日志目录（`<data_dir>/logs`）可写则保持静默文件日志；若默认日志目录不可写，则自动回退到 `stderr` 日志且不污染 `stdout` 或默认静默输出，显式 `--log-output` / `--log-dir` 保持严格失败或指定目录写文件。

1. 构造独立临时目录，将 `HOME` 指向普通文件使默认 `<data_dir>/logs` 无法创建，同时配置独立 `BIFROST_REMOTE_DIR`，在未设置 `RUST_LOG` 与 `--log-level` 时执行 `bifrost remote --relay-url http://127.0.0.1:1 job list`。确认命令成功、`stdout` 只有命令结果、`stderr` 无 `INFO` 日志噪声，`BIFROST_REMOTE_DIR` 产生调用端身份与密钥且无 `logs` 目录。
2. 同样环境设置 `RUST_LOG=info` 执行 `bifrost remote --relay-url http://127.0.0.1:1 job list`，确认命令成功、`stdout` 保持干净、`stderr` 出现回退到 `stderr` 的初始化诊断日志。
3. 同样不可写 `HOME` 环境下执行非 `remote` 命令（如 `bifrost completions zsh`），确认默认无 `RUST_LOG` 时命令成功且 `stderr` 为空，设置 `RUST_LOG=info` 时诊断日志仅输出到 `stderr` 而不污染 `stdout`。
4. 同样不可写 `HOME` 环境下显式指定 `--log-output file`（分别测试 `remote` 与非 `remote` 命令），确认返回非 0 退出码且 `stderr` 报告 `Failed to initialize logging`。
5. 同样不可写 `HOME` 环境下显式指定可写 `--log-dir`，确认命令成功、指定目录产生日志文件且 `stderr` 无 tracing 日志噪声。
6. 在目标 BOE 普通工具入口复测，不改变 Worker、权限或全局数据目录；随后在第二个独立 Runtime 确认身份复用（真实设备调用需要已授权设备）。

自动用例：`crates/bifrost-cli/tests/cli_logging_fallback.rs`。当前 BOE 仅完成发布版日志路径试验；修复二进制与跨 Runtime 共享须在 BOE 环境另行验证。
