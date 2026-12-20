# 设置中的观测

在本机使用当前源码构建 `bifrost`，安装 web 依赖、Microsoft Edge 和支持 TLS 1.3 的 Python 3。设置绝对路径 `BIFROST_BIN`、`BIFROST_UI_TEST_PREBUILT_BINARY` 指向该构建，`PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH` 指向 Edge。不要改系统代理。可用 `BIFROST_VPN_SCREENSHOTS` 指定临时截图目录。

## OBS-01 从真实转发用量定位连接

从仓库根目录运行 `BIFROST_VPN_EDGE=1 python3 -B e2e-tests/tests/test_vpn_network_flows.py`。三台本地 Bifrost 建立 TCP 和 UDP 转发。在真实 `/_bifrost/settings?tab=metrics` 确认默认选中流量分析、两条流的上下行均合计 80 B，亮暗主题图表和表格可读。账号、客户端 IP、目标、设备分别精确筛选，点击行名进入 Network，四次依次显示 2、2、1、2 条，目标 localhost 仅有 TCP。确认地址不包含原始条件值，返回后保留搜索。中断一次用量刷新，检查上次快照仍在且能自动恢复。在 390 像素宽的视口下横向滚动 180 像素，点击固定名称进入 Network，确认连接在视口中，点击连接进入详情再返回连接列表和流量分析，确认水平、垂直位置保留。点击模式标记进入性能设置，确认仍为开启状态。核对协议对比、应用和主机真实响应及运行状况 CPU、内存双图。

## OBS-02 旧入口与隐藏面板回归

在 web 目录运行 `pnpm exec playwright test activity-tab.spec.ts admin-settings.spec.ts --grep 'Network 超级性能|Metrics charts|Metrics and status|Activity tab is first|Activity shows temporary'`。检查离开观测时旧资源图卸载、重新进入可恢复，代理请求数和保留记录分别使用正确字段。从活动页和底部状态栏分别进入流量分析与运行状况，活动页悬停与临时端口回归通过。验证性能模式 HTTP 请求仍在列表中，可筛选和打开详情。进入观测后未知身份显示未绑定，点击后仍能在 Network 找到匿名 HTTP 请求，筛选有效。测试使用隔离服务并在结束时恢复设置。
