# 主动调用端共享目录

## 目的与边界

同一用户的多台云设备可以挂载同一 NAS 目录。A 完成一次授权后，只有空本地数据目录的 B 也能调用已配对的目标。目标端仍按原协议审批。共享范围只包含控制端身份和配对，账号登录、目标端身份、授权策略、任务历史、代理配置和流量都留在原来的数据目录。

## 路径和并发

- 未设置或为空/纯空白的 `BIFROST_REMOTE_DIR` 沿用本机数据目录。设置后要求绝对路径；目录不存在时按 `0700` 自动初始化（允许并发创建时的 `AlreadyExists` 竞争），创建或打开后通过 `symlink_metadata` 校验目标本身是真实目录（非软链）且 Unix 上无 `g+w`/`o+w`（`mode & 0o022 == 0`），不校验也不修改父目录权限。若路径非法、创建失败、目标非真实目录或已有目录权限不安全，输出包含路径和原因的 warning（同时写入 `tracing::warn!` 与去重后的 stderr），并平滑降级回默认 `data_dir()`（`~/.bifrost`），不阻断命令执行。建议使用挂载点下的私有子目录，避免卸载后留下同名空挂载点。
- 目录内的 `remote-device.key`、`remote-caller-identity.json`、`remote-connections.key` 和 `remote-connections.json` 组成同一个控制端。CLI、自动化命令及 IM 设备选择使用同一来源。切换目录不会搬迁旧记录。能读取该目录的主机均可使用其中的授权，撤销对所有主机生效。
- 使用现有 fs2 在独立的 `.bifrost-controller.lock` 上加排他锁。只在初始化身份或提交变更期间持锁，配对审批和网络调用期间释放。连接文件使用原有同目录临时文件原子替换。新增配对在锁内重新加载，刷新与清理只更新和调用时快照相符的行，保留其他机器刚写入的记录。损坏的 JSON 不作为空列表覆盖。
- NAS 需要支持跨主机文件锁、同目录原子替换和一致的文件权限映射。每台设备需要读写权限以便刷新授权。此方案不支持各自离线写入后再合并的同步盘。

## 验证与复查

1. 复核路径、私有文件和并发写入。运行 `cargo test -p bifrost-storage -p bifrost-cli shared_` 和管理端设备列表测试，检查缺失目录、并发初始化、旧快照与新配对冲突。
2. 复核 README、[真实场景](../human_tests/shared-controller.md) 和默认模式。运行 `bash e2e-tests/tests/test_remote_invoke_v5_session_refresh_e2e.sh` 验证两个独立数据目录复用配对、刷新并撤销。按 rust-project-validate 运行格式化、Clippy、构建与工作区测试，再用 `make coverage-changed` 检查变更行。
