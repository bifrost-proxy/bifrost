# Bifrost 发布和续发

## 正常发布

在 main 运行 [Release](../.github/workflows/release.yml) 选择版本增量，或推送已有版本的 v 开头 Tag。发布任务串行执行。手动升版时，工作流将 main 和 Tag 一次性推送，后续任务固定使用同一提交。

Ubuntu 只构建一次 Web 前端和一次桌面前端，分别保留 web/dist 和 web/dist-desktop。九个平台任务下载这两份资源。macOS 和 Windows 在 CLI 打包后把原编译结果复制给 Tauri，保留独立归档和签名检查。Apple Silicon 只需要分配一台机器。桌面打包出错时，重跑单位是整个目标平台。

[产物检查](../scripts/ci/release_assets.py) 要求七个 Unix 目标各有 tar.gz 和 tar.xz、两个 Windows 目标各有 zip，另有两个 DMG 和两个 MSI。逐一复算 SHA-256 并核对文件名，齐全后生成校验清单，加上 20 个安装包一起发布。Homebrew 直接使用核验结果。npm 按[分发设计](npm-distribution.md)核验已有包，预发布沿用 next 并跳过 Homebrew。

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
