# 分流连续性与离线重启

在仓库根目录执行 `cargo build --release --bin bifrost`。使用独立临时目录、回环地址、动态端口和自建服务。启动时禁用系统代理、托盘和登录提示。测试入口使用 Python 3、curl 和 OpenSSL。

```bash
export BIFROST_BIN="$PWD/target/release/bifrost"
export BIFROST_DISABLE_TRAY=1 BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT=1
python3 -Bu e2e-tests/tests/test_route_continuity.py
python3 -Bu e2e-tests/tests/test_automatic_proxy_recovery.py
```

## TC-RC-01 · CONNECT 覆盖

用第一条脚本加载 route_continuity.txt。HTTPS 规则引用缺失的节点组，同时配置有效的隧道出口。通过客户端请求 CONNECT。应收到指定代理的应答 A，源站的直连计数为零。

## TC-RC-02 · WebSocket 选路与热更新

在同一脚本中观察真实 101 升级和文本帧。用规则 API 保存无关的进程开关后立即新建连接，应仍能通过同一节点完成收发。改为不可用的回退出口，确认连接被拒绝且没有直连。 同时设置 WS 请求头和 HTTP host 地址改写，核对目标服务收到该请求头和文本帧，并且原地址的直连次数保持为零。

## TC-RC-03 · 离线重启

确认订阅首次生效并写入快照。停止订阅源和客户端，保留数据目录重启。one.test 继续通过上游，未匹配地址通过本机客户端直连。将 URL 改成另一个不可用的来源重启，确认没有使用原快照或放行未知目标。

## TC-RC-04 · 故障反馈

用第二条脚本通过启动文件和管理 API 分别配置两个校验证书的 Trojan 节点。在 TCP 和 UDP 关联上注入代理 TLS 握手失败，观察下一条连接切换。两节点均不可用时不应直连或重放，恢复后应能重新选中节点。最后确认 curl 能完整收到无长度响应并正常结束。
