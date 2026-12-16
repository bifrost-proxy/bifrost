# #574：隔离 macOS 配对测量

这是采集/复核工具，**不是已测结果**。内置探针只读 CLI status；它不切换代理、
创建网络服务、请求提权、修改信任或安装进程。UI 路径要求另行审核的隔离驱动，
目前没有内置的桌面启动、进程树跟踪、提权或重启脚本。不要在个人 Mac 上运行。

## 取样与证据边界

- 仅允许已有原生验收流程明确启用的、非 root 的本仓库 GitHub 托管 macOS 作业。
  在同一台一次性测试机上比较一对构建。同一矩阵使用相同机型/架构、系统映像、
  电源策略、冷暖策略、编译 profile 与同一对产物；保留这些信息、运行 URL、
  源码与构建证明，确认 main 仍是最新提交，候选是 PR head 而不是临时 merge。
  采集器核对全长 SHA 的格式、产物摘要及运行前后的稳定性，不证明产物来自该提交。
- 按 **当前网络位置、可由现有命令路径操作的启用服务** 1、4、12、24 分别采集。
  `networksetup -listallnetworkservices` 的名称和启用位必须与 SystemConfiguration
  逐一精确匹配；仅列表中已启用者计入目标，按列表顺序记录稳定 ID 摘要。
  不把未列出的系统服务算进目标，不在共享系统临时造服务，数量不符就停止。
  采样前后比较所有当前网络位置的原始代理配置（包括未列出、已禁用服务），
  激活时这些非目标也必须保持原状；备用 preferences、测试 I/O 二进制、
  Linux mock、CLI status、独立浏览器 Web UI、真实桌面分别列证，不可换算。
- 每个服务数量、动作、授权路径均独立采样。默认 30 对：奇数轮 main → candidate，
  偶数轮 candidate → main。每次恢复初始状态后再继续，不能另起一组只挑快样本。
  Direct、Sudo、GUI 不混合。实际执行路径分 legacy / batch-read / batch-write /
  fallback；同一分片的同一构建在不同轮次混用路径会导致整组拒收。
- 不将 GitHub 托管机的无交互 sudo 当成 GUI 手动授权、取消、睡眠、重启或升级证据。
  无真实桌面会话、完整计数器或隔离保障时，标记未验证。申请/取消授权不能自动确认。
  记录失败、取消、超时的原始分片，**首次错误停止，不重试**。提交结果不明时先隔离、
  检查日志与当前状态，不要由计时器补写或强制回滚。

## 只读探针与复核

在已按上述条件设置的原生 CI 作业内，先核对 inventory，再按实际服务数运行：

```bash
bench=scripts/ci/macos_proxy_benchmark.py
python3 -I "$bench" inventory
python3 -I "$bench" status --main "$BASE_BIN" --main-sha "$BASE_SHA" \
  --candidate "$HEAD_BIN" --candidate-sha "$HEAD_SHA" --services "$COUNT" \
  --rounds 30 --out "status-$COUNT.jsonl"
```

inventory 输出 `enabled_services`（测量目标数）、`sc_service_count`（当前网络位置
全部服务数）和按目标顺序计算的 ID 摘要。原始数据采用 v2 模式，旧模式不接受。
每次均以独立临时 HOME / 数据目录运行 `system-proxy status`，从启动到退出计时；
CPU 是该次 `RUSAGE_CHILDREN` 用户态与内核态增量，只含进程及其已等待且计入的子进程，
不含系统 configd、未等待的进程或测试端额外探针。没有完整进程计数就不填 0。
仅输出 ID/状态摘要，不记录主机名、PAC、认证、服务名或原始配置。

```bash
python3 -I scripts/ci/macos_proxy_benchmark.py report \
  desktop-direct-{1,4,12,24}.jsonl > desktop-direct.json
```

按实际文件名前缀分别复核。退出码：0 该桌面矩阵数值达标、1 超标、2 无效或缺证、
3 仅 status/Web 非桌面数据（仍输出摘要）。失败分片保留已完成尝试，但接受数为 0；
缺少完整结尾、分片不全、配对错误、证据重复或失败时不输出任何分位数。
JSONL 不是签名证据；报告必须连同原始日志、逐样本可追溯的脱敏 trace 和 Actions
构建记录复核，不能由一次脚本退出 0 推断整体 CI、功能或安全合格。

## 已审核隔离 UI 驱动接口

仅用于 **开启**。关闭和恢复是必要验收条件，不把其耗时计入开启或声称已测关闭性能。
驱动显式调用 `collect(output_path, builds, count, rounds=30, kind="desktop", auth="direct", driver=cycle)`；
`builds` 为 `{"main": (absolute_path, full_sha), "candidate": (...)}`（路径为 pathlib.Path）。
独立浏览器将 kind 改为 `web`；auth 只能是 `direct`、`sudo` 或 `gui`。每个 cycle：

1. `cycle(binary, begin, confirm_active)` 只启动本轮经过校验的构建，独立 HOME、数据和端口，
   禁用托盘和自动登录。独立检查无外部代理、认证、PAC 和 SOCKS 冲突；确认预期代理端点
   正常且测试用 HTTP/HTTPS 回环服务可达。使用现有授权逻辑，限定驱动超时并在 finally
   中核验恢复、只清理本次所有的进程；未知提交结果中止并留证。不要以此采集器包裹 sudo。
2. 前台真实界面切换前立即调用一次 `begin()`；不包含冷启动和人工准备时间。可以在真实
   Settings 页面提前挂载 [被动观察器](macos_proxy_ui_timing.mjs)（例如 Playwright
   `page.evaluate(observeSettingsEnable)`，与实际交互并行）。它不发请求、不点击，仅记录
   可信点击到控件连续两个可见、非加载、已选中帧的微秒数，不等于物理显示测量。
   禁用请求 mock；同时核对本次 PUT 响应和后续 GET 的 enabled / managed_by_bifrost /
   configured_enabled。桌面端须使用真实桌面 UI 的观测点，不得用浏览器结果代替。
3. 从点击起并行观察实际生效状态，不等 UI 动画结束；实际激活后立即调用一次
   `confirm_active(test_port)`。采集器通过 SystemConfiguration 核对逐服务 HTTP/HTTPS、
   未管理字段和 [当前有效代理](https://developer.apple.com/documentation/systemconfiguration/scdynamicstorecopyproxies(_:))，
   再取单调时钟为 `wall_us` 终点。SystemConfiguration 使用采集开始时已验证的
   稳定 ID；不在计时区间内重复调用 `networksetup`，每轮恢复后才复核原始列表。
   只收到 Commit/Apply 成功不能确认生效。
   用独立 `scutil --proxy` 及本次连接的 HTTP/HTTPS 路由证据交叉检查。不得将回放、
   调用命令耗时或发出请求时刻当作 UI 结果。
4. 逐次记录真正的授权弹窗显示到操作完成的区间（相对点击，微秒、已排序且不重叠）。
   非 GUI 或无等待时为空列表。取消抛 `AuthorizationCancelled`，超时抛 `TimeoutError`。
   操作完成后通过产品路径关闭；逐字段、所有权及实际网络恢复核对成功后才能返回。
5. 返回字段：`ui_us`、`prompt_windows_us`、`auth`、`path`、`owned`、`route_verified`、
   `restored`、`cpu_us`、`subprocesses`、`trace_sha256`、`counter_source`。
   后者必须是 `complete-process-tree-trace`：以独立、完整且无丢事件的进程树证据，
   覆盖点击至 UI 与激活均完成的区间，对应用和后代汇总用户态 + 内核态 CPU 微秒，
   统计全部成功创建的子进程（含授权包装进程及其后代，不计探针/浏览器驱动），
   保存独立脱敏 trace 的 SHA-256 并单独列出计数来源/工具和遗漏检查。不得按服务数推算、
   定时进程快照估算或将未知填 0；计数不可得即未验证。

每个分片按构建输出 nearest-rank P50/P95/P99（30 轮时第 15、29、30 个，P99 即最大值）。
保留原始时间、人工等待和分别扣除等待的生效/UI 时间。桌面 12 服务目标按**每个样本**
`max(wall_us, ui_us) - 实测人工等待` 再取分位数，P50 ≤ 1,000,000 µs、
P95 ≤ 2,000,000 µs；不能先求分位数再相减。

仅验证工具契约，不调用真实代理：

```bash
python3 -B -m unittest discover -s scripts/ci/tests -p test_macos_proxy_benchmark.py
node --test scripts/ci/tests/test_macos_proxy_ui_timing.mjs
```
