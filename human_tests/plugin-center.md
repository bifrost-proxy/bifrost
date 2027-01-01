# 插件中心真实场景

验证本地调色室的 QuickJS、权限、命令行、MCP 和两种 WebUI。在仓库根目录使用空临时数据目录和临时空闲端口，不连接 IM、账号或创建调度。准备 jq 与支持 iframe 的 Chromium 浏览器。

```bash
export BIFROST_DATA_DIR="$(mktemp -d "$PWD/.bifrost-e2e-plugin.XXXXXX")"
export BIFROST_DISABLE_TRAY=1 BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT=1
export BIFROST_PLUGIN_PORT="$(python3 -c 'import socket;s=socket.socket();s.bind(("127.0.0.1",0));print(s.getsockname()[1])')"
(cd web && pnpm install --frozen-lockfile && pnpm run build)
SKIP_FRONTEND_BUILD=1 cargo build --bin bifrost
bin=./target/debug/bifrost
"$bin" start -p "$BIFROST_PLUGIN_PORT" --skip-cert-check --no-system-proxy --access-mode local_only &
pid=$!
plugin() { "$bin" -p "$BIFROST_PLUGIN_PORT" plugin "$@"; }
```

## TC-PC-01 安装、共享和隔离

1. 服务就绪后执行 `plugin init`，将仅显示一次的 token 保存为当前终端的 BIFROST_PLUGIN_TOKEN。再次初始化应失败。
2. 执行 `plugin install examples/plugins/studio`、`plugin create studio lab --space demo` 和 `plugin create studio other --space demo`。
3. 连续两次执行 `plugin run lab paint --key first --input '{"color":"#007D83","name":"Lagoon"}'`，两次 total 均为 1，other 的 palette 仍为 0。
4. 执行 `plugin mount lab --provider local-test --member sample --permissions browse`，在单独子进程使用返回的成员凭据运行 describe、run 和 MCP（见[开发指南](../examples/plugins/README.md)）。应只发现 palette，MCP 读到 1。写入、读取 other 或无凭据直调 Admin 均拒绝。

## TC-PC-02 双视图和刷新

1. 在该测试端口的 `/_bifrost/toolbox` 打开插件中心，使用管理凭据进入 lab。亮色主题下，声明式页面应显示色样统计、表单、图表、列表和表格。
2. 表单填 Iris 和 #7165CD，提交后切到 Gallery。沙箱应显示 2 个色样，iframe 仅允许 allow-scripts，父页面无法读取内部文档。向父窗口发送伪造 paint 消息，CLI 查询仍为 2。
3. 在 React 画廊点击 Apricot。CLI 查询和返回声明式页面都应显示 3。切到 390×844 暗色移动视口检查两页均无横向溢出。保存两种视图的截图。

## TC-PC-03 撤权、卸载和恢复

1. 从 AI 中心进入插件中心，用 TC-PC-01 的只读凭据打开 lab Gallery。应无写入按钮。管理员用 `plugin unmount <挂载ID>` 撤权后，页面应移除 iframe 并提示不可用。
2. 重新用管理凭据打开 lab Gallery，执行 `plugin uninstall studio`。应移除 iframe 和入口。重新安装示例后，lab 数据仍为 3 且挂载为空。

## 清理

释放本次浏览器标签页，执行 `kill -INT "$pid"` 并等待服务退出。确认测试端口不再监听后，仅删除本次创建的临时目录，清空终端内的测试凭据。
