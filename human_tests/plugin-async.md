# 插件事件与异步任务真实场景

采用 [插件中心](plugin-center.md) 的临时数据目录、本次构建、动态端口、托盘与登录保护、仅本机访问和禁用系统代理启动参数。首次初始化后只使用临时管理凭据。安装 examples/plugins/studio，创建实例 a，Space 为 demo。以下命令采用 [插件开发指南](../examples/plugins/README.md) 的 plugin 函数。全程使用合成色样。

## TC-PAJ-01 默认拒绝、预览与订阅

1. 执行 `plugin jobs list a`，确认 swatchEvent 未授权。执行 `plugin run a announce --key a1 --input '{"name":"Iris","color":"#7766CC"}'`，预期拒绝，palette 版本仍为 0。
2. 在亮色主题打开插件中心并进入管理面板的“事件与异步任务”，预览 swatchEvent，核对当前实例 a、动作 announce 和资源 swatch.added，确认授权。
3. 在事件页签选择 swatch.added 和 onSwatch 后订阅。执行 `plugin events list a`，应有唯一对应关系。

## TC-PAJ-02 回执、消费和撤权

1. 重复两次 TC-PAJ-01 的 announce 请求，确认返回同一个 jobs[0]。执行 `plugin jobs show a <任务ID>`，状态最终为 succeeded，palette 只有一条 Iris。
2. 切换暗色主题，确认任务页可读、显示成功状态和尝试数，可查看结果。取消订阅，在能力页撤权。
3. 用新键 a2 再次发起 announce，应拒绝，palette 仍只有一个色样。锁定页面并清理本次进程、临时目录和测试标签页。
