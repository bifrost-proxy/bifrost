# 主动调用端共享目录

使用新编译的 Bifrost、临时数据目录和随机非生产端口。启用 `BIFROST_DISABLE_TRAY=1`、`BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT=1`，启动时带 `--no-system-proxy`。只用本地测试 Relay 和临时目标。

1. **路径失效**。用空的 `BIFROST_DATA_DIR`，将 `BIFROST_REMOTE_DIR` 分别设为不存在的绝对路径、相对路径，执行 `bifrost remote conn down --all --relay-url http://127.0.0.1:1`。应在网络调用前报出变量名，不能创建共享目录或在本地生成身份。
2. **默认路径**。取消该变量并在同一空本地目录执行上述命令。应提示没有保存的连接，仅在本地生成控制端身份文件。
3. **跨设备复用**。按 [v5 脚本](../e2e-tests/tests/test_remote_invoke_v5_session_refresh_e2e.sh) 启动本地 Relay 和临时目标。用两个独立的本地数据目录模拟 A、B 并指向同一私有目录。A 配对且目标批准一次。B 的空目录直接执行 `remote conn status`，应返回版本与设备名。使测试会话过期后从 B 调用测试命令，检查刷新成功并返回预期输出。检查仅共享四个控制端文件和锁，B 未登录同步账号。在 B 执行断开，确认共享连接清空。脚本结束后清理进程和临时目录。

本机多进程测试不能证明具体 NAS 的跨主机文件锁和权限映射，部署时应在实际挂载上重复第三项。
