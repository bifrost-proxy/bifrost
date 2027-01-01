# 插件独立业务入口

只在隔离回环服务和临时数据目录内使用合成身份。按[插件中心](plugin-center.md)初始化，凭据不进截图、命令历史或 URL。

## TC-APP-01 开发与家庭账本

从仓库根运行 `BIFROST_BIN="$PWD/target/debug/bifrost" bash e2e-tests/tests/test_plugin_family.sh`。服务启动前空目录生成 daily，校验及三条试跑通过。安装到隔离服务后实例可写读。核对 family 的 CLI、API、MCP 树一致，同级成员看不到对方流水。申请、独立审批、本人执行、并发和过期断言均通过。

## TC-APP-02 独立应用与撤权

1. 构建 web 与 CLI，在另一个临时库安装 examples/plugins/family，创建 demo 空间 home，按 plugin_family.py 的 setup 创建成员、家长，家长给孩子发放 12、7、4、9 分。仅在独立测试构建中暂时拦截管理 index 主包，验证结束恢复。
2. 普通浏览器直接访问 /_bifrost/apps/family/home/report。360 浅色登录后有余额 32 和折线。切换自定义卡片、刷新重新认证仍是卡片，切换明细。390 深色从 /_bifrost/apps/family 直达唯一实例。无水平溢出，请求不含管理入口、侧栏或桌面初始化。错误的插件名不得进入。恢复管理资源后 /_bifrost/plugins/home/book 仍可用。
3. 成员申请 2 分，家长批准，成员应仍见 32 分，执行后 30。无效凭据拒绝。再创建同空间实例 other，短链接只列有权实例。将 home 权限降为 browse 后申请入口消失，禁用 family 后业务卸载。

## TC-APP-03 私聊交付边界

用临时目录运行 `cargo test -p bifrost-admin --all-features --lib -- plugin_reply`。设置 BIFROST_TEST_PLUGIN_PNG、BIFROST_TEST_PLUGIN_CARD 为临时输出文件，要求本机中文字体可用。只使用测试内的回环模拟服务。核对收件人来自原消息，群聊不投递，同一成员网页及 Manager 交替记两笔 7 分并重放，余额 14。打开解码的微信 PNG 并检查飞书 JSON，核对两笔明细、图表和数值。检查额度不足改文字、明确拒绝与未知结果、过期、跨身份及撤权结果。此用例不接真实模型或 IM 账户。

## TC-APP-04 受控的动态 SVG

1. 在上述回环服务另装 monthly 合成示例，创建 sample 实例并授予测试成员 read。对家庭 report 和 monthly report 分别以 360 浅色和 390 深色打开。检查标准视图，点击“动态 SVG”。用 SVG 暂停和定位能力观察 0、0.42、2 秒画面。家庭最近四笔应按顺序连线，月报必须标明演示且柱形期末值准确。检查跳至结果后不含 animate，重播重新启动，保存当前页的文件可独立解析。
2. 在临时插件中返回 90 行带序号表格、长中文标签、正负极值和含两个文字分支的 tabs。遍历每页，逐行确认顺序、表头和边界。切换标准视图中的分支再导出，只能包含当前内容。让另一个查询返回含 SVG 标签的无效文本，应拒绝。将偏好媒体查询模拟为减少动态，确认图中无动画、内容完整。禁止修改宿主机系统设置。
