# 插件集合权限的实际交互验证

使用[积分记录示例](../examples/plugins/policy/README.md)验证跨通道成员的读写边界与管理员策略展示。仅使用合成身份。

## 前置条件

使用当前工作树构建 Web 和 CLI。准备隔离服务与临时浏览器配置目录，不操作任何真实账号。

```bash
export BIFROST_DISABLE_TRAY=1 BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT=1
export BIFROST_DATA_DIR="$(mktemp -d ./.bifrost-e2e-policy-ui.XXXXXX)"
source e2e-tests/test_utils/process.sh
mark_e2e_data_root "$BIFROST_DATA_DIR"
export BIFROST_PLUGIN_PORT="$(allocate_free_port)"
test "$BIFROST_PLUGIN_PORT" != 9900 || exit 1
plugin() { ./target/debug/bifrost -p "$BIFROST_PLUGIN_PORT" plugin "$@" --json; }
export BIFROST_PLUGIN_TOKEN="$(plugin init | jq -er .token)"
./target/debug/bifrost start -p "$BIFROST_PLUGIN_PORT" --no-system-proxy --skip-cert-check --access-mode local_only >"$BIFROST_DATA_DIR/service.log" 2>&1 &
pid=$!
wait_for_http_ready "http://127.0.0.1:$BIFROST_PLUGIN_PORT/_bifrost/api/proxy/address"
```

按示例指南安装 policy 并创建 lab 实例，配置 reader 角色和 alex。为同一 alex 绑定合成 Provider red 和 blue，分别保管成员凭据。

## TC-PP-01 本人跨通道读写

1. 用 red 凭据调用 plugin run lab summary 取得 member。用管理员凭据为该 member 调用 award，delta 为 5，note 为 Reading，review 为 7。改用 red 凭据再次尝试 award，使用新的操作键。
2. 用 blue 凭据打开 `http://127.0.0.1:$BIFROST_PLUGIN_PORT/_bifrost/plugins`，选择 lab 的「打开实例」，查看积分、记录和表单。提交默认的 entry-0 备注 Finished a chapter。
3. 分别以 red 和管理员凭据执行 plugin run lab summary。

预期成员不能自行奖励，CLI 返回 403，Web 没有奖励表单。可见总分为 5，记录数为 1。red 看到更新后的备注且没有 review 字段，管理员查询的 revision 为 2，review 仍为 7。

## TC-PP-02 管理员检查声明规则

1. 执行 plugin records lab，核对 ledger 的 owner、rules、字段和索引。
2. 在亮色与暗色主题下分别刷新页面并使用管理员凭据进入插件中心。打开“管理”中的“数据集合”，选择 lab。

预期两种主题下均能读清策略。member 是归属字段，browse 仅可读本人 member、delta、note 且只能写 note，manage 可读写全部字段并删除记录。页面标记默认拒绝，并提示实例快照共享。

## 清理

锁定或关闭隔离浏览器，释放测试标签页。执行 `kill -INT "$pid"` 并等待该进程退出，确认临时端口已释放，仅删除本次创建的临时数据目录和浏览器配置。
