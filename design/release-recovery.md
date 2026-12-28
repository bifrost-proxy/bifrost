# Bifrost 发布和续发

## 正常发布

在 main 运行 [Release](../.github/workflows/release.yml) 选择版本增量，或推送已有版本的 v 开头 Tag。发布任务串行执行。手动升版时，工作流将 main 和 Tag 一次性推送，后续任务固定使用同一提交。

Ubuntu 只构建一次 Web 前端和一次桌面前端，分别保留 web/dist 和 web/dist-desktop。五个 Linux 任务、两个 Windows 任务和一个 macOS 任务下载这两份资源，合计交付九个目标平台。macOS 和 Windows 在 CLI 打包后把原编译结果复制给 Tauri，保留独立归档和签名检查。

Release 的两个 macOS 目标共用一台 ARM64 构建机。先交叉编译、校验并上传 x86_64 产物，再构建、校验并上传 aarch64 产物。Intel DMG 使用 UDZO，Apple Silicon DMG 使用 ULMO。两次构建各自更新 Tauri sidecar，按目标隔离 CLI 和 DMG 目录及校验和。任一步失败都会阻止发布，重跑整个 macOS 任务会覆盖两套同名产物。普通 CI 仍按架构独立调度。

[产物检查](../scripts/ci/release_assets.py) 要求七个 Unix 目标各有 tar.gz 和 tar.xz、两个 Windows 目标各有 zip，另有两个 DMG 和两个 MSI。逐一复算 SHA-256 并核对文件名，齐全后生成校验清单，加上 20 个安装包一起发布。Homebrew 直接使用核验结果。npm 按[分发设计](npm-distribution.md)核验已有包，预发布沿用 next 并跳过 Homebrew。

## 选择 macOS 构建机

在 [Release → Run workflow](https://github.com/bifrost-proxy/bifrost/actions/workflows/release.yml) 选择 main，然后选择 **macOS 构建机**。默认的 `github-hosted` 和直接推送版本 Tag 都走 GitHub 的 `macos-15`。`self-hosted` 只允许从 main 手动发起。准备步骤在升版前拒绝其他分支的本机请求和非法选项。

选择本机前，先在 Apple Silicon Mac 安装 [Tart](https://tart.run/quick-start/)，并在仓库根目录运行 [启动脚本](../scripts/ci/macos-release-runner.sh)。脚本使用 8 核和 16 GiB 内存，首次下载 macOS 15 基础镜像约 26 GB，另需预留虚拟磁盘和编译空间。基础镜像提供虚拟机管理工具，打包使用 Command Line Tools 和 macOS SDK，无需安装完整 Xcode。

1. 首次运行 `bash scripts/ci/macos-release-runner.sh check`。在临时虚拟机内检查 macOS SDK、双架构编译、签名和官方 Runner 的 SHA-256 与版本，不注册。
2. 运行 `bash scripts/ci/macos-release-runner.sh manual`。打开 [仓库注册页](https://github.com/bifrost-proxy/bifrost/settings/actions/runners/new)，选 macOS / ARM64，在本机的隐藏输入提示中只粘贴 `--token` 后的一小时注册令牌。不要输入个人访问令牌。已有仓库 Runner 管理权限的 GitHub CLI 用户也可以用 `start` 自动申请注册令牌。长期令牌留在宿主机。
3. 看到 `Listening for Jobs` 且 [Runners](https://github.com/bifrost-proxy/bifrost/settings/actions/runners) 显示空闲后，在 Release 选择 `self-hosted`，保持终端运行和 Mac 唤醒。核对任务使用的 Runner 名称以 `bifrost-release-` 开头。四个标签 `self-hosted`、`macOS`、`ARM64`、`bifrost-release` 必须全部匹配。离线时任务会排队，可启动一台匹配的 Runner 接单，无须再次升版。
4. 一台虚拟机只接一个任务。任务结束后 Runner 自动注销，脚本删除临时克隆，保留 `bifrost-macos-base` 供下次使用。中途退出后如有离线记录，可在仓库 Runners 中移除。需要重跑同一轮本机打包时重新启动脚本。GitHub 的 Re-run 保留原提交和选择，旧版本的运行不能通过重跑切换构建机。

公开仓库的标签仅用于调度，无法限制其他工作流。仅在受信任发布期间运行，避免并行接收未经审核的 PR 任务。不要把个人账户、签名凭据或宿主机目录挂载给虚拟机。脚本关闭共享剪贴板、音频和 USB，使用默认 NAT，NAT 仍可能访问局域网，敏感环境请使用隔离网络。打包任务只读检出固定提交，发布权限留在 GitHub 托管的后续任务。普通 CI、Linux 和 Windows 不使用此 Runner。

## 失败处理

[Release recovery](../.github/workflows/release-recovery.yml) 在 Release 失败结束后检查最新一轮的任务和错误注解。仅当前端或平台构建全部失败项都有明确的 Runner 分配、断连或临时网络故障证据时自动重试。任务因未分配到机器显示 cancelled、整次运行显示 failure 时也能识别。整次手工取消、编译错误、缺少校验文件和发布错误都不自动重试。

按原运行的尝试次数最多自动重试三次，分别从最后一个失败任务结束起等待 5、15、30 分钟，其他平台在此期间的耗时计入等待。重试前再次核实最新运行、尝试次数、状态和 Tag 指向。

## 手动恢复

1. 在 Actions 的 Release 记录中找到原运行 ID，确认 Prepare Release 已成功，查看 Frontends 任务名里的 Tag 和提交。
2. 在 main 运行 Release recovery，填写原运行 ID 和 Tag。选择 `resume` 重跑失败任务及其下游。只剩 GitHub Release、Homebrew 或 npm 发布失败时可选 `publish-only`，有构建失败会拒绝该模式。
3. 回到原 Release 运行查看结果。恢复任务成功仅表示已请求重跑。不要为同一次失败再运行升版入口。

仅支持采用此流程的最新 Release，且原工作流和所需产物须仍可重跑和下载。准备阶段失败、Tag 被移动、更新的发布已经启动或产物过期时需人工核查。续发使用原提交和工作流，不能直接带入后续修复。已发布的 npm 同版本包与本次内容不一致时会阻止主包发布。

## 本地验证

使用 Python 3.11 以上以及 Node 22 运行以下检查。测试不会上传安装包或触发重跑。

```sh
python3 -m unittest discover -s scripts/ci/tests -p 'test_release*.py'
node --test scripts/ci/tests/npm-registry.test.mjs
actionlint .github/workflows/release*.yml
```
