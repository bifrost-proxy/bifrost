# 插件身份与 Skills 真实场景

使用本地编译 CLI、浏览器和虚构的账号 ID 验证空间授权及按需加载。按[插件中心准备步骤](plugin-center.md)构建 Web 与 CLI，使用独立临时数据目录、空闲端口、禁用托盘和自动登录的环境变量、local_only 和 --no-system-proxy。使用空白浏览器配置。执行 plugin init 保存本次测试的管理凭据，不记录凭据或挑战值。

## TC-PI-01 跨通道本人记录

1. 按[使用指南](../examples/plugins/identity.md)安装 studio、notebook，创建 demo 空间的 lab 和 notes，配置 editor 并将 alex 的 sample-a / member-a、sample-b / member-b 分别预览和确认。另执行 `plugin create studio private --space blue`。
2. 使用第一个成员凭据执行 `plugin run notes save --key blue-1 --input '{"text":"Review blue"}'`。第二个凭据重试同一请求，再执行 `plugin run notes mine`。预期两次写入均为 revision 1，第二个账号读到 Review blue。
3. 使用第二个成员凭据执行 `plugin skills private` 和 `plugin space list`，均应返回 403。

## TC-PI-02 管理界面和绑定预览

1. 在亮色主题访问本次服务的 `/_bifrost/plugins/lab/desk`，使用管理凭据进入「管理 → 空间权限与身份」，选择 demo。确认 editor 的两个授权与 alex 的两个绑定可见。
2. 选择绑定通道身份，在 alex 下输入 sample-c 与 member-c，点击预览。核对空间、成员、Provider、账号及确认警告。先取消，CLI 的 `plugin space list` 仍只有两个绑定。再次预览并确认，应弹出成员凭据。关闭弹窗后确认列表有三个绑定，页面中不再显示凭据。

## TC-PI-03 技能和撤权

1. 使用第一个成员凭据打开 lab，在亮色主题点击 Skills。确认列出两个技能和非可信提示。打开 skills/painting/workflows/add.md，显示纯文本说明。
2. 管理员执行 `plugin space override demo alex lab --permissions browse`。等待页面刷新，先前文档应关闭。切换暗色并重新打开 Skills，只能看到 palette-guide。打开 skills/references/fields.md 应显示字段说明。第二个凭据直接请求写入技能文件时应得到 403。
3. 管理员执行 `plugin space override demo alex lab --deny`。等待最多十秒，页面应显示实例不可用或授权已撤销。成员仍能读取自己的 notes。

## 清理

关闭测试标签及独立浏览器，按 PID 停止测试服务，确认端口已释放。删除本次临时数据目录和凭据。
