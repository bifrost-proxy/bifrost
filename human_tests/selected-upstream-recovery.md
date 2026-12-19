# 自动出口恢复和 SOCKS5 连接结束

在隔离的工作区使用 release 版 CLI。所有端点使用回环地址和动态分配的端口。使用临时 HOME 和数据目录，关闭托盘、自动登录提示、系统代理和 TLS 拦截。只为测试生成临时 TLS 证书并校验证书指纹。不得连接日常代理或安装证书。

准备好 Python 3、curl、OpenSSL 和已构建的二进制。在项目根目录执行下列命令。前一个脚本执行第 1 至 3 项，后一个执行第 4 项。

```bash
export BIFROST_BIN="$PWD/target/release/bifrost"
python3 -B e2e-tests/tests/test_automatic_proxy_recovery.py
SKIP_BUILD=true bash e2e-tests/tests/test_auxiliary_worker_isolation.sh
```

1. **启动时自动选择**。用规则文件启动代理，在两个独立 TLS 出口间识别实际出口。令已选出口保持 TCP 监听但关闭握手连接。当前 SOCKS5 请求应失败一次，紧接的请求应在 2 秒内从备用出口收到标记。令两个出口均失败，HTTP CONNECT 和 SOCKS5 都应失败，直连端点收到零次连接。恢复首个出口，冷却后新连接应恢复。
2. **管理接口启用**。从无规则的新实例提交同一策略，收到成功响应后立即连接。重复第 1 项。初始探测期间允许拒绝，直连端点必须保持零次连接。
3. **HTTP 消息结束**。启动没有出站规则的独立代理，通过 curl 的 SOCKS5 入口访问返回 128 个已知字节且不带 Content-Length 的 HTTP/1.1 端点。curl 应在 3 秒内以 0 退出，内容与预期完全相同。
4. **无登录待命**。启动没有账号的独立实例，读取远程调用状态，检查 worker 列表为空。提交退出发现模式的请求，确认成功且只启动一个就绪的 Remote Invoke 子进程，PID 与主进程不同。继续执行脚本中的本地模拟工作负载、取消和异常隔离断言。结束后确认两个脚本的临时进程均已退出。
