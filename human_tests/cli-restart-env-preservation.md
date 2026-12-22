# CLI 重启与升级保留环境变量及 systemd 托管边界

本用例用于验证：以环境变量驱动加密监听（如 `BIFROST_HTTPS_LISTEN` / `BIFROST_HYSTERIA2_LISTEN` / `BIFROST_TUIC_LISTEN`）或由 `systemd` 托管运行 Bifrost 时，执行 `bifrost restart` / `bifrost upgrade` 能够正确保留环境变量与启动参数，且不会劫持 systemd 服务。

## 前置条件

- 使用全新隔离的临时 `BIFROST_DATA_DIR` 与未占用本地端口，禁止影响正式 `~/.bifrost` 与 `9900` 端口。
- 使用本次编译产出的 `bifrost` 二进制执行以下用例。

## 测试用例

### TC-RE-01：环境变量驱动的 HTTPS 加密监听在干净 Shell 下 `bifrost restart` 后保持存活

1. 在临时 `BIFROST_DATA_DIR` 下，携带环境变量 `BIFROST_HTTPS_LISTEN=127.0.0.1:<https_port>`、`BIFROST_HTTPS_NAME=127.0.0.1`、`BIFROST_DISABLE_TRAY=1`，执行：
   `bifrost start -d --host 127.0.0.1 -p <main_port> --access-mode whitelist --whitelist 127.0.0.1 --no-system-proxy --skip-cert-check --super-performance-mode --no-tray`
2. 检查 `<data_dir>/runtime.json` 与 `<data_dir>/runtime-env.json`：
   - `runtime.json` 包含 `"host": "127.0.0.1"`、`"env_configured_listeners": ["BIFROST_HTTPS_LISTEN"]`、`"access_mode": "whitelist"`、`"whitelist": ["127.0.0.1"]`、`"super_performance_mode": true`、`"no_tray": true`，且不含明文密钥。
   - `runtime-env.json` 权限为 `0600` 且以 `bifrost-local-secret:` 密文保存。
3. 验证 `127.0.0.1:<https_port>` 处于监听状态。
4. 清空当前 Shell 中所有 `BIFROST_HTTPS_*` 环境变量，仅保留 `BIFROST_DATA_DIR`，执行 `bifrost restart`。
5. 等待新 PID 就绪后验证：
   - 主进程 PID 已更换；
   - 主监听仍绑定 `127.0.0.1:<main_port>`（未漂移为 `0.0.0.0`）；
   - `127.0.0.1:<https_port>` 加密监听依然存活，`bifrost -p <main_port> account certificates` 仍返回该 `https` 监听器；
   - 正常 `bifrost stop` 后 `runtime-env.json` 与 `runtime.json` 均被清理。

### TC-RE-02：环境变量快照缺失时 `bifrost restart` 必须 fail-closed 拒绝重启

1. 按 TC-RE-01 启动携带 `BIFROST_HTTPS_LISTEN` 的 daemon。
2. 手动删除 `<data_dir>/runtime-env.json`（模拟环境无法恢复场景）。
3. 在未导出 `BIFROST_HTTPS_LISTEN` 的干净 Shell 中执行 `bifrost restart`。
4. 验证：
   - 命令返回非零退出码，错误信息明确指出缺失 `BIFROST_HTTPS_LISTEN`；
   - 原 daemon PID 保持存活且主监听、HTTPS 监听均未中断。

### TC-RE-03：systemd 托管模式下 `bifrost restart` 与 `bifrost upgrade` 不劫持服务

1. 在临时 `BIFROST_DATA_DIR` 下构造带有 `service_manager: { kind: "systemd", unit: "bifrost.service", user_scope: false }` 的 live runtime 记录（绑定存活进程 PID）。
2. 在无免密 `systemctl` 权限环境下执行 `bifrost restart`，验证命令报错提示 `sudo systemctl restart bifrost.service`，且原进程未被终止、未拉起野生 detached daemon。
3. 核对单测 `supervised_upgrade_restart_skips_different_binary_and_delegates_same_binary` 与 `upgrade_restart_preserves_env_and_refuses_when_listener_env_is_unrecoverable`：
   - 升级二进制路径与 systemd unit 运行路径不同时，跳过重启并保持原服务运行；
   - 路径一致时通过 `systemctl` 委托重启，权限不足时仅警告不杀原进程。
