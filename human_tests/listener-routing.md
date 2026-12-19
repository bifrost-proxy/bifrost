# 监听端口与选择节点

在项目根目录使用 Python 3、OpenSSL 和本次构建的 Bifrost CLI。脚本创建隔离的 HOME、数据目录和动态回环端口。它关闭系统代理、托盘、登录提示和 TLS 拦截，测试证书仅由临时目录中的客户端使用。

```bash
export BIFROST_BIN="${CARGO_TARGET_DIR:-target}/debug/bifrost"
python3 -Bu e2e-tests/tests/test_listener_routing.py
```

1. **TC-LR-01，HTTP 和 HTTPS 选择节点**。加载 [测试规则](../e2e-tests/rules/forwarding/listener_routing.txt)，为每个节点注入相应的环境配置。通过 SOCKS5 访问两个目标域名。两个上游应收到对应的认证头，HTTPS 客户端还需验证证书指纹。两次请求均收到 `ANS`。
2. **TC-LR-02，SOCKS5 TCP 改写**。经 SOCKS5 访问 `rewrite.test:443`，保留同域的 HTTPS 选择规则。改写后的本机服务应返回 HTTP 200 和 `/rewrite`。
3. **TC-LR-03，HTTPS 入口**。使用隔离实例生成的 CA，在严格 X.509 验证和主机名校验下通过需要认证的独立 HTTPS 代理发送 GET 和 CONNECT。两次 TLS 握手均应成功。按 HTTPS 端口过滤流量，列表和详情中的监听端口都应等于 HTTPS 实际端口。
4. **TC-LR-04，临时端口进程识别**。用 `config set` 保存 `policy-only`，再用 `port bind` 加载规则文件。等待上一批请求的查询计数稳定。CONNECT 和 SOCKS5 都不应增加可选进程查询。将设置改成 `full` 后，新请求应触发查询。用 `port update` 为临时端口关闭识别，主监听器的设置来源仍为 `settings` 且保持 `full`。
5. **TC-LR-05，主机改写与选择组**。加载[两组本地节点](../e2e-tests/rules/forwarding/effective_rewrite.txt)，一组已启动，另一组保留端口等待启动。没有改写的请求应由已启动的节点应答。普通 HTTP、WebSocket 和 CONNECT 应抵达改写后的本地服务。依次经 SOCKS5、Shadowsocks 和 Trojan 的 TCP、UDP 入口请求 `rewrite.test`，均应收到 `ANS`。加密协议回归使用两个隔离实例分别充当本地客户端和加密入口，每次只启动一对。
6. **TC-LR-06，规则发布后的首次请求**。加载[两个已声明的选择组](../e2e-tests/rules/forwarding/live_selection.txt)，确认两个本地节点分别就绪。通过管理 API 交替将 `switch.test` 绑定到这两个组。每次保存成功后立即发送一条 SOCKS5 请求，六轮均应收到本次选择组的标记。首条请求不等待、不重试。

脚本销毁临时端口，结束本次启动的测试进程并删除测试目录。确认每项输出 PASS，脚本退出码为 0。
