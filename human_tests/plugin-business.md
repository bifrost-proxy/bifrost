# 插件独立业务入口

只在隔离回环服务和临时数据目录内使用合成身份。按[插件中心](plugin-center.md)初始化，凭据不进截图、命令历史或 URL。

## TC-APP-01 开发与家庭账本

从仓库根运行 `BIFROST_BIN="$PWD/target/debug/bifrost" bash e2e-tests/tests/test_plugin_family.sh`。服务启动前空目录生成 daily，校验及三条试跑通过。安装到隔离服务后实例可写读。核对 family 的 CLI、API、MCP 树一致，同级成员看不到对方流水。申请、独立审批、本人执行、并发和过期断言均通过。

## TC-APP-02 独立应用与撤权

1. 构建 web 与 CLI，在另一个临时库安装 examples/plugins/family，创建 demo 空间 home，按 plugin_family.py 的 setup 创建成员、家长，家长给孩子发放 12、7、4、9 分。仅在独立测试构建中暂时拦截管理 index 主包，验证结束恢复。
2. 普通浏览器直接访问 /_bifrost/apps/family/home/report。360 浅色登录后有余额 32 和折线。切换自定义卡片、刷新重新认证仍是卡片，切换明细。390 深色从 /_bifrost/apps/family 直达唯一实例。无水平溢出，请求不含管理入口、侧栏或桌面初始化。错误的插件名不得进入。恢复管理资源后 /_bifrost/plugins/home/book 仍可用。
3. 成员申请 2 分，家长批准，成员应仍见 32 分，执行后 30。无效凭据拒绝。再创建同空间实例 other，短链接只列有权实例。将 home 权限降为 browse 后申请入口消失，禁用 family 后业务卸载。
