# macOS 轻量 Computer Use Helper

在交互式 macOS 会话的仓库根目录执行，使用临时目录和临时签名。无需授予或重置系统权限。

## TC-LH-01 签名安装与升级

1. 运行 `APPLE_SIGNING_IDENTITY=- cargo test --locked --release -p bifrost-automation --test cua_helper_binary -- --include-ignored --nocapture`。
2. 检查打包脚本拒绝把普通 sidecar 当作 Helper，随后独立程序打包成功。随包副本和受管副本均通过严格签名校验，受管程序小于 16 MiB。
3. 确认两个测试均通过。用文件作为数据目录时启动失败。正常安装后通过 Launch Services 在含空格的隔离目录启动，真实 ping 返回原 bundle ID、协议和三项权限状态。兼容升级复用原文件，退出后端点消失。

## TC-LH-02 打包回归

1. 运行 `bash e2e-tests/tests/test_macos_desktop_architecture_gate.sh`。确认允许包含目标架构的程序，同时拒绝 Helper 缺失、架构错误或大于 16 MiB 的情况。
2. 复制一份含旧 Helper 的已安装应用到两个临时目录。保留对照组。对实验组使用 `scripts/package-cua-helper-app.sh`，输入上一步编译的 release/bifrost-cua-helper 和应用内 Contents/Helpers。
3. 对两组分别运行 `scripts/resign-macos-app.sh` 和 `scripts/package-macos-dmg.sh`。检查实验组大小低于对照组，并运行 `scripts/ci/check-macos-release-core-payload.sh` 检查实验组 DMG。不得修改已安装应用。
