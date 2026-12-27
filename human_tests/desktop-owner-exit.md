# macOS 进程归属与退出回归

使用本分支编译的 Desktop 和 CLI。每例使用单独的 `.bifrost-e2e-*` 数据目录、空闲端口和回环地址。设置 `BIFROST_DESKTOP_NO_SYSTEM_PROXY=1`、`BIFROST_DESKTOP_SKIP_CERT_PREFLIGHT=1`，禁用登录弹窗。前后比较 `scutil --proxy`，不得修改系统代理。用 `proc_name` 或活动监视器区分角色，按 PID 检查进程退出。

1. **原生退出**。启用托盘，记录 Desktop、Bifrost Core、Bifrost Tray 的 PID。通过 Dock 或对指定 PID 调用 `NSRunningApplication.terminate`。检查 bootstrap 日志先完成 stop 再退出 Desktop，三个进程、监听、runtime.json、bifrost.pid 和 tray.pid 均消失。
2. **失败重试**。将 `BIFROST_DESKTOP_BIN` 指向临时包装脚本，仅第一次 stop 返回 17，其他命令 exec 真实 CLI。原生退出应取消，原进程和监听仍在。再次原生退出应完成第 1 项的清理。
3. **强制退出**。仅向本例 Desktop 发送 SIGKILL。确认 Core 和托盘自行退出，端口和运行标记清理。
4. **测试脚本中断**。独立 Bash 脚本加载 `e2e-tests/test_utils/process.sh`，以 `--daemon --no-system-proxy --no-tray` 启动测试代理并保持脚本运行。强制结束脚本，确认代理、运行标记和端口自行清理。
5. **外部服务保留**。单独启动无测试宿主的 CLI daemon，再从相同目录和端口启动 Desktop。原生退出后原 PID 和监听必须保留，最后用该目录的 CLI stop 清理。
6. **MCP 与辅助 Worker**。用真实管道启动 `mcp --mode repl` 和 ASR Worker，分别验证 ping 和 hello。核对系统角色名。保持输入写端打开，仅关闭输出读端，双方均应在 12 秒内退出。参见 `crates/bifrost-cli/tests/process_owner.rs`。
