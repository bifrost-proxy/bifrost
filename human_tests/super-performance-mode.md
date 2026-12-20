# 超级性能模式与实时流量

在 Mac 上用同一份候选版本执行以下四个场景。使用 Microsoft Edge、支持 TLS 1.3 的 Python 3、Node.js、pnpm 和已安装的 WebUI 测试依赖。所有实例用独立临时目录和动态端口，保留日常系统代理和浏览器配置。

```bash
export BIFROST_BIN="$PWD/target/debug/bifrost"
export BIFROST_DISABLE_TRAY=1 BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT=1
export BIFROST_UI_TEST_PREBUILT_BINARY="$BIFROST_BIN"
export PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH="/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge"
```

## TC-SPM-01 请求列表与内存记录回归

运行 `bash e2e-tests/tests/test_super_performance_mode.sh`。以 CLI 开启性能模式，向本机 HTTP 站点发请求，核对响应头规则。列表、过滤查询和增量更新都要找到同一请求，状态、首部、大小、规则命中、客户端 IP 与目标域名统计可见。正文引用为空，流量表和详情表无新增，正文缓存目录无文件。

## TC-SPM-02 VPN 多账号、设备和实时速度

运行 `python3 -B e2e-tests/tests/test_super_performance_usage.py`。同一个 IP 使用三个不同的临时 Trojan 账号，两个绑定设备，一个未绑定。核对两个 TCP 流和一个 UDP 目标的四维合计，上行 24,584 字节，下行 49,162 字节。传输期间速度为正，闲置后为零，累计值保留。清空后同一 UDP 会话后续上行 4 字节、下行 5 字节。再由策略中心签发临时设备账号，核对设备名和实际字节数，禁用账号后现有连接断开。同一连接上的 POST 回显和 SSE 都成功，POST 耗时和双向字节准确。WebSocket 帧内容到达客户端，帧查询为空。上游提前断开时返回 502，错误可查，计数只增一次。流量表和详情表为空。

## TC-SPM-03 Edge 真实 Network 与设置页

```bash
(cd web && pnpm exec playwright test admin-settings.spec.ts --grep 'Network 超级性能')
```

分别检查亮暗主题。性能开关读取期间及开启后列表和筛选仍可用，通过隔离代理发送 POST 后可见新增请求。从提示进入设置，确认开关高亮。打开指标页的实时流量，依次核对账号、设备、目标网站或 IP、客户端 IP，未知身份显示未绑定，筛选有效。结束时恢复测试实例原来的开关。

## TC-SPM-04 受控负载

```bash
node --check scripts/loadtest-super-performance-mode.mjs
SUPER_PERF_LOADTEST_REQUESTS=1000 SUPER_PERF_LOADTEST_CONCURRENCY=16 node scripts/loadtest-super-performance-mode.mjs
```

普通模式和性能模式都应完成 1,000 次请求，规则命中和实时流量请求数均为 1,000，错误为零。记录吞吐与 P95。普通模式的异步入库进度与用量计数分开核对。测量仅反映本地构建与当时机器负载。

## 清理

确认各脚本退出后临时实例已停止，删除本次生成的临时数据和不再需要的负载报告，保留日常环境。
