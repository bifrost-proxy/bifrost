# Desktop macOS Close Behavior

## 背景

Tauri 默认的窗口关闭语义在跨平台上是“关闭窗口即退出应用”。但 macOS 有很强的原生约定：

- 关闭窗口（红色 close 按钮 / File → Close Window / `Cmd+W`）应该只隐藏窗口，进程仍保留在 Dock，服务/后台任务不断开。
- 只有 `Cmd+Q` / App 菜单 Quit / Dock 菜单 Quit / Force Quit 才真正结束进程。
- 应用无可见窗口时，用户点 Dock 图标应该恢复主窗口，不是启动新实例，也不是让 Dock 图标看起来“僵尸”一样。

Bifrost 桌面端内嵌 backend sidecar，如果关闭按钮就把 backend 一起 kill 掉，会破坏“最小化到菜单栏 / 后台代理仍在运行”的预期，而且再打开时要重新走 backend bootstrap，非常慢。

本文覆盖桌面端在 macOS/非 macOS 下的窗口关闭 / 应用退出 / Reopen 语义与实现。相关：`desktop-launcher-startup.md`（handoff / overlay）、`desktop-startup-observability.md`（日志与 startup_error）、`desktop-core-watchdog-resource-guard.md`（backend watchdog）。

## 用户目标验证清单

### 必须实现

- Desktop 启动 app-bound backend sidecar 时必须清除父环境中可能继承的
  `BIFROST_DETACHED_DAEMON_CHILD`，再设置 `BIFROST_DESKTOP_CORE=1`：
  - sidecar 的 `runtime.json` 必须记录 `runtime_start_mode=desktop`；
  - Desktop Quit 必须停止该 app-bound Service；
  - 不能因 Desktop 自身由 CLI daemon 环境或升级 helper 拉起，就把 sidecar 错记为 daemon。
- macOS：点击 host 窗口关闭按钮 / File → Close Window / `Cmd+W`：
  - 桌面进程仍存活；
  - backend sidecar 仍在运行；
  - 系统代理设置不被清理；
  - Dock 图标继续显示 Bifrost；
  - 关闭事件在 bootstrap log 中留有记录。
- macOS：`Cmd+Q` / App 菜单 Quit / Dock 菜单 Quit：
  - 自定义菜单、Tauri `RunEvent::ExitRequested` 和 AppKit `applicationShouldTerminate:` 分别处理对应入口；
  - 走 `request_desktop_shutdown`；
  - 隐藏 host 窗口 → 后台发出 `bifrost stop` helper → 等待 app-bound Service 与
    Tray helper 退出 → 回收 managed child → 确认 AppKit 的挂起请求或调用 `app.exit(0)`；
  - stop helper 失败或超时时 Desktop 不得先退出：恢复 host 窗口、清除 shutdown
    状态并允许用户重试。
- Tray：
  - Service 的 `runtime_start_mode=desktop` 时，主操作显示 `Quit Bifrost`，不显示会被
    watchdog 恢复的 `Stop Bifrost`；
  - `Quit Bifrost` 通过 Desktop 单实例参数 `--bifrost-upgrade-shutdown` 复用
    `request_desktop_shutdown`，暂停 watchdog 恢复，先停止 Desktop 持有的 child Service
    和 Tray，再退出 Desktop；
  - 如果 Desktop 已异常退出，Tray 只能在 `runtime.json` 仍为 `desktop`、PID 与菜单
    快照一致、记录和系统观察到的进程启动时间精确匹配时，使用同一 data-dir 和可信
    bundled CLI 执行内部授权 stop；成功后 Tray 自身立即退出；
  - orphan fallback 不放宽普通 CLI 边界：用户直接执行 `bifrost stop/restart` 仍拒绝
    live Desktop-owned Service；
  - Service 由 CLI 启动（`daemon` / `foreground` / `unknown`）时，Tray 继续显示
    `Stop Bifrost`，停止后显示 `Start Bifrost`，不退出 Desktop。
- macOS：无可见窗口时点 Dock 图标（`RunEvent::Reopen` with `has_visible_windows = false`）：
  - 恢复 host 窗口（show + unminimize + set_focus）；
  - 不重新启动 backend；
  - 不重复走 handoff 动画（handoff_completed 已置位时 idempotent）。
- 非 macOS：关闭窗口 = 退出应用（`ShutdownApp`），保持与 CLI daemon 语义一致；不引入 macOS-only 的“隐藏”预期。

### 必须不破坏

- Handoff / launcher / cert bootstrap / watchdog / port switch 语义。
- `set_document_edited` 逻辑（macOS 关闭按钮上的“未保存修改”标记）仍能通过 `NSWindow.setDocumentEdited` 生效。
- App 菜单不能使用 `PredefinedMenuItem::quit`：它会直接调用 AppKit `terminate:`，真实
  菜单点击和 `Cmd+Q` 可能绕过 Tauri `RunEvent::ExitRequested`。使用带
  `app-quit` ID 与 `CmdOrCtrl+Q` accelerator 的自定义 `MenuItem`，由
  `on_menu_event` 显式调用 `request_desktop_shutdown`。
- macOS 菜单 ID 到动作的纯映射位于 `desktop/src-tauri/src/macos_menu.rs`；
  `main.rs` 只保留菜单构建和 shutdown coordinator 接线，并保持在 1500 行 CI
  模块门禁以内。
- Launcher-only 模式（`BIFROST_DESKTOP_LAUNCHER_ONLY=1`）关闭时立即 `app.exit(0)`，不走 sidecar stop（无 sidecar）。
- 真正由 CLI `start --daemon` 启动且记录 `runtime_start_mode=daemon` 的 Service
  在 Desktop 复用后仍归 CLI 所有；Desktop Quit 不得停止它。

### 必须真实验证

- macOS：关闭窗口后 backend 仍能被外部代理请求命中。
- macOS：从 Dock 重新激活能恢复窗口且是同一个进程。
- macOS：`Cmd+Q` 后 `pgrep -af bifrost` 无 sidecar 残留（除了 detach 的 stop helper 短暂执行）。
- 非 macOS：关闭窗口进程退出，backend 一并被 stop helper 停止。
- 日志：`desktop-bootstrap.log` 记录 “host window close requested on macOS; hiding window and keeping app alive” 或 “desktop shutdown requested” 等对应事件。

## 产品语义

### 三种关闭意图对应三条路径

| 用户动作 | 触发的 Tauri 事件 | 期望语义 | 代码路径 |
| --- | --- | --- | --- |
| Close 按钮 / File → Close Window / `Cmd+W`（macOS） | `WindowEvent::CloseRequested` | 只隐藏窗口 | `handle_host_window_close_request` → `HideWindow` → `window.hide()` |
| Close 按钮（非 macOS） | `WindowEvent::CloseRequested` | 关闭并退出应用 | `handle_host_window_close_request` → `ShutdownApp` → `request_desktop_shutdown` |
| Quit（App 菜单 / `Cmd+Q`） | 自定义 `MenuEvent(app-quit)` | 等 owned backend/tray 停止后最后退出 Desktop | `macos_menu_action` → `request_desktop_shutdown` |
| Dock Quit / Quit AppleEvent | AppKit `applicationShouldTerminate:` | 等待清理结果，失败时保留窗口供重试 | `TerminateLater` → `request_desktop_shutdown` → 主队列回复 AppKit |
| Tauri 退出请求 | `RunEvent::ExitRequested` | 作为非菜单退出兜底，等 owned backend/tray 停止后最后退出 Desktop | `should_intercept_exit` + `api.prevent_exit()` + `request_desktop_shutdown` |
| Tray `Quit Bifrost`（Desktop 正常） | `bifrost-desktop --bifrost-upgrade-shutdown` 的单实例回调 | Tray 先退出，Desktop 等 owned backend 停止后最后退出 | Tray `QuitDesktop` → Desktop `request_desktop_shutdown` |
| Tray `Quit Bifrost`（Desktop 已异常消失） | Tray 校验 runtime PID + start time + owner mode | 只对同一 orphan App runtime 执行内部授权 stop，然后退出 Tray | Tray `QuitDesktop` → trusted orphan stop fallback |
| Tray `Stop Bifrost`（CLI-owned Service） | CLI `bifrost stop` | 只停止 CLI Service | Tray `StopService` → CLI stop |
| Dock 图标点击（无窗口） | `RunEvent::Reopen { has_visible_windows: false }` | 恢复 host 窗口 | `restore_host_window` |

### 进程归属和异常退出

Desktop 给新建的 Core 注入 `BIFROST_DESKTOP_OWNER_PID`。Core 记录 PID 和可用的启动时间，每秒检查一次。仅当系统确认宿主已退出或 PID 已被复用时才走正常停止流程，按已有的代理归属和重启策略恢复设置、关闭 Worker 并移除自身标记。无法确认宿主状态时继续运行。Core 自身被强制结束时，原有的独立代理恢复 helper 和 watchdog 仍按既有策略处理。

Tray 在 Desktop 和服务都消失后退出。替换服务仍存活或正启动时保留托盘。独立 CLI daemon 不跟随桌面端或启动它的终端。使用 `e2e-tests/test_utils/process.sh` 的 Unix 测试脚本通过 `BIFROST_E2E_OWNER_PID` 将测试服务绑定到脚本，正常结束时仍应执行原有的精确清理。

MCP 和辅助 Worker 通过标准输入 EOF 正常退出。Unix 额外检测标准输出管道的读端，断开后留三秒给正常退出流程，复查仍断开才结束自身。空闲连接保持可用。macOS 通过 `setprogname` 设置 Core、Daemon、Proxy、Tray、Worker 和 MCP 的角色名。系统的 `proc_name` 可读取角色名，可执行文件路径保持不变。

### “隐藏”不是“最小化”

- `window.hide()` 让 host 窗口从屏幕消失但仍存在，Dock 图标保留。
- 不使用 `set_minimized(true)`，因为 minimize 会在 Dock 生成一个缩略图，与预期语义（后台代理常驻）不同。
- Reopen 时 `reveal_host_window`：`show + unminimize + set_focus`，兼容用户可能在隐藏之前恰好 minimize 的场景。

### 单一 helper 收敛显示

`reveal_host_window` 被 `restore_host_window` 与 `start_main_window_handoff` 复用，避免 handoff / reopen 行为漂移。若未来新增“菜单栏点击 Show Window”等入口，必须通过同一 helper 恢复窗口。

## 关键代码入口

- `desktop/src-tauri/src/main.rs`
  - `configure_desktop_backend_environment(command, data_dir, startup_session_id)`：
    清除 daemon-only child marker 后注入 Desktop sidecar ownership 环境。
  - `handle_host_window_close_request(window)`：分流 CloseRequested。
  - `host_window_close_behavior() -> HostWindowCloseBehavior`：仅根据 `cfg!(target_os = "macos")` 决定。
  - `host_window_close_behavior_for_platform(is_macos: bool)`：纯函数，便于单元测试。
  - `should_intercept_exit(app)`：读 `state.force_exit`，用于避免 `app.exit()` 时被自己拦截。
  - `request_desktop_shutdown(app)` / `complete_desktop_shutdown(app)`：在后台等待 owned
    backend/tray 完成退出后再 `app.exit(0)`；失败时恢复窗口和可重试状态。
  - `restore_host_window(app)` / `reveal_host_window(window)`：Reopen 恢复入口。
  - `on_window_event(|window, event|)`：仅处理 host label 的 CloseRequested，调用 `api.prevent_close()` 后走分流。
  - `run(|app_handle, event|)`：`RunEvent::ExitRequested` + `RunEvent::Reopen`（macOS）分流。
- Menu 中自定义 `app-quit` / `PredefinedMenuItem::close_window` 是与用户交互的入口。
- `crates/bifrost-cli/src/commands/tray/runtime.rs`
  - 兼容解析 `runtime_start_mode` / `start_mode`，供 Tray 判断 Service ownership。
- `crates/bifrost-cli/src/commands/tray/menu.rs`
  - Desktop owner 映射为 `Quit Bifrost` / `QuitDesktop`；CLI owner 保持
    `Stop Bifrost` / `StopService`。
- `crates/bifrost-cli/src/commands/tray/tray.rs`
  - 从 Service PID 的直系父进程解析可信的 `bifrost-desktop(.exe)`，只向该可执行文件发送
    `--bifrost-upgrade-shutdown`；执行前同时校验 runtime 记录的 Service 启动时间，
    防止陈旧菜单 PID 被复用；
  - Desktop 父进程已不存在时，只有 runtime owner、PID 和可观测启动时间都精确匹配，
    才允许 Tray 使用可信 CLI 的内部 Desktop stop 授权完成孤儿实例清理；普通 CLI
    `stop/restart` 不获得该授权。

## Close / Quit / Reopen 状态机

```
CloseRequested (host window)
├── api.prevent_close()
└── handle_host_window_close_request
    ├── macOS → HideWindow
    │   ├── log "host window close requested on macOS; hiding window and keeping app alive"
    │   └── window.hide()
    └── non-macOS → ShutdownApp → request_desktop_shutdown

RunEvent::ExitRequested
├── should_intercept_exit(app) == true  → api.prevent_exit() + request_desktop_shutdown
│   ├── App-owned → pause watchdog → wait stop helper/core/tray
│   │   ├── success → reap child → force_exit=true → app.exit(0)
│   │   └── failure → shutdown_started=false → restore host window
│   └── CLI-owned → preserve Service → force_exit=true → app.exit(0)
└── should_intercept_exit(app) == false → 放行最终 app.exit(0)

Tray QuitDesktop
├── exact Desktop parent exists → request Desktop single-instance shutdown → exit Tray
└── Desktop parent absent
    ├── runtime mode/PID/start time exact match → authorized same-data-dir stop → exit Tray
    └── any mismatch/unknown identity → fail closed and keep Tray available

RunEvent::Reopen { has_visible_windows: false }  (macOS)
└── restore_host_window(app)
    ├── log "desktop reopen requested on macOS; restoring host window"
    └── reveal_host_window(host_window) = show + unminimize + set_focus

request_desktop_shutdown(app)
├── shutdown_started.swap(true) → 已在进行则直接 return
├── window.hide()
├── launcher_only ?
│   ├── yes → force_exit = true; app.exit(0)
│   └── no  → spawn thread → complete_desktop_shutdown
│       ├── spawn_backend_stop (async `bifrost stop`)
│       ├── detach managed child（不 kill，靠 stop helper 收尾）
│       ├── force_exit = true
│       └── app.exit(0)  → 触发 ExitRequested → should_intercept_exit == false → 放行
```

Desktop 的同步 restart-stop 与异步 quit-stop 共用
`configure_backend_stop_command`。该 helper 同时注入 `BIFROST_DATA_DIR` 与私有
`BIFROST_DESKTOP_AUTHORIZED_STOP_INTERNAL=1`；后者只授权 Desktop 自己的 shutdown
helper 越过 CLI 对 live Desktop-owned runtime 的 fail-closed 保护。普通用户 CLI
`stop/restart` 不设置该变量，仍会被拒绝。

### Sidecar ownership 环境边界

Desktop shell 可能由 CLI daemon、升级 helper 或其他继承了
`BIFROST_DETACHED_DAEMON_CHILD=1` 的进程启动。CLI core 内部有意规定 detached daemon
标记优先于 Desktop 标记，因此 Desktop 不能只追加 `BIFROST_DESKTOP_CORE=1`；必须在
创建 sidecar `Command` 时显式 `env_remove(BIFROST_DETACHED_DAEMON_CHILD)`。

该清理只作用于 Desktop 创建的 child command，不修改父进程环境，也不改变 CLI
`start --daemon` 创建真正 daemon child 时的优先级。由此保证：

- Desktop 新建 sidecar → `runtime_start_mode=desktop` → Quit 时 stop。
- Desktop 复用既有 CLI daemon → `runtime_start_mode=daemon` → Quit 时 preserve。

## 依赖项

- Tauri 2 runtime：`WindowEvent::CloseRequested { api }`、`RunEvent::ExitRequested { api }`、`RunEvent::Reopen { has_visible_windows }`（macOS）。
- objc2 / objc2_app_kit：`NSWindow.setDocumentEdited`（`set_document_edited` invoke）；`NSPasteboard`（clipboard）。
- BackendState：`shutdown_started` / `force_exit` / `launcher_only` / `child` / `data_dir` / `binary_path`。
- `bifrost stop`：sidecar 用相同 binary 走 `Command::new(binary_path).arg("stop").env("BIFROST_DATA_DIR", data_dir)` 触发本地 daemon 停止流程。

## CLI / 环境变量表面

无新 CLI。相关环境变量：

- `BIFROST_DESKTOP_LAUNCHER_ONLY=1`：关闭时直接 `app.exit(0)`，跳过 sidecar stop。
- `BIFROST_DATA_DIR`：影响 `bifrost stop` 找到的 daemon 数据目录。
- `BIFROST_DESKTOP_AUTHORIZED_STOP_INTERNAL=1`：Desktop 内部 stop helper 私有授权；
  不作为用户 CLI 表面公开。

## Web / Admin API 表面

无。前端不直接触发关闭；用户只通过 macOS 原生手势 / 菜单。若前端要主动退出，可通过 tauri `app.exit()` 或 window close，会走同一分流路径。

## Sync 边界

- 关闭 / 退出仅影响本机进程状态，不写入任何 sync 配置。
- Sync 会话在 backend 内部完成清理，桌面壳层不干预。

## 实现切分

### Phase 1：关闭分流骨架（已完成）

- 提取 `HostWindowCloseBehavior` 枚举 + `host_window_close_behavior_for_platform` 纯函数。
- `on_window_event` 只处理 host label；`api.prevent_close()` + 分流。
- 单元测试覆盖平台 → 行为映射。

### Phase 2：Quit 拦截（已完成）

- `should_intercept_exit(app)` 读 `state.force_exit`。
- `RunEvent::ExitRequested` 走 `api.prevent_exit()` + `request_desktop_shutdown`。
- `request_desktop_shutdown` 幂等（`shutdown_started.swap`）。
- 异步 stop helper + detach child + `app.exit(0)`。

### Phase 3：Reopen 恢复（已完成）

- macOS `RunEvent::Reopen { has_visible_windows: false }` → `restore_host_window`。
- `reveal_host_window` helper 统一 show + unminimize + set_focus。
- 与 `start_main_window_handoff` 共用 helper，避免行为漂移。

### Phase 4：文档与人工测试

- 保持本文与 `desktop-launcher-startup.md`、`desktop-startup-observability.md` 边界清晰。
- human_tests 覆盖关键点。

## 测试方案

### 单元测试

- `macos_close_request_hides_window`：`host_window_close_behavior_for_platform(true) == HideWindow`。
- `non_macos_close_request_shuts_down_app`：`host_window_close_behavior_for_platform(false) == ShutdownApp`。
- `desktop_sidecar_clears_inherited_detached_daemon_marker`：直接检查 child `Command`
  同时包含 daemon marker 的 `env_remove` 与 Desktop marker 的 `env=1`。
- `desktop_backend_stop_command_is_authorized_for_owned_runtime`：同步/异步 stop 共用的
  command helper 同时带 data dir 与 Desktop 私有 stop 授权。
- 现有 `backend_recovery_guard_prevents_parallel_recovery` / `poll_managed_backend_exit_reports_exited_child` 与 shutdown 路径耦合，间接保护 `request_desktop_shutdown` 的 child detach。

### E2E / 真实场景（`e2e-tests/tests/test_desktop_service_ownership_lifecycle.sh`、`human_tests/desktop-core-daemon-registration.md`）

- TC-DMC-01：macOS 冷启动 → 关闭 host 窗口 → `pgrep -af bifrost` 仍能看到桌面与 sidecar；`curl` admin API 仍 200。
- TC-DMC-02：TC-DMC-01 后点 Dock 图标 → host 窗口恢复；`get_desktop_runtime` 返回相同 pid（通过 log 佐证）。
- TC-DMC-03：Cmd+Q 命中自定义 `app-quit` 菜单事件 → 桌面进程与 sidecar 都退出；
  `desktop-bootstrap.log` 有 shutdown 记录。
- TC-DMC-04：App 菜单 → Quit Bifrost 命中同一自定义菜单事件：同 TC-DMC-03；
  静态门禁同时拒绝重新引入 `PredefinedMenuItem::quit`。
- TC-DMC-05：Cmd+W 与 Close 按钮语义一致：只隐藏窗口。
- TC-DMC-06：非 macOS（Windows/Linux）关闭窗口 → 进程与 sidecar 都退出。
- TC-DMC-07：`BIFROST_DESKTOP_LAUNCHER_ONLY=1` 场景 Cmd+Q 立即退出，无 sidecar 停止流程。
- TC-DMC-08：在父环境显式设置 `BIFROST_DETACHED_DAEMON_CHILD=1` 后启动 Desktop，
  断言 runtime owner 仍为 `desktop`，触发 graceful shutdown 后 App 与 Service 都退出。
- TC-DMC-09：先用 CLI `start --daemon` 启动 Service，再打开 Desktop 复用，
  触发 graceful shutdown 后 App 退出但 CLI Service 保持健康。
- TC-DMC-10：Desktop-owned Service 运行时 Tray 主操作为 `Quit Bifrost`；点击后 Desktop
  与 Service 都退出，等待超过一次 watchdog poll 后 Service 仍未恢复。
- TC-DMC-11：CLI-owned daemon 运行时 Tray 主操作仍为 `Stop Bifrost`；点击后只停止
  Service，Tray 随后提供 `Start Bifrost`。

启动使用临时 `BIFROST_DATA_DIR`、非 9900 端口、`BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT=1`、`BIFROST_DISABLE_TRAY=1`、`--no-system-proxy`。

### 覆盖率与项目校验

- `cargo fmt --all -- --check`
- `cargo test -p bifrost-desktop --tests`
- `rust-project-validate`
- 本地无 coverage 依赖。

## Review/Fix/Test 闭环

### 第 1 轮

- 复核：三种意图 → 三条路径映射是否覆盖 (Close / Quit / Reopen)。
- 复核 diff：`main.rs` 的 CloseRequested / ExitRequested / Reopen 分流是否闭环；`reveal_host_window` 是否被两处入口共用。
- 重点 review：`api.prevent_close()` 是否漏了；`api.prevent_exit()` 与 `force_exit.store(true)` 的顺序是否会陷入死循环；Reopen 分支是否只对 `!has_visible_windows` 触发（避免多窗口场景重复 focus）。
- 复测：单元测试；macOS 冷启动 close / reopen / quit 三次组合。

### 第 2 轮

- 复核第 1 轮发现的问题修复。
- 再次检查 `git status --short`、`git diff`、human_tests 索引。
- 重点 review：错误路径下 `shutdown_started` 与 `force_exit` 是否可能被重复设置导致 exit hang；Launcher-only 分支是否绕过所有 sidecar 相关逻辑。
- 复测：真实操作、非 macOS 平台冷启动关闭。

## 风险与决策点

- 是否为菜单栏图标（Tray）增加“Show Window / Quit”入口：当前主要通过 Dock 与菜单，Tray 不属于本文；如未来引入应复用 `reveal_host_window` + `request_desktop_shutdown`。
- 多窗口扩展：目前只有 host label，`on_window_event` 已通过 `window.label() != HOST_WINDOW_LABEL` 忽略其它窗口；如未来加浮窗，需要显式判断是否属于要保留的窗口列表。
- 非 macOS 平台是否也考虑“关闭 = 后台常驻”：当前策略保持与 CLI daemon 一致，避免 Linux/Windows 用户被“看不到但仍在跑”的进程困扰；若未来引入 Tray，可按平台重新评估。
- macOS `RunEvent::Reopen` 在 Cmd+Tab 唤起时不触发（`has_visible_windows` 视场景而定），因此不能作为唯一“恢复窗口”入口；若用户以 Cmd+Tab 恢复到隐藏应用，需要额外的菜单或托盘手段。当前不新增。
- `bifrost stop` 是同步/异步的选择：现在 `spawn_backend_stop` 用异步 spawn 后立刻 `app.exit(0)`，如果 sidecar 需要更强保证（例如 sync flush），可以在 stop helper 内做，桌面壳层不阻塞。
