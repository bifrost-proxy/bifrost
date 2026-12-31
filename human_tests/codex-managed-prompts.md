# Codex 管家与本地 Worker 的分层指令

在临时 HOME、CODEX_HOME 和数据目录运行真实 Bifrost CLI 和 Codex app-server。设置临时端口、`--no-system-proxy`、关闭托盘与自动登录。按 `test_im_gateway_prompt_passthrough.sh` 的方式注册本地模拟飞书提供商，Runner 指向 Codex app-server。将 Codex 模型配置到本机测试用 Responses 服务，记录测试消息并返回固定成功应答。在 Codex 配置中加入开发者指令标记，在 Runner 和渠道上配置不同标记。仅使用测试数据，结束后清理临时目录和进程。

## TC-01 管家首轮和续接

1. 通过 mock-inbound 向同一单聊发送两条不同消息，每次等待会话空闲。
2. 检查两次模型输入。开发者层均包含原配置和单份管家规则，用户内容与运行时路由不进入开发者层。两次新增消息都包含当前路由、身份、事件幂等键和新消息。第二次仍有会话历史，新增消息中没有首轮配置或固定管家规则。

## TC-02 Worker 首轮和续接

1. 在单独临时工作目录写入带标记的 AGENTS.md。通过 `agent spawn --silent --no-notify` 创建本地 Worker，等待完成，再通过 `agent send` 续接同一任务。
2. 检查两次模型输入。开发者层保留原配置和单份 Worker 规则，目录标记仅出现在 Worker 会话。第二次保留首轮历史，新增用户消息保留任务 ID、CLI 与本轮输入，不重复角色规则、任务名、工作目录或 Runner 配置。
