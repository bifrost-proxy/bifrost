# CLI 升级目录权限

## TC-CUP-01 手动安装目录不可写

在 Linux 或 macOS 使用普通用户执行。脚本复制 CLI 到临时版本目录，设置目录权限为 0555，使用独立数据目录和本地升级参数。Linux 通过软链接启动，模拟系统级安装。若当前用户能绕过权限限制，需切换到普通用户再验证。

```bash
SKIP_FRONTEND_BUILD=1 cargo build -p bifrost-cli --bin bifrost
bash e2e-tests/tests/test_upgrade_permissions.sh
```

确认 `bifrost update` 非零退出，报错包含安装路径、写入权限要求和联系安装者的建议。没有读取升级包、替换文件或重试 musl。原程序内容不变，安装目录没有新增文件。测试结束后临时目录自动清理。
