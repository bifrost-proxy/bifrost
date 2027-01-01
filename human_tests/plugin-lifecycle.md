# 插件生命周期真实场景

验证离线分发、Web 管理页的签名安装与快照操作，以及一次性恢复码。在仓库根目录使用 Bash、jq、Chromium 和临时空闲端口。请单独保管测试凭据，不要把密钥写进命令参数、截图或日志。

```bash
work="$(mktemp -d "$PWD/.bifrost-e2e-lifecycle.XXXXXX")"
export BIFROST_DATA_DIR="$work/data"
mkdir "$BIFROST_DATA_DIR"
export BIFROST_DISABLE_TRAY=1 BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT=1
port="$(python3 -c 'import socket;s=socket.socket();s.bind(("127.0.0.1",0));print(s.getsockname()[1])')"
(cd web && pnpm install --frozen-lockfile && pnpm run build)
SKIP_FRONTEND_BUILD=1 cargo build --bin bifrost
bin=./target/debug/bifrost
"$bin" start -p "$port" --no-system-proxy --skip-cert-check --access-mode local_only >"$work/service.log" 2>&1 &
pid=$!
plugin() { "$bin" -p "$port" plugin "$@"; }
```

## TC-PLC-01 离线制品和校验

用 plugin init 初始化，把管理 token 保存在本终端 BIFROST_PLUGIN_TOKEN。执行[离线示例](../examples/plugins/lifecycle/README.md)的第一段命令，复用上方 work，确认列表只有 studio 1.0.0，写入后 total 为 1。按第二段生成并打包 v2.json。另存一份仅在 payload 字符串末尾追加空格的制品，用 release publish 发布该副本到同一临时目录，预期拒绝。通过带管理凭据的 `POST /_bifrost/api/plugins` 请求 `{"op":"history","plugin":"studio"}`，确认当前仍是 1.0.0。

## TC-PLC-02 双主题、升级和恢复

1. 在测试端口的 `/_bifrost/plugins` 页面用管理凭据进入“管理”，导入签名制品 v2.json，检查安装预览，输入此前独立保存的发布者公钥并确认。应显示 2.0.0，CLI 的 palette 仍显示 1 条记录。
2. 展开“版本、备份与凭据”，输入 studio，执行“立即备份”。在亮、暗两种主题下查看历史，确认版本号、摘要和恢复按钮可读，抽屉不出现水平溢出。
3. 在 1.0.0 行执行“回滚版本”并确认，CLI history 显示 1.0.0。选择手动保存的 2.0.0 备份并确认恢复，CLI history 再次显示 2.0.0，色样数仍为 1。

## TC-PLC-03 本机恢复

执行 `plugin credential rotate`，用旧 token 调用 list 应失败。用刚生成的恢复码运行 `plugin credential recover`，再次输入同一恢复码应失败。使用恢复后的新 token 执行 audit 应看到 rotate、recover、rollback 和 restore，且不包含测试密钥。

## 清理

关闭本次标签页，用 `kill -INT "$pid"` 停止测试实例并等待退出。确认端口已释放，仅清理本次 work 目录并清除本终端测试凭据。
