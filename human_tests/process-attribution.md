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

## Mac mini 同机 ABBA 复核

使用同一工具链、同一编译参数、独立工作目录，分别对基准与候选提交构建 release。记录两个完整 SHA、系统版本、架构和 `shasum -a 256`。关闭其他压测，保持相同电源模式。脚本只开临时本地代理，不修改系统代理、证书或 DNS。

```bash
set -o pipefail
python3 -Bu human_tests/process_attribution_abba.py "$BASE_BIN" "$CANDIDATE_BIN" -n 100 | tee "$OUT/abba.jsonl"
BIFROST_BIN="$CANDIDATE_BIN" python3 -Bu e2e-tests/tests/test_process_resolution_fast_path.py
BIFROST_BIN="$CANDIDATE_BIN" python3 -Bu e2e-tests/tests/test_process_attribution.py
BIFROST_BIN="$CANDIDATE_BIN" python3 -Bu e2e-tests/tests/test_process_demand.py
```

1. 按 A、B、B、A 四轮执行，每轮包含 12 组。代理入口使用 127.0.0.1 或 ::1，上游固定为 IPv4 回环，分别测 HTTP 和 CONNECT 新连接、同连接复用和 8 路突发。每组至少 100 次。HTTP 计到第一个响应字节，CONNECT 计到回显的首个应用字节。新连接从拨号前计时，复用连接仅第一次包含拨号和握手。计时期间不等待进程，也不人为延长连接。
2. 每组输出 P50、P95、P99、代理 CPU 毫秒数（macOS ps 约 10 ms 精度）、系统查询与快照刷新次数、前台等待、后台跳过、期望和实际记录数、正确 PID、未知及错误 PID。CONNECT 复用的 100 次收发对应一条隧道记录，单独记分。只在客户端断开后的核对阶段轮询后台完成情况。
3. 核对 48 行，按组保留各轮原始值并比较同组两次结果，异常单报。任何丢记录、错误 PID、无策略前台等待都需调查。未知归属单列，不可冒充正确。候选未知增多、CPU 或尾延迟退化时暂缓合入，核查交替两个真实 PID 的 fast path 和脚本读取。Linux 跳过 macOS 项，不能计为通过。CI 执行结果须与候选 SHA 对齐。

## macOS 对端描述符核对

在仓库根目录运行 `python3 -Bu human_tests/process_fd_check.py "$BIFROST_BIN"`。传入独立构建的 CLI 绝对路径。脚本以本机回环独立实例分别验证同进程复制和父子进程继承。共享时应为 unknown。释放另一描述符后，同一连接上的两条记录应保持 unknown，新建独占连接才应显示脚本的真实 PID。核对三条记录、后台排空与零前台等待。

归属取连接首次成功核验时的进程。已知共享或核验过程中发生 PID 变化的连接不得追认。已完成采样后的描述符转交无法通过该结果识别，不能把归属当作逐请求身份或授权。内核选项不支持时须另外核对原有受限扫描，权限不足、无唯一证据和已关闭连接均要单列。

在隔离测试目录运行 `cargo test -p bifrost-proxy --lib utils::process_info::peer::tests -- --test-threads=1`。空闲及失败后 32 对回环连接应只增加 64 个实际 TCP 描述符。读取 PID 被阻塞时应能收到 FIN，半关闭后仍可反向收发。Linux 的模拟测试不替代 macOS 真实内核测试。

## 逐平台验收与已知限制

1. 记录机器、系统版本、CPU 架构、构建 SHA、制品哈希及权限。单机结果只适用于当次环境。用真实客户端验证 IPv4、IPv6、持久连接热切换及应用规则，并将未知和错误归属分列。纯转发的三个前台等待计数增量均应为零。后台任务排空后再比较 CPU 和描述符数量。
2. 私有 `TCP_PEER_PID` 仅在首次读取报告系统不支持时可回退到有界核验。拒绝权限、返回长度不符、无法确认唯一所有者、二次读取失败时，不应以未证实的 PID 填充流量。不能用 Linux 模拟结果证明 Apple 私有接口可用。
3. 单独记录客户端写半关闭后的 CONNECT 尾包。此前 Mac mini（macOS 26.6.2）对照中，基线和 V6 各 32 次均未收到预期的尾部响应，即两边各 0/32。此项仍未通过。连接包装层自身的半关闭、正常隧道收发、FD 回落及首包延迟单独判定。
4. 同机 V6 候选实测覆盖 12 个客户端两种顺序（48/48）、三组双客户端（60/60）以及同机 ABBA 对照（两边各 2004/2004）。复制或继承的共享连接均为未知，释放副本后也未追认。同轮 32 条隧道的描述符计数均为 2 → 66 → 2。该结果对应独立候选 `4cdafd0f0ea8cc380c17720d6bf4581786055fec`。集成后须用新制品复核。
5. 候选对照包含后台排空的 CPU 时间为 2580 → 2640 ms。按样本组 P95 的中位数，短 HTTP 为 0.692 → 0.611 ms，CONNECT 为 0.986 → 0.944 ms。以上只是该机器上的记录，不能作为其他系统的绝对阈值。
