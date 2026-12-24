# 流量排查、搜索与重放

## 列表、等待与搜索

- 查已有流量用 `traffic list`，等待新请求用 `capture wait`。
- 按时间窗过滤用 `bifrost search --latest 5m --format json`，无关键词时显式指定 JSON 可避免进入交互模式。
- 列表和搜索均按请求时间倒序返回，`--path` 匹配字面子串。判断结果是否完整时检查扫描上限和返回上限，`--max-results` 优先于 `--limit`。

## 目的地与页面来源筛选

- `--host` / `--domain` 筛选请求目的地。
- 查页面触发的第三方请求用 `bifrost search example.com --req-header --latest 5m` 找候选，再按需用 `--include req-headers` 核对 `Referer` / `Origin` 的主机名，排除同站目的地。

## 详情、性能模式与进程归因

- 按 ID 查详情用 `traffic get`，批量查询用 `--ids`，按需拉取请求/响应正文。
- `--super-performance-mode` 仅在内存保留流量元数据和指标，不采集正文或帧数据。
- 缺少进程信息时检查 `--process-attribution` 配置和 `processInfo` 规则。

## 认证检查、导出与重放

- JWT / Cookie 有效性检查用 `traffic auth-status`。
- `traffic export`、详情输出和搜索附加字段可能包含凭据与个人信息，分享前务必脱敏。
- `traffic replay` 会真实发送网络请求，执行前先确认目标地址、凭据范围与写入副作用。
