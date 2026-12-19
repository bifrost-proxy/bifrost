# 客户端进程识别与全局开关

在 macOS 构建包含最新 WebUI 的 CLI，安装 Microsoft Edge，并在 web 目录安装前端依赖。从仓库根目录运行下面的完整流程。脚本实际操作 CLI、回环代理、HTTP 测试站、诊断接口和独立 Edge 窗口。使用随机端口和临时数据，不修改系统代理和日常浏览器配置。

```bash
output="$(mktemp -d)"
BIFROST_BIN="$PWD/target/release/bifrost" python3 -Bu e2e-tests/tests/test_process_attribution.py --edge "$output"
```

检查脚本输出和截图。以下每项均应通过。

| 用例 | 操作 | 预期 |
| --- | --- | --- |
| PI-01 | 用 CLI 设为 `policy-only`，写入 `enable://processInfo`，修改默认值为 `full` 后移除指令。再反向执行一轮 | `config get` 返回默认值。`config show --section traffic --json` 与 API 的生效值一致，来源依次为 settings、rule、rule、settings |
| PI-02 | 复用一条 HTTP 连接请求不同路径，在每次切换后另建 CONNECT 和 SOCKS5 连接，核对字节和解析计数 | 开启后 HTTP 显示实际发起进程，关闭后不带旧 PID 和应用名。无应用列表时，关闭后两个隧道不发起可选查询 |
| PI-03 | 校验无值、带域名、带星号、未知能力、普通规则缺少匹配器及非法默认值。测试相反指令、混合能力和两个文件重排，停用后重启、启用、删除 | 非法输入被拒绝。每个能力最后一条有效声明胜出。停用和删除露出前一层，顺序跨重启保留 |
| PI-04 | 重启、重置默认值，依次叠加环境变量、启动选项、`--rules`、`--rules-file` 和保存的规则。在 `policy-only` 下启用 TLS 应用排除列表 | 按优先级生效，移除后回退，临时覆盖不写入长期默认。CONNECT 必要查询仍在 |
| PI-05 | Edge 浅色主题进入设置的性能页，关闭默认值。在规则页输入空值和带星号的写法并尝试保存，再接受 `enable://pro` 候选，悬停并保存。回到设置，开启默认值，再移除指令 | 无效保存返回 422 且原规则没变，错误提示不要求匹配器。补全和悬浮说明正确。开关显示默认值，实际模式来自规则，移除后来源为设置 |
| PI-06 | Edge 深色主题重复 PI-05 的反向操作，改用 `disable://processInfo`。最后重启并通过 CLI 确认 | 深色下可读，覆盖默认开启，修改默认后规则仍优先。删除后实际值为 `policy-only`，重启后默认仍关闭 |
