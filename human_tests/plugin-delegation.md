# 插件跨会话委托真实场景

采用 [插件中心的隔离启动方式](plugin-center.md)。仅用临时数据、动态端口与本地通知，不接入真实 IM。使用 async-lab 的实例 a，已经为一名合成成员授予 operate。参照 [任务委托测试](../crates/bifrost-admin/src/plugins/tests/delegation.rs) 的 manager_notification_can_be_revoked_after_drop，给 alert 开 3600 秒委托，让 Manager 提交一条本地通知并结束本轮。使用测试程序的临时 owner 凭据进入 Web。可在 [隔离脚本](../e2e-tests/tests/test_plugin_delegation.sh) 调用 undelegate 前暂停并改为手工执行，在脚本退出前完成两项检查。

## TC-PJD-01 管理者明确选择期限

亮色下打开管理中的“事件与异步任务”。核对 file 初始为仅当前会话，选择委托 1 小时，预览中应能看到任务期限 3600 秒、实例 a、资源 drafts/note.txt 及敏感任务仍须批准的提示。确认授权，用 jobs list 核对 file 对应的 delegate_seconds 为 3600。

## TC-PJD-02 撤销会话结束后的待审任务

暗色下重新进入任务页，核对 alert 仍为 pending、带有委托标识、成员摘要和到期时间。查看详情应有单次批准入口。关闭详情，选择撤销委托并确认。任务变为 cancelled，未投递。CLI 用撤销前取得的预览码尝试 approve 应被拒绝，jobs show 显示 revoked 为 true、attempts 为 0，audit 记录 job.undelegate，通知收件箱为空。关闭测试标签，退出临时服务并清理数据。
