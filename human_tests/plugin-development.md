# 插件开发与报表配对

使用测试构建、合成成员、空临时目录和回环随机端口，不启用系统代理或外发。仅操作本次新建的标签。参考[阅读记录](../examples/plugins/reading/README.md)。

## TC-DEV-01 需求到包
用 dev new --request 生成阅读记录，检查并试跑。在 tests.json 故意将第 2 项 saved 设为 false，确认非零退出且报告指出 case 2、record、期望和实际值。改回 true，确认 3 项通过。运行 test_plugin_family.sh，核对八类预览、家庭回归、独立成员、旧代次与撤权。

## TC-DEV-02 配对与交互
隔离实例 desk 的 browse,log 成员进入 /_bifrost/apps/reading/desk。在亮色桌面用 React 记录 North Star 15 分钟。切换报表查看同一笔记录，在暗色手机宽度通过表单再记 10 分钟。核对 CLI 查询两个视图均为 25 分钟，SVG 只导出报表。撤销挂载，轮询后页面不再展示数据。

## TC-DEV-03 开发预览
打开 /_bifrost/view-preview 的组件能力面板，检查版本和 Table 限制，切换 Plot，核对 CLI 按通道查询与 Web 一致。检查亮暗主题和窄屏可读性。结束测试后关闭新标签，停止隔离进程，删除临时数据。
