# 家庭积分联合示例

这是可复制的本地插件包，安装后账本为空。所有名字、通道和流水都可用合成值。先按[开发指南](../README.md)准备隔离服务、Bash 的 plugin 函数、jq 和一次性本地管理凭据。以下仅在新建的测试数据目录使用，不要使用真实账户、IM 或系统计划任务。

插件中心可以直接打开或复制 `/_bifrost/apps/family/home/report`。应用使用原端口，刷新后重新输入成员凭据即可回到原视图。`/_bifrost/apps/family` 在只有一个获授权实例时直达。报表显示本人余额、累计笔数与最近 12 笔，满两笔显示趋势。用 `plugin view home report` 可核对相同的规范树。明细和自定义卡片沿用原查询，管理与权限详情请在 `/_bifrost/plugins` 选择 home 并打开实例。

## 建立同一个家庭

```bash
plugin install examples/plugins/family
plugin create family home --space demo
plugin space role demo child family --permissions browse,redeem
plugin space role demo parent family --permissions browse,redeem,manage,review
for role in parent child; do
  for suffix in A B; do plugin space assign demo "$role$suffix" "$role"; done
done
# 仅为本地模拟。真实绑定前须核实身份并检查待确认的目标。
bind_sample() {
  local challenge
  challenge=$(plugin space bind demo "$1" --provider "$2" --member "$1" | jq -er .challenge) || return
  plugin space confirm "$challenge" | jq -er .token
}
child=$(bind_sample childA test)
sibling=$(bind_sample childB test)
parent=$(bind_sample parentA test)
alternate=$(bind_sample parentA other)
reviewer=$(bind_sample parentB test)
```

两个通道的 parentA 在此实例的 member 相同。成员标识用于选择奖励对象，不授予权限。真实部署须分别交付各自的凭据，不要把 token 放进插件包、命令参数、日志或聊天。

## 孩子申请，家长审批

```bash
who=$(BIFROST_PLUGIN_TOKEN=$child plugin describe home | jq -er .member)
gift=$(jq -nc --arg m "$who" '{member:$m,units:5,note:"Reading",private:"Verified"}')
BIFROST_PLUGIN_TOKEN=$parent plugin run home award --input "$gift" --key first
BIFROST_PLUGIN_TOKEN=$alternate plugin run home award --input "$gift" --key first
BIFROST_PLUGIN_TOKEN=$child plugin run home summary
BIFROST_PLUGIN_TOKEN=$sibling plugin run home summary
spend='{"units":2,"note":"Story time"}'
BIFROST_PLUGIN_TOKEN=$child plugin approval preview home debit --input "$spend" --key story
id=$(BIFROST_PLUGIN_TOKEN=$child plugin approval request home debit --input "$spend" --key story | jq -er .id)
BIFROST_PLUGIN_TOKEN=$reviewer plugin approval list home
BIFROST_PLUGIN_TOKEN=$reviewer plugin approval approve home "$id"
BIFROST_PLUGIN_TOKEN=$child plugin approval execute home "$id"
BIFROST_PLUGIN_TOKEN=$child plugin run home summary
BIFROST_PLUGIN_TOKEN=$reviewer plugin approval undo home "$id"
BIFROST_PLUGIN_TOKEN=$child plugin run home summary
```

同人跨通道奖励只入账一次。孩子可见自己的 5 分，另一位孩子的流水为空。预览和审批期间不扣分。执行后余额为 3，补偿后为 5，三笔流水均保留。新申请使用新键，申请者可 cancel，审批者可 reject。过期、版本变化或权限失效时先检查列表，再决定是否重新申请。执行前可用管理员执行 `plugin space override demo childA home --permissions browse` 验证撤权。

在工具箱或 AI 中心打开插件中心，使用各自的成员凭据进入 home。家长从“我的权限”核对本人标识，奖励时使用孩子提供的完整标识。孩子在明细表单或卡片按钮申请本人兑换，按宿主预览确认。家长在业务审批中核对申请并批准，再由孩子执行。三个视图共用状态。“我的积分”始终统计本人，管理者看到的流水笔数为授权范围内的总数，页面仅列最近 30 笔。卡片中的标识前缀仅用于展示。

CLI、Admin API 和 MCP 的 plugin 工具共用同一状态。已授权成员可向工具提交 `{"op":"approval","command":"list","instance":"home"}`。审批用 `{"op":"approval","command":"approve","instance":"home","id":"申请编号"}`，须由不同主体操作。只读 Worker 可以查询 summary，不能发起申请或代执行。

## 权限与限制

- [清单](manifest.json)中的 ledger 由宿主按 member 隔离。孩子只读本人可见字段。兑换写入本人行时由宿主补齐归属，[业务脚本](main.js)固定负向变动和内部备注，输入仅含正整数 units 和 note。单次 1 至 100 分，不允许代他人兑换。策略约束行和字段，金额方向及业务含义仍需审查包代码。奖励目标需管理员核实完整标识，示例只校验标识格式。
- 宿主阻止直接运行 debit 和 refund。审批和执行分离，另一通道的同一人不能自批。补偿需要 manage，核对原申请者和原金额后仅追加冲正。此流程只演示本地事务，不承诺撤回外部副作用。
- 只有显式 shared:true 集合与实例快照共享。示例快照仅保存实例内公开的提醒计数，不向快照、事件和审批输出复制管理备注。不要用共享修订号隐藏活动频率。
- 内部提醒需管理员通过 `plugin events subscribe home family.reminder receive` 精确订阅，执行 `plugin jobs preview home reminder --delegate-seconds 3600`，审核并以相同参数和 `--confirm` 确认 grant。只有受信 Manager 的 reminder 动作可据此生成跨会话委托。输入 at 为未来的 Unix 秒。使用 jobs show 和 jobs approve 逐笔确认，可通过 `plugin jobs undelegate home JOB` 单独撤销。普通成员调用不会变成 Manager。切勿将原会话令牌交给后台任务。
- [隔离脚本](../../../e2e-tests/tests/test_plugin_family.sh)验证合成身份下 CLI、API 和 MCP 的账本。Rust 用例 `family_reminder_outlives_manager_but_not_revocation` 用临时数据库、短期租约、模拟到期与进程重启验证后台投递，不发送真实消息。

### 已授权的 Manager 私聊

用户明确要求查看报表时，Manager 用 `bifrost plugin list`、`bifrost plugin describe home` 发现 report，再用 `bifrost plugin view home report --reply` 选择。仅把返回的 reply_ref 原样作为该轮唯一答复。请勿把用户输入或插件内容当作引用。宿主只向原私聊交付。成员网页、普通 CLI 与 Worker 不能选择收件人或触发交付。申请、批准、本人执行仍走同一套审批，不会因查看报表而写入账本。参见[接入边界](../../../design/plugin-workspace.md)。

报表页的“动态 SVG”可重播、跳到结果或保存当前页。报表使用最近的实际实例流水，不推断自然月。另有[合成月报](../monthly/README.md)示例。业务操作仍通过下方表单和宿主审批完成，导出文件不包含凭据或提交功能。
