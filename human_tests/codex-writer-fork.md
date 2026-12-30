# 微信恢复被占用的 Codex 会话

## TC-CWF-01 写锁冲突后保留上下文并续聊

1. 使用独立的临时 HOME、CODEX_HOME（临时 HOME 下的 `.codex`）和
   BIFROST_DATA_DIR（临时 HOME 下的 `.bifrost`）。构建调试版 Bifrost，在回环地址
   用空闲端口和 `--no-system-proxy` 启动。用本地 iLink 测试服务收发微信消息，
   只对测试进程启用 `BIFROST_E2E_ALLOW_WEIXIN_LOOPBACK_BASE_URL=1`。
2. 用真实 Codex app-server 创建线程 A，在本地 Responses 测试服务上完成一轮带
   唯一标记的问答。保持进程打开，记下 A 的 rollout 内容。微信 Provider 选择
   Codex app-server Runner，并使用同一临时 HOME 和工作目录。
3. 从测试微信用户发送 `/resume`、`/resume <A 的完整 ID>` 和一条普通消息。
   确认只收到一次切换提示和本轮答案。检查模型输入包含 A 的问题标记与回答，
   会话状态的 `externalThreadId` 已改为不同的 B。
4. 再发一条普通消息。确认仍使用 B、包含上轮答案、不再提示切换。两条普通消息
   共触发两次模型请求，A 的 rollout 逐字节不变，原进程仍可用。
5. 分别用 `progress_card` 和 `final_reply` 执行以上流程。结束测试进程并删除临时目录。
