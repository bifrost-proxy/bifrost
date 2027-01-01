# 独立应用登录与跨端审批

仅用临时数据目录和隔离回环服务。参见[应用契约](../design/plugin-p0.md)。不连接真实账号，邀请码与凭据不进入截图或 URL。

## TC-P0-01 手机登录

按照[家庭账本](plugin-business.md)初始化合成家长和孩子。用 space assign 预留一个尚未绑定的 child 成员。家长在插件中心用成员身份打开应用，进入登录管理生成一次码。另一个 360 宽浏览器直达 /_bifrost/apps/family/home/report，输入一次码。刷新后仍在原页，设备列表标记当前设备，退出后重用原码被拒绝。再从 390 宽深色插件中心进入家长应用，生成新邀请，关闭后管理页仅显示等待使用，不回显邀请码。

## TC-P0-02 权限边界

在隔离实例运行 BIFROST_BIN 指向当前 CLI 的 bash e2e-tests/tests/test_plugin_family.sh。核对不同成员、并发兑换、旧浏览器重用、跨站提交和撤销。用 cargo test -p bifrost-admin --lib --all-features -- plugins::tests::records 检查新包缺少范围不能校验或安装，已装旧定义保留数据。

## TC-P0-03 跨端确认

运行 cargo test -p bifrost-admin --lib --all-features -- plugin_reply。仅使用测试创建的回环 Provider。核对微信明确申请 2 分，飞书原卡同一操作者签名批准后 32 分，微信本人执行后 30 分。失败回执后重复操作和 Web 再次执行仍是 30。检查无权、篡改、过期、引用、多家庭、混合输入、未知投递与额度限制。真实模型选择、设备投递和公网回调需独立实机验收。
