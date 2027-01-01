# 用同一套动作查看不同成员的积分

[积分记录](manifest.json)展示宿主如何根据当前成员限制行和字段。[脚本](main.js)中的 summary 直接查询整个集合。普通成员得到本人的总分和最近 20 条记录，能修改本人备注，看不到 review。管理者可以给指定成员加分并查看所有记录。这个示例只演示集合授权，不提供审批和兑换。

## 在隔离实例中试用

按[安装指南](../README.md)准备本机测试服务和管理员凭据。以下命令使用合成身份，假设已配置测试服务端口及 BIFROST_PLUGIN_TOKEN。仅在确认两个通道属于同一个人后再绑定。不要分享 token。

```sh
plugin() { bifrost -p "$BIFROST_PLUGIN_PORT" plugin "$@" --json; }
plugin install examples/plugins/policy
plugin create policy lab --space demo
plugin records lab
plugin space role demo reader policy --permissions browse
plugin space assign demo alex reader
challenge="$(plugin space bind demo alex --provider red --member test | jq -er .challenge)"
reader="$(plugin space confirm "$challenge" | jq -er .token)"
member="$(BIFROST_PLUGIN_TOKEN="$reader" plugin run lab summary | jq -er .output.member)"
input="$(jq -cn --arg member "$member" '{member:$member,delta:5,note:"Reading",review:7}')"
plugin run lab award --input "$input" --key reading-1
BIFROST_PLUGIN_TOKEN="$reader" plugin describe lab | jq .record_access
BIFROST_PLUGIN_TOKEN="$reader" plugin run lab annotate --input '{"id":"entry-0","note":"Finished"}' --key note-1
plugin run lab summary
```

最后两次调用中，成员回执的 entry 不含 review，管理员查询仍能看到 review 为 7。Web 管理抽屉的“数据集合”列出完整规则，对应管理员 API `{"op":"records","instance":"lab"}`。成员通过 CLI 或 MCP 的 describe 查看受保护集合的有效范围，own 包含 all 权限。动作能否执行另受动作权限和读写模式限制。

## 如何声明

```json
{
  "owner": "member",
  "rules": [
    { "permission": "browse", "scope": "own", "read": ["member", "delta", "note"], "write": ["note"] },
    { "permission": "manage", "scope": "all", "read": ["member", "delta", "note", "review"], "write": ["member", "delta", "note", "review"], "remove": true }
  ]
}
```

把这个对象作为集合的 policy 属性。owner 指向保存 host.context.member 的字符串字段。每个集合最多 64 条规则，权限必须在清单内声明。规则按当前主体具备的权限合并，未授权的字段及删除操作默认拒绝。中心管理员拥有完整权限。这里 browse 只能修改本人备注，缺少写入必填字段的权限，因此无法自己加分。

- insert 可省略归属字段，由宿主填入本人。代其他成员新增行需具备全部记录范围的相应写权。请核对来自目标成员的实例标识，不能把用户昵称作为归属。
- update 接收可写字段补丁，归属不能改变。get 对不可见记录返回 null。过滤和聚合只能使用有权读取的字段。字段只对本人可读时，相应条件只统计本人记录。任何拒绝都会使本次记录操作所在的动作整体失败。
- 新包必须声明 policy 或显式 `"shared": true`。仅旧库保留缺省共享语义。旧版快照 host.get、host.set 也是共享的，切勿复制私有字段到快照、公共表、记录 ID 或事件。集合规则不会自动保护复制出去的数据。
- 调整权限后应重新 describe 和分页。持有旧回执的操作键在有效权限变化后可能冲突，先核实原操作结果。升级放宽策略需要审阅并指定 --confirm-permissions，旧授权会被撤销。已存数据的共享集合不能直接改作受保护集合，请新建集合并核实每条归属后迁入。

完整判定与风险说明见[集合授权设计](../../../design/plugin-policy.md)。
