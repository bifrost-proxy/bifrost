# Bifrost DevTools Agent CLI

## 背景

Bifrost DevTools 通过代理层显式 `devtools://` 规则向 HTML 响应注入 `page_bridge`，支持在 Safari、iOS/Android WebView、桌面内嵌页面与隐私模式等无法直接使用 Chrome 扩展或原生 CDP 端口的环境中调试 DOM、Console、Network、Storage 与 JS Runtime。现有能力仅提供 WebUI 与面向长连接会话的 Admin 接口，缺少面向 Agent 的完整 CLI 工具链。

## 用户目标验证清单

### 必须实现

- 提供 `bifrost devtools`（别名 `dt`）全套 CLI 子命令，覆盖状态与规则诊断、页面发现、综合体检、等待与实时流式监听、DOM 树/查询/详情/HTML/样式/高亮/元素拾取、Console、Runtime Eval 与审计、Network 与 Traffic 精确关联及重放、Storage 读写删、Snapshot 与 CDP 辅助。
- 支持免 Session 无状态寻址，按 `--page`（含前缀与刷新迁移解析）、`--tab`、`--url`、`--origin`、环境变量 `BIFROST_DEVTOOLS_PAGE` / `BIFROST_DEVTOOLS_TAB` 与单在线页自动选择定位目标页。
- 后端补齐 Page 级直连 API、Session 关闭与闲置清理、`tab_id` 暴露与刷新迁移表、带 `request_id` 的同步 `--fresh` 快照等待、`oneshot` 唤醒的可配置 `eval` 超时与结果上限、内置只读 `dom.query` / `dom.get` / `dom.styles` 命令以及服务端 `POST /api/devtools/wait`。
- 统一 `--format text|json|json-pretty|ndjson` 与结构化错误输出，超时返回退出码 `124`。
- 默认对 Cookie 与敏感存储键执行掩码脱敏，显式传 `--show-values` 输出明文。
- 支持通过 `bifrost client devtools ...` 直连远端 Admin API。
- 补齐 `skills/bifrost/references/devtools.md`、更新 `SKILL.md` / `skills/bifrost/SKILL.md` 路由表与对应安装测试。

### 必须不破坏

- 现有 WebUI DevTools 面板、原有 `/api/devtools/sessions/*`、`/api/devtools/bridge/*` 与 `/api/devtools/cdp/*` 行为保持完全兼容。
- 未命中显式 `devtools://` 规则的页面不注入 `page_bridge`，`deny` 与 `evaluate_allowlist` 边界保持生效。
- 现有 `bifrost install-skill` 测试与 CLI help 测试全部通过。

### 必须真实验证

- 单元测试覆盖 `bifrost-proxy`、`bifrost-admin` 与 `bifrost-cli` 新增逻辑，并通过 `make coverage-changed` 90% 门禁。
- 创建并逐条真实执行 `human_tests/devtools-cli.md`（启动临时 Bifrost 代理，建立真实 `page_bridge` 连接，验证全套 CLI 命令、同步刷新、流量关联、等待超时与脱敏行为）。

## 核心设计决策

1. **Storage 默认脱敏**：Cookie 全部与命中敏感关键词的 LocalStorage / SessionStorage 键默认仅输出掩码预览与长度，需显式传入 `--show-values` 才输出明文。
2. **规则管理隔离**：`devtools rules enable` / `disable` 默认操作独立规则名 `devtools-cli`，支持通过 `--rule <name>` 指定其他规则名，降低对既有业务规则的侵入。
3. **只读 DOM 能力独立于 `eval`**：`dom.query`、`dom.get`、`dom.styles` 作为 `page_bridge` 内置只读命令实现，不调用 JS `eval`，在 `mode=read` 或启用 `evaluate_allowlist` 的场景下仍可安全查询。
4. **跨刷新目标稳定性**：`DebugPage` 序列化公开 `tab_id`，`BrowserDebugBroker` 维护 `old_page_id -> new_page_id` 短期迁移表，无状态 CLI 在页面刷新后仍可继续追踪目标页。

## 后端接口扩展

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| GET | `/_bifrost/api/devtools/status` | 返回在线/附着/候选/过期页数、活跃会话数与审计容量 |
| GET | `/_bifrost/api/devtools/pages/:page_id` | 解析页面（支持前缀、`tab_id` 与刷新迁移）并返回详情与计数摘要 |
| GET | `/_bifrost/api/devtools/pages/:page_id/snapshot` | 按 `scope` 获取快照，支持 `fresh=true&timeout_ms=...` 同步等待回传 |
| POST | `/_bifrost/api/devtools/pages/:page_id/refresh` | 触发指定 `scope` 刷新，支持 `wait_ms` 同步等待 |
| POST | `/_bifrost/api/devtools/pages/:page_id/commands` | 直接对页面执行命令，支持 `timeout_ms`、`max_result_chars` 与 `caller_client_id` |
| POST | `/_bifrost/api/devtools/wait` | 服务端阻塞等待 `page` / `console` / `network` / `node_selected` 事件 |
| DELETE | `/_bifrost/api/devtools/sessions/:id` | 显式关闭并清理调试会话 |

## CLI 命令矩阵

- 发现与规则：`status`、`doctor`、`pages`、`page`、`rules list|check|enable|disable`
- 诊断与快照：`diagnose`、`snapshot`
- DOM 与样式：`dom tree|query|get|html|styles|highlight|hide-highlight|inspect`
- Console：`console list|errors|tail`
- Network + Traffic：`network list|get|tail|replay`
- Storage：`storage list|get|set|delete`
- Runtime：`eval`、`audit`
- 等待与订阅：`wait page|console|network|dom`、`watch`
- CDP 辅助：`cdp list|call`

## 测试与覆盖率计划

- 单元测试：`cargo test -p bifrost-proxy devtools`、`cargo test -p bifrost-admin devtools`、`cargo test -p bifrost-cli devtools`、`cargo test -p bifrost-cli install_skill`、`cargo test -p bifrost-cli --test cli_help`
- 覆盖率门禁：`make coverage-changed`（变更行 >= 90%，零 `unmeasured_files`）
- 真实场景测试：编写并逐条执行 `human_tests/devtools-cli.md`，更新 `human_tests/readme.md`
