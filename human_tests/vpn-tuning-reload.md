# VPN 隧道配置等长编辑回归

## TC-TUNING-01 轮询、保存与重启

在隔离来宾使用独立的 `BIFROST_DATA_DIR`、本地空闲端口和 `--no-system-proxy` 启动测试实例。下列 API 使用 `/_bifrost/api` 前缀。只修改测试目录内的 `config.toml`。

1. GET `/config/vpn/tunnel`，以当前值作为 `expected`，PUT 同一路径将 `changes.udp_max_flows` 设为 257。记录配置文件的大小、修改时间和原始内容。
2. 将文件中该值改为 512，恢复原修改时间，确认大小和时间均未改变。等待超过两秒，再 GET 应读到 512。
3. 同样改为无效的 `bad`，再次等待轮询。GET 应保留 512。
4. 从第一步的原始内容生成值为 768 的文件，仍保持大小和时间不变。立即 PUT `/config/server` 将 `timeout_secs` 设为 45。确认 API 和磁盘上的隧道值都是 768。
5. 用原测试目录重启实例，确认 GET 仍返回 768。停止测试进程并清理目录。
