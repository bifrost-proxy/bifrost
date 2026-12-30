# 远程CLI日志

验证目标：远程命令不依赖默认代理日志目录可写，诊断日志不污染stdout，远程资料仍使用BIFROST_REMOTE_DIR。

1. 使用独立临时用户目录和独立远程目录，默认用户路径设置为普通文件，使其子目录无法创建；执行remote job list。
2. 确认命令成功、stderr出现日志、stdout只有命令结果，远程目录产生调用端身份和密钥，没有logs目录。
3. 同样环境显式指定--log-output file，确认原有文件日志初始化错误仍返回失败。
4. 显式指定可写--log-dir，确认命令成功并产生文件日志。
5. 在目标BOE普通工具入口复测，不改变Worker、权限或全局数据目录；随后在第二个独立Runtime确认身份复用。真实设备调用需要已授权设备。

自动用例：crates/bifrost-cli/tests/remote_logging.rs。当前BOE仅完成发布版日志路径试验；修复二进制和跨Runtime共享须另行验证。
