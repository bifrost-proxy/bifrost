# CI Windows CLI 构建预算

## 背景

原来的 `build-cli-windows` 同时产出正常 release CLI 和 Windows x86_64 升级 E2E 使用的 pinned-version fixture。冷缓存 runner 上两次构建的总耗时可能超过 60 分钟：PR #478 的 CI run `31514641216` 两次都在 `Build pinned upgrade target fixture` 编译期间到达 60 分钟上限并被平台取消，日志没有编译错误。

## 当前调度

- `build-cli-windows-x86_64`、`build-cli-windows-aarch64` 和 `build-windows-upgrade-fixture` 各自使用独立 runner，保留 90 分钟冷构建预算。三者共享构建步骤，只有升级任务注入 patch + 1 版本并发布测试产物。
- Desktop 和 Runner 只等待同架构正式 CLI。Rules 使用 x86_64 正式 CLI，按原有取模算法分为两片，每片内部并发仍为 2。只有升级 Shell 依赖 x86_64 正式 CLI 与升级产物两者。
- 不将不同架构放进同一个上游矩阵，避免较慢架构阻塞已就绪的下游。

## 验证

运行 `python3 -m unittest discover -s scripts/ci/tests -p test_ci_scheduling.py`，检查架构依赖和分片编号。在 Actions 上确认两种正式 CLI、两个 Rules 分片、两个 Runner、两个 Desktop 和真实升级替换测试均通过。冷缓存时重点观察每片 Rules 是否仍能在 1200 秒内完成。
