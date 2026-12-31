# Codex 管家与本地 Worker 的分层指令

在临时 HOME、CODEX_HOME 和数据目录运行真实 Bifrost CLI 和 Codex app-server。设置临时端口、`--no-system-proxy`、关闭托盘与自动登录。按 `test_im_gateway_prompt_passthrough.sh` 的方式注册本地模拟飞书提供商，Runner 指向 Codex app-server。将 Codex 模型配置到本机测试用 Responses 服务，记录测试消息并返回固定成功应答。在 Codex 配置中加入开发者指令标记，在 Runner 和渠道上配置不同标记。仅使用测试数据，结束后清理临时目录和进程。

## TC-01 管家首轮和续接

1. 通过 mock-inbound 向同一单聊发送两条不同消息，每次等待会话空闲。
2. 检查两次模型输入。开发者层均包含原配置、管理员的基础及开发者指令和单份管家规则，用户偏好、Runner 说明、正文与路由不进入开发者层。两次新增消息都包含当前路由、source=user、caller=owner 和分隔后的正文。第二次仍有会话历史，新增消息中没有首轮配置、CLI 路径、事件幂等键或固定管家规则。

## TC-02 Worker 首轮和续接

1. 在单独临时工作目录写入带标记的 AGENTS.md。通过 `agent spawn --silent --no-notify` 创建本地 Worker，等待完成，再通过 `agent send` 续接同一任务。
2. 检查两次模型输入。开发者层保留原配置和单份 Worker 规则，目录标记仅出现在 Worker 会话。第二次保留首轮历史，无附件时新增用户消息只有本轮输入。

## TC-03 Worker 回调

1. 在同一管家会话下再次创建本地 Worker，使用 `--silent` 并开启完成通知。等待 Worker 完成并触发管家回调。
2. 检查回调模型输入。新增消息带有 `source=worker_callback` 和 `caller=none`，不把接收通知的 Owner 当作发起者。Worker 输出不进入开发者层。

## TC-04 按轮次读取 Worker 结果

1. 让 TC-03 的 Worker 首轮返回超过 600 个字符的中英文或 emoji 混合结果，在末尾放入独特的交付信息。收到回调后续接同一 Worker，返回短文本。
2. 核对两次回调有不同的 resultId。首轮 preview 只有前 600 个字符且 truncated 为 true，第二轮包含完整短文本且 truncated 为 false。管家开发者指令中有按轮读取的规则。
3. 第二次回调后，用 `bifrost agent result <worker> --run <resultId>` 分别读取两轮，逐字对照原文。首轮加 `--offset 600 --limit 5` 和 `--offset 605`，拼接预览及两段内容后应还原首轮结果。
4. 换成其他 Worker 或不存在的轮次应返回 404，省略 --run 应被拒绝，均不能回退到最新结果。
