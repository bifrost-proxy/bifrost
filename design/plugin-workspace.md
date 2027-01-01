# 插件业务入口

稳定地址为 `/_bifrost/apps/<pluginId>[/<instanceId>[/<viewId>]]`。插件 id、实例 id 和视图 id 是标识，title 是可改的显示名。管理发现入口 `/_bifrost/plugins` 保留原有实例、视图路由。插件中心可复制纯业务 URL，成员凭据不进链接或持久存储，刷新需重新提供，登录过程保留目标。显式实例按插件归属和有效授权同时筛选，短地址遇到多个可用实例要求选择。默认使用授权过滤后的首个视图。

Admin 同端口为 apps 路径返回独立 HTML。Vite 单独构建 app-assets，拒绝加载管理初始化、桌面和 Monaco 依赖。缺业务文件返回 404。浏览器外壳使用原有同源认证、HttpOnly 会话与 CSRF，仅加载必要的登录和插件接口。仅在进入实例后加载业务组件，图表与沙箱按视图加载。远端登录仍受管理服务的访问策略约束。此功能不提供对公网开放管理端的能力。

应用外壳提供标题、视图、业务审批与锁定。自定义布局和样式运行于不带 allow-same-origin 的 sandbox，CSP 禁止联网和加载外部资源。握手后的 MessagePort 只接受当前视图授权的动作与输入。外壳补实例、代次、修订和操作键，插件代码看不到会话、管理或成员凭据。每次调用由服务端重新授权。聚焦、操作后及定期查询目录，撤权或代次变化卸载旧视图。离线或超时关闭数据展示。

## 数据契约

`kind: tree` 绑定空输入 read，声明输出 tree 为 object。服务端 view 操作检查可见视图及代次，沿用插件动作服务、QuickJS 沙箱、按实例和成员限制的 host.db。输出经同一 Tree 校验，宿主使用图表、指标和表格组件直接呈现。Tree 中的交互仅代表视图状态。业务写操作必须使用绑定到真实动作的 form 或受限 sdk.run。申请经宿主试算和确认，审批由其他主体完成，执行权归申请人。授权受控任务仍使用已有 jobs 接口。

开发命令与试跑边界见[离线指南](../crates/bifrost-cli/src/commands/plugin/plugin-dev.md)，家庭账本见[示例](../examples/plugins/family/README.md)，浏览器实测步骤见[验收](../human_tests/plugin-business.md)。
