# IM 分层投递与微信会话保护

只使用独立临时数据目录、debug CLI、随机回环端口和假凭据。禁用系统代理，不连接真实微信或飞书，不复用现有服务。准备 `SKIP_FRONTEND_BUILD=1 cargo build --bin bifrost`，设置 `BIFROST_BIN="$PWD/target/debug/bifrost"`、`SKIP_BUILD=true`。每个脚本自动清理自己的进程与目录。

## IM-D01 命令行与格式

1. 运行 `"$BIFROST_BIN" im send --help`，核对文件、图文、音视频、引用、原生强制和状态参数。尝试只提供 `--progress start --task-id job --run-id r`，在本地拒绝缺少工具标识的调用。
2. 分别执行 `bash e2e-tests/tests/test_weixin_provider_e2e.sh` 和 `WEIXIN_E2E_MODE=manager bash e2e-tests/tests/test_weixin_provider_e2e.sh`，核对 CLI 和 mock 收到的消息。顺序保持，图片 2、文件和音频 4、视频 5。链接换行可读，卡片仅显示公开内容。强制原生 post 失败。
3. 检查同一脚本的进度和余量断言。管家和直接模式下，工具运行 6.2 秒，Typing 开始、续期、结束。首次 sendmessage 必须是最终回答，显式发送三份附件后 attempts 为 4，待发和工具预留均为 0。再显式发送 running，核对任务号与轮次。相同任务、轮次和工具标识的显式开始和失败收尾使用 11/12，重复结束失败。测试窗口设为 18，16 次后两个主动文本延期，待发为 2，最后两次保留，能力输出不含上下文。

## IM-D02 进度、决策与恢复

1. 运行 `cargo test -p bifrost-admin --lib delivery_policy`。主任务和两个 Worker 并发超过 5 秒时，内部保留三个活动任务及工具阶段，最后一个停止时才取消 Typing。无 ticket 的直接模式也要跨过 5 秒且有工具调用。两种场景在结果前都要核对 sendmessage、attempts 增量、待发数均为 0，随后核对结果正文和实际发送次数。忙时消息保留队列，不发确认。运行中、空白及 NO_ACTION 的本地 Worker 回调不占用次数。检查取消和换轮收尾、同一内容只发一次、回调带任务号及可复制命令，错误收件人和换绑不能回答。
2. 检查并发和恢复用例。重启后额度不重置，重复或合成事件不触发补发。明确限流后不继续拆分，prepare failed 不封窗，下一次真实入站补发未确认部分。已有自定义 AGENTS.md 保持原样。

## IM-D03 兼容性

1. 执行 `bash e2e-tests/tests/test_im_outbound_send_e2e.sh`，检查安装后的技能参考页和假飞书 OpenAPI。确认卡片、图文、幂等与混合回执正常。
2. 执行 `bash e2e-tests/tests/test_im_gateway_prompt_passthrough.sh`，检查运行时附件与命令帮助透传。执行 `cargo test -p bifrost-admin --lib im_gateway::`，核对飞书多任务进度卡、跨轮锚点、线程和选项回归。

## 未验证项

真实客户端界面、原生工具事件可见性与计费、实际限额、媒体播放、服务端幂等均未验证。这里的请求计数只用于验证本地策略。
