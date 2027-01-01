# 本人兑换与家长审批 / Redemption with independent approval

在隔离的本地实例中以 owner 安装。以下仅使用合成身份，假定已在环境中配置本地插件中心的 owner 凭据。请勿记录或转发凭据。

Install locally with the owner credential in the environment. Use synthetic identities and keep tokens private.

```sh
bifrost plugin install examples/plugins/approval
bifrost plugin create approval home --space demo
kid=$(bifrost plugin mount home --provider mock --member child --permissions browse,redeem | jq -er .token)
parent=$(bifrost plugin mount home --provider mock --member parent --permissions browse,review,manage | jq -er .token)
child() { BIFROST_PLUGIN_TOKEN="$kid" bifrost plugin "$@"; }
adult() { BIFROST_PLUGIN_TOKEN="$parent" bifrost plugin "$@"; }
quote=$(child approval preview home debit --input '{"units":2}' --key order-1)
echo "$quote" | jq .output
ticket=$(child approval request home debit --input '{"units":2}' --key order-1 --digest "$(echo "$quote" | jq -er .digest)" | jq -er .id)
adult approval list home
adult approval approve home "$ticket"
child approval execute home "$ticket"
child run home summary
adult approval undo home "$ticket"
child run home summary
unset kid parent
```

每个主体有 100 模拟积分。孩子只能申请扣减自己的正数积分，家长批准后余额仍为 100。孩子执行后余额为 98，家长追加补偿后恢复 100。点击插件中心的“业务审批”可查看申请及操作。待审可驳回或取消，批准后未执行可取消，超过 600 秒或实例版本变化请重新申请。详见[审批协议](../../../design/plugin-approval.md)。

Each member starts with 100 synthetic points. Approval alone keeps the balance at 100. The child executes the approved debit to reach 98. A parent can append a refund to restore 100. Open **Approvals** in the workspace to review requests. A pending request may be rejected or cancelled. An approved request can be cancelled until execution. Request again with a fresh key after 600 seconds or a revision change.
