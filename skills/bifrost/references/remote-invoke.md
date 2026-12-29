# Remote Invoke（经 Relay 远程操作设备）

## 先选择正确的远程模式

- 已知 IP、域名或 Admin target，像 WebUI 一样管理 Bifrost，使用通用 `bifrost` skill 的 `bifrost client`（见 [proxy-and-rules.md](proxy-and-rules.md)）。Client 和 Remote Invoke 不共享目标或凭据。Client 失败时不得自动改用 `remote exec`。
- 已指定 Relay 连接，或需要经授权操作目标机的文件、进程、电源或自动化能力时，在调用端运行 `bifrost remote` 子命令。用 `bifrost --version`、`bifrost remote --help` 和具体操作的帮助（如 `bifrost remote file edit --help`）确认语法。调用端只需 CLI，无需启动本机代理。缺少 CLI 时可用[安装脚本](https://github.com/bifrost-proxy/bifrost/blob/main/install-binary.sh)配合 `--no-desktop --no-post-install`。

## 连接与授权

1. 先用 `bifrost remote conn status` 核对目标并复用有效授权。多台设备用 `bifrost remote --device <唯一前缀> conn status`（别名 `--client-id` / `--target`），每条命令都在 `remote` 后指定同一目标，不凭名称相似度猜测。使用 MCP（`bifrost mcp` 默认精简 8 工具模式）时，可直接调用 `list_devices` 查看设备在线态与权限矩阵 `scopes`，并通过 `remote_file`、`remote_exec`、`remote_job` 与 CUA/BUA 共享同一套 `device` 路由。
2. 首次连接或授权失效时，在目标机用 `bifrost status` 检查正式实例。需要启动时，普通 `bifrost start` 沿用已保存配置，新配置系统代理默认开启，无需接管时加 `--no-system-proxy`。在目标端 WebUI（默认 `http://127.0.0.1:9900/_bifrost/settings?tab=remote-invoke`）确认 Relay 在线。
3. 目标端选择 Enter Discovery Mode 后，调用端用 `bifrost remote conn up <一次性配对码>`，由目标端批准权限和时长。已有授权的 SSH key 文件用 `bifrost remote conn up --ssh-key <路径>`，省略路径时读取 `BIFROST_REMOTE_SSH_KEY`。不要回显密钥或覆盖已有密钥。连接后复查目标身份。
4. `bifrost setting shell`、`setting ssh-key` 和 `setting grant` 管理当前本机。需在目标机配置 Shell Access policy 时，在该机查 `bifrost setting shell profile add --help` 和 `bifrost setting shell policy add --help`。确需远程执行系统操作时，应通过已授权的 `remote exec`，不可自行扩权。

| 任务 | 目标端需要的权限与限制 |
| --- | --- |
| 只读查询 | `query`（`remote_query`）可查 `remote traffic {list,get,search}`，不提供清理操作。 |
| 远端文件 | 单独核对 File Access 和 `FileAccessPolicy` 的目录、操作及限额。读和下载需 `read` 或 `read_write`，修改和上传需 `read_write`。 |
| 远端 shell | `selected` 只允许匹配策略的命令，`all` 允许任意命令。执行需 `remote_shell_exec` 或 `remote_shell_interactive`，交互需后者。 |
| macOS 防休眠 | `bifrost remote keep-awake status` 查目标机状态。查询和调整都需要电源管理权限（`remote_power_mgmt` 或 `remote_shell_interactive`），保留原模式以便恢复。 |
| 桌面与浏览器自动化 | `computer_use` / `browser_use` 各自独立支持 `none \| observe \| control`（与 `query`/`file`/`shell` 正交），详见 [remote-automation.md](remote-automation.md)。 |

## 查询流量

`remote traffic` 输出用 `--format`，`search` 支持 ndjson 和时间窗、JSONPath、请求头等核心过滤项。`get` 一次查一个 ID。Relay 不支持批量 get 或搜索的 `--include` / `--max-body`，不要擅自切换连接或申请 shell。分享结果前移除凭据和敏感内容。

## 远端工程与文件

执行任何远端工程任务前，先阅读目标工作目录下的 `AGENTS.md` / `agents.md`，再查看 `.agents/skills/*/SKILL.md` 的元信息，技能详细正文按需加载。用 `--cwd` 明确远端工作目录。

- `remote file find` 用 `--cursor` 续页，`--around` 覆盖 `-B/-A`。用 `outline` 定位符号，再用 `read` 或 `read-many` 取内容和 SHA。若 policy 未开放 `read-many`，可在有单文件读取权限时逐个读。解析结构化字段时加 `--output json`。
- 使用 `bifrost remote file`，避免用 shell 拼接文件。`write <remote-path> --from-local ./local.bin` 传原始内容，`edit --from-local` 读 JSON 编辑数组（如 `[{"old_string":"foo","new_string":"bar","expected_count":1}]`），`patch --from-local` 读统一 diff。`mkdir`、`move`、`delete` 不使用 `--from-local`。写完回读核对。
- 修改已有文件时 `write`、`edit`、`move` 带 `--base-sha256`，`file patch` 对每个路径传 `--base-sha <路径=SHA256>`。遇 `file.sha_mismatch`、`file.anchor_not_found` 或 `file.anchor_not_unique` 先重读并重新定位。权限拒绝、越界或符号链接逃逸时停止，不用 shell 绕过。
- 大文件和断点续传用 `bifrost remote file upload <本地> <远端> --resume` 或 `bifrost remote file download <远端> <本地> --resume`。确认目标路径和校验结果，未经授权不覆盖。

## 执行与断线恢复

- 普通命令优先传独立参数，如 `bifrost remote exec --cwd <远端仓库> -- git status --short`。策略允许且需要 shell 时用 `--shell-text`，如 `bifrost remote exec --shell-text "ls -la /tmp"`。需要登录环境才加 `--login`。
- 在远端运行本地脚本用 `bifrost remote run --script-file ./check.py --interpreter python3 --cwd <远端仓库> -- --verbose`。它通过 `remote file scratch-dir` 暂存脚本再执行，同时需要文件写入和执行权限。
- 构建等长任务用 `remote exec --detach` 或 `remote run --detach`，保存 `call_id`。断线后用 `remote job list` 找回 ID。它只列出当前调用端记住的后台任务，空列表不能证明远端进程已结束。
- 用 `remote job status <call_id>` 查状态、`remote job logs <call_id>` 查日志、`remote job watch <call_id>` 等待真实远端退出码。提交成功不代表执行成功，状态不明时不要重复启动，也无需手工复制 relay token。
- 授权过期或设备身份变化时重新核对目标和授权。`conn down` 会撤销授权，默认影响所选设备的全部 grant，不能当作普通重连步骤。

## MCP 远端文件、命令与后台任务（默认 8 工具 `bifrost mcp`）

通过 `bifrost mcp`（默认精简 8 工具 `repl` 模式）操作已配对远端设备时，先调用 `list_devices` 获取设备名/ID 及 `scopes` 权限矩阵（`grant_scope`、`file_access`、`computer_use`、`browser_use`），再统一传入 `device: "<设备名或前缀>"`（服务端静默兼容旧 `target` 别名）：

- **`remote_file`**：支持 `action` = `read` | `read_many` | `scratch-dir` | `list` | `stat` | `glob` | `find` | `hash` | `outline` | `write` | `edit` | `mkdir` | `move` | `delete` | `patch`。
  - 建暂存目录：`{ "device": "<id>", "action": "scratch-dir", "cwd": "/repo", "name": ".bifrost-scratch" }`
  - 写文件（UTF-8 `content` 自动 Base64 编码）：`{ "device": "<id>", "action": "write", "path": "/repo/a.txt", "content": "hello\n", "allow_overwrite": true, "create_parents": true }`
  - 读/列/移动：`{ "device": "<id>", "action": "read", "path": "/repo/a.txt" }`、`{ "device": "<id>", "action": "list", "path": "/repo" }`、`{ "device": "<id>", "action": "move", "from": "a.txt", "to": "b.txt" }`
- **`remote_exec`**：优先使用 `program` + `args`，需 shell 时使用 `shell_text`（可选 `cwd`、`env`、`timeout_ms`、`login`）；长任务传 `detach: true` 立即返回 `call_id`。
  - 前台：`{ "device": "<id>", "program": "git", "args": ["status", "--short"], "cwd": "/repo" }`
  - 后台：`{ "device": "<id>", "shell_text": "cargo test", "cwd": "/repo", "detach": true }`
- **`remote_job`**：支持 `action` = `list` | `status` | `logs` | `watch`。
  - 查列表/状态：`{ "device": "<id>", "action": "list" }`、`{ "device": "<id>", "action": "status", "call_id": "<id>", "wait_ms": 2000 }`
  - 拉日志/等退出：`{ "device": "<id>", "action": "logs", "call_id": "<id>" }`、`{ "device": "<id>", "action": "watch", "call_id": "<id>" }`

## Relay TLS 与技能排查

- 工具调用失败且本地技能可能过旧时，对照两端 `bifrost --version`、`<子命令> --help`，并可联网核对主干 `skills/bifrost/` 或执行 `bifrost install-skill`。
- Relay 证书异常先查系统信任及 `BIFROST_REMOTE_RELAY_CA_BUNDLE`。`BIFROST_REMOTE_UNSAFE_SSL` 会关闭 remote relay HTTP/SSE client 的证书校验，不等同于代理服务的 `--unsafe-ssl`，不要自动启用。
