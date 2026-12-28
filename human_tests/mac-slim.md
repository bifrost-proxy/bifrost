# macOS 轻量安装包与语音功能下线

使用临时数据目录、随机回环端口，禁用托盘与系统代理。无需导入真实模型或录音。

## TC-SLIM-01 镜像和签名

用 hdiutil 校验并只读挂载 ARM64 DMG，检查格式为 ULMO。对应用执行 codesign 深度严格验证和架构门禁，确认主程序、CLI、Computer Use Helper 的字符串表各不超过 4 MiB。执行 scripts/ci/test-macos-release-core-payload.sh 验证 Intel 测试镜像为 UDZO。

## TC-SLIM-02 命令行与服务

检查挂载包内 CLI 帮助，确认没有 ai 入口。旧 ai voice、ai asr 和隐藏转码命令均应返回未知命令。用该 CLI 启动服务，检查旧模型状态、任务、转写流、语音来源、监听流和语音流水线端点均返回 404。Worker 列表只保留 External CLI、IM、Remote Invoke、Remote Execution，临时目录中不创建模型数据。

## TC-SLIM-03 浏览器

用浏览器打开上述服务的工具箱、AI 首页和旧语音深链。工具箱保留八项，AI 首页只显示 IM、Agent 配置、Agent 管家与运行记录。旧路径回到 AI 首页，不触发语音 API。检查结束后停止临时进程并卸载镜像。
