# 监听端口与选择节点

在项目根目录使用 Python 3、OpenSSL 和本次构建的 Bifrost CLI。脚本创建隔离的 HOME、数据目录和动态回环端口。它关闭系统代理、托盘、登录提示和 TLS 拦截，测试证书仅由临时目录中的客户端使用。

```bash
export BIFROST_BIN="${CARGO_TARGET_DIR:-target}/debug/bifrost"
python3 -Bu e2e-tests/tests/test_listener_routing.py
```

1. **TC-LR-01，HTTP 和 HTTPS 选择节点**。加载 [测试规则](../e2e-tests/rules/forwarding/listener_routing.txt)，为每个节点注入相应的环境配置。通过 SOCKS5 访问两个目标域名。两个上游应收到对应的认证头，HTTPS 客户端还需验证证书指纹。两次请求均收到 `ANS`。
2. **TC-LR-02，SOCKS5 TCP 改写**。经 SOCKS5 访问 `rewrite.test:443`，保留同域的 HTTPS 选择规则。改写后的本机服务应返回 HTTP 200 和 `/rewrite`。
3. **TC-LR-03，HTTPS 入口**。通过需要认证的独立 HTTPS 代理发送 GET 和 CONNECT。按 HTTPS 端口过滤流量，列表和详情中的监听端口都应等于 HTTPS 实际端口。
4. **TC-LR-04，临时端口进程识别**。用 `config set` 保存 `policy-only`，再用 `port bind` 加载规则文件。等待上一批请求的查询计数稳定。CONNECT 和 SOCKS5 都不应增加可选进程查询。将设置改成 `full` 后，新请求应触发查询。用 `port update` 为临时端口关闭识别，主监听器的设置来源仍为 `settings` 且保持 `full`。

脚本销毁临时端口，结束本次启动的测试进程并删除测试目录。确认每项输出 PASS，脚本退出码为 0。
