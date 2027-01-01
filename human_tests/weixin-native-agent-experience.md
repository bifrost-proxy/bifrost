# Weixin Native Agent Experience 设计与实现测试

## 功能模块说明

本文先验证 `design/weixin-native-agent-experience.md` 是基于当前 `main` 和腾讯官方实现形成的可执行技术方案，再验证实施分支的 Typing、结构化进度、统一 `run_id`、原生附件与 long-poll/cursor 可靠性。真实微信账号协作验证仍由 `human_tests/weixin-provider.md` 驱动。

## 前置条件

- 位于从最新 `origin/main` 创建的独立 worktree。
- 调研附件可读：`/Users/eden/.codex/attachments/b729b60f-e8bc-4bed-b14c-41b36101f2cc/pasted-text.txt`。
- 可读取当前仓库的 Rust、design、E2E 和 human_tests 文件。
- 官方参考固定为 `Tencent/openclaw-weixin@cef0bfc390393f716903e16d50408118047f87e0`。

## 测试用例列表

### TC-WNAE-01：当前事实与目标能力没有混写

**操作步骤：**

1. 检查设计第 3 节记录的 `main` 基线事实。
2. 检查第 1.1 节实施分支状态、代码 capability、入站文件、poll/cursor 和 Progress 选择。
3. 确认文档没有把尚未合入的分支能力宣称为生产 `main` 已可用。

**预期结果：**

- 第 3 节明确把 file unsupported、空 files、30 秒普通 timeout、Feishu-only Progress 标为 `main` 基线。
- 第 1.1 节只把 Native 能力标为实施分支已完成，并明确 PR 合入前生产事实仍以 `main` capability 为准。

**实际执行结果：**

- 2026-08-12 PASS：固定字符串检查确认第 3 节保留 `main` 基线，第 1.1 节明确列出实施分支与 PR #483，且声明合入前生产 `main` 仍以其 capability 为准。

### TC-WNAE-02：关键设计锚点存在且实施清单可定位

**操作步骤：**

1. 逐项确认 `provider.rs`、`types.rs`、`progress_card.rs`、`weixin.rs`、`service.rs`、`external_runner.rs`、Agent reply 和现有 Weixin E2E 文件存在。
2. 搜索 `ImProvider`、`ImSendCapabilities`、`ImAgentProgressRegistry`、`AgentTurnProgressEvent`、`resolve_external_cli_delivery_mode`、`resolve_event_files`、`upload_file/send_file`。
3. 对照设计第 11 节文件级清单，确认没有引用不存在的现有模块；标注为“新”的文件除外。

**预期结果：**

- 所有现有锚点均可定位。
- 实施分支新增模块有明确职责和接入点；设计明确记录 trait-object 方案由类型化 session map 取代，不依赖不存在的 `progress.rs`。

**实际执行结果：**

- 2026-08-12 PASS：逐个检查 provider/types/progress_card/weixin/service/external_runner/Agent reply/E2E 以及新增 `weixin_progress.rs`、`weixin_sync_store.rs` 均存在；`ImAgentProgressRegistry`、`AgentTurnProgressEvent`、`upload_file` 锚点可定位，代码未引用未落地的 `progress.rs`。

### TC-WNAE-03：阶段依赖和验证门禁闭环

**操作步骤：**

1. 检查 PR1–PR6 是否给出依赖顺序和每阶段完成标准。
2. 检查单元测试、E2E、human_tests、`make coverage-changed`、远端 coverage gate 是否都有具体条目。
3. 检查 failure semantics、回滚和 capability 降级是否覆盖 Typing、Progress、媒体和 cursor。

**预期结果：**

- Reliability 在依赖其稳定性的 Progress/媒体之前。
- 每阶段可以独立 review、测试和回滚。
- 生产 Rust 实现明确受 changed-lines 90% 与 CI 90% 门禁约束。

**实际执行结果：**

- 2026-08-12 PASS：PR1–PR6 标题、`PR1 -> PR2 -> PR3 -> PR4 -> PR5` 依赖、单元/E2E/human_tests、`make coverage-changed` changed-lines 95%、`coverage-all.sh --json --gate`、`best_effort` 和 `TextOnly` 回退均通过固定字符串检查。

### TC-WNAE-04：调研纠偏与平台边界可核验

**操作步骤：**

1. 检查当前 `send_text_with_client_id` 是 full-first 还是预切分。
2. 检查本地 ASR 平台限制。
3. 对照设计确认长文本未被误列为 P0 bug，且无 transcript 语音未被无条件绑定本地 ASR。

**预期结果：**

- 当前实现是整段文本首发失败后才分片。
- 本地 ASR 明确仅支持 Apple Silicon macOS。
- 设计选择 transcript-first，无 transcript 先作为附件，符合跨平台落地边界。

**实际执行结果：**

- 2026-08-12 PASS（一次测试措辞修正后复跑）：`send_text_with_client_id` 先执行 `send_text_once(..., text, ...)`，错误分支才遍历 `split_text_messages_for_retry`；`SUPPORTED_ASR_TARGET = \"macos-aarch64\"` 且平台测试只接受 macOS aarch64。首次命令误查“完整文本首发”，而设计原文为“整段首发”，归类为测试断言措辞不一致；改用原文后复跑通过。设计保持 transcript-first，无 transcript 作为附件。

### TC-WNAE-05：微信原生进度和 final 附件端到端发送

**操作步骤：**

1. 构建当前分支的 debug `bifrost`。
2. 执行 `SKIP_BUILD=true BIFROST_BIN="$PWD/target/debug/bifrost" bash e2e-tests/tests/test_weixin_provider_e2e.sh`。
3. 核对 mock 请求记录中的 Typing、type 11/12、final TEXT、IMAGE、FILE、VIDEO、client ID 和 `run_id`。
4. 使用请求携带的 AES key 解密 CDN upload，逐字节比对图片、Markdown 文档和 MP4 fixture。
5. 核对 Linux `E2E Shell` CI 显式执行 `SKIP_FRONTEND_BUILD=1 cargo build --bin bifrost`，并通过 `BIFROST_BIN=target/debug/bifrost` 单独运行本用例；共享 release 二进制路径仍须安全 SKIP loopback iLink。

**预期结果：**

- Typing 至少出现 start、keepalive、CANCEL，CANCEL 早于本 turn 的 final。
- 工具 type 11 早于 type 12，随后是 final；全部携带同一 `run_id`，client ID 不重复。
- 图片发 type 2，文档发 type 4，MIME 与 `ftyp` 签名一致的 MP4 发 type 5。
- 三种 CDN 密文解密后分别等于原始 fixture。

**实际执行结果：**

- 2026-08-12 PASS：使用最新 debug 二进制执行专项 E2E，观察到 Typing start/keepalive/CANCEL、type 11/12/final TEXT/IMAGE/FILE/VIDEO；本 turn 全部消息 `run_id` 唯一一致、client ID 无重复，CANCEL 早于 final。图片、Markdown 文档和 MP4 三个 CDN 密文经 AES-128-ECB 解密后逐字节等于 fixture。
- 2026-08-13 PASS：CI release 二进制注入场景输出 `SKIP fake iLink: release build rejects Weixin loopback by design` 后安全退出，避免把 mock 请求规范化到腾讯正式地址；最新 debug 二进制在 18938 隔离端口重跑完整 Provider E2E 仍输出 `[weixin-provider] PASS`。`test_coverage_pipeline_contract.sh` 同步验证 release guard、断网代理和 loopback 例外边界。
- 2026-08-13 PENDING：本轮为 Linux `E2E Shell` 增加独立 debug/test-enabled 构建与原生 Provider E2E 步骤，避免共享 release 二进制触发安全 SKIP 后漏测 native flow；执行结果以本次推送触发的远端 CI 为准，本地未重复运行。

### TC-WNAE-06：本地视频、音频和补丁链接进入附件链路

**操作步骤：**

1. 执行 `cargo test -p bifrost-admin agent_reply_collects_local_video_audio_and_patch_attachments_with_mime --lib --no-fail-fast`。
2. 核对 MP4、M4A、PATCH 三个本地 Markdown 链接均被收集为附件，MP4 MIME 为 `video/mp4`。
3. 核对微信分类单测：只有 MIME 与签名一致的视频进入 VIDEO，冲突时退回 FILE。

**预期结果：**

- 本地 final 不再把 `.mp4`、音频或补丁链接仅作为文本留在正文。
- 音频和补丁交给通用 FILE；视频必须通过 MIME + 签名双重检查。

**实际执行结果：**

- 2026-08-12 PASS：专项单测 1/1 通过，本地 MP4、M4A、PATCH 均进入附件列表，MP4 MIME 为 `video/mp4`；微信 33 个专项测试中的 MIME/签名匹配、VIDEO 上传与冲突退回 FILE 均通过。

### TC-WNAE-07：入站限制、cursor 与认证失效回归

**操作步骤：**

1. 执行 `cargo test -p bifrost-admin inbound_file_size_helpers_enforce_single_and_message_limits --lib --no-fail-fast`。
2. 执行 `cargo test -p bifrost-admin weixin_tests:: --lib --no-fail-fast`。
3. 核对单文件/总量边界、AES key 兼容、cursor 加密隔离、动态 timeout、`ret/errcode` 和 `-14` 状态测试。

**预期结果：**

- 非法 Base64、单文件超限和单消息总量超限均被拒绝或跳过，不进入 Runner。
- cursor 按 provider/account 隔离加密，入队后持久化并可在下一轮恢复。
- `-14` 映射 `authentication_required` 并停止旧 poll，不形成忙循环。

**实际执行结果：**

- 2026-08-12 PASS：入站限制 helper 单测 1/1、微信专项 33/33 全部通过，覆盖非法 Base64、单文件/总量边界、FILE AES 解密、hex/base64 key、动态 timeout、cursor 入队后持久化/隔离加密与 `-14 -> authentication_required` 不忙循环。

### TC-WNAE-08：相邻文字与附件只产生一个 Agent turn

**操作步骤：**

1. 执行 `cargo test -p bifrost-admin weixin_companion --lib`，验证两种先后顺序、纯文本/slash 隔离、多附件与 3 秒边界。
2. 构建当前分支 debug 二进制，执行 `SKIP_BUILD=true BIFROST_BIN="$PWD/target/debug/bifrost" bash e2e-tests/tests/test_weixin_provider_e2e.sh`。
3. 核对 mock `getupdates` 先返回文字、约 2 秒后返回 inline 图片；runner capture 中只能有一个 `===RUN===`，并同时出现原始文字、`## Attached Images` 和本地 `image-1.png` 路径。
4. 在 18881 真实微信通道分别发送“文字后图片”和“图片后文字”，两次事件间隔不超过 3 秒，观察日志和回复。

**预期结果：**

- 附件下载/AES 解密期间 mailbox 仍接收配套文字。
- 每组只启动一个 Agent turn，不先回复“没收到附件”，也不把附件作为第二个独立 turn。
- 真实日志出现 `coalesced adjacent Weixin text and attachments before Agent dispatch`，回复同时理解文字和附件。

**实际执行结果：**

- 2026-08-12 自动化部分 PASS：`cargo test -p bifrost-admin weixin_companion --lib --all-features` 11/11 通过；`BIFROST_PORT=18937 bash e2e-tests/tests/test_weixin_provider_e2e.sh` 通过。E2E 在文字与 inline 图片相隔约 2 秒时只记录一个 `===RUN===`，prompt 同时包含原始文字、`## Attached Images` 与本地图片路径。
- 2026-08-12 真实微信部分待用户在 18881 通道执行“文字后图片”和“图片后文字”并确认回复；服务保持运行，日志待核对 `coalesced adjacent Weixin text and attachments before Agent dispatch`。
- 2026-08-13 BLOCKED（未执行，不能计为 PASS）：本轮用户明确要求“不要在本地跑测试，直接把代码推上去”，因此没有操作 18881 真实微信通道，也没有取得两种顺序的实机日志/回复证据。TC-WNAE-08 的真实微信部分保持未关闭；后续须由具备该账号与设备访问权限的人分别执行“文字后图片”“图片后文字”，并记录单 turn 日志与回复后，才能把此项改为 PASS。

### TC-WNAE-09：微信帮助和多行文本保留可见换行

**操作步骤：**

1. 执行 `cargo test -p bifrost-admin weixin_text_renderer_promotes_single_line_breaks_and_preserves_paragraphs --lib`。
2. 执行微信 Provider E2E，核对 final 中的单 LF 在 `sendmessage` payload 中变为双 LF，已有双 LF 不继续膨胀。
3. 使用 18881 微信通道发送三行代表性文本，随后在微信发送 `/help`。
4. 在真实微信客户端观察三行文本和帮助命令布局。

**预期结果：**

- 三行代表性文本均独立显示，不被折叠成一段。
- `/help` 中每条命令独立成行，两个命令分组之间有空行。
- full-first + failure-split 长文本行为保持不变，分片回退可完整拼回渲染后的正文。

**实际执行结果：**

- 2026-08-12 自动化部分 PASS：渲染单测通过，CRLF/CR 先统一为 LF，单 LF 提升为双 LF，已有段落空行不膨胀；微信 Provider E2E 断言 `sendmessage` payload 中三行 final 文本均由双 LF 分隔，long reply 仍保持 full-first，并可从 fallback 分片完整还原正文。
- 2026-08-12 真实微信 PASS：18881 `weixin-main` 成功发送“三行 + 段落”代表性文本（idempotency key `weixin-linebreak-live-20260812-2`），Provider 返回 success；随后真实会话收到用户明确确认“换行没问题啊”，同一会话中的列表回复也按行显示。`/help` 的 payload 布局由相同渲染器和 Provider E2E 覆盖。

### TC-WNAE-10：删除 Provider 后复用相同 ID 不继承旧事件管线

**操作步骤：**

1. 创建并连接一个微信 Provider，固定 ID 为 `weixin-reused-id`，发送一条会触发长 Agent turn 的消息。
2. 在 turn 尚未结束时删除该 Provider，确认删除请求只在旧 transport 与事件管线都停止后返回。
3. 使用另一微信账号立即创建相同 ID 的 Provider 并连接。
4. 检查新账号的事件、pending store、消息日志和 Agent turn 记录。

**预期结果：**

- 删除操作取消旧 transport、事件循环及其活动 turn，并清除该 Provider 的 durable pending 事件。
- 新账号复用相同 ID 时不会重放、执行或回复旧账号的消息。
- 其他 Provider 的 durable pending 事件不受影响。

**实际执行结果：**

- 2026-08-13 BLOCKED（未执行，不能计为 PASS）：用户明确要求不要运行本地测试、直接推送，因此未执行真实微信删除/复用链路；本轮仅新增远端 CI 可执行的 transport 等待、pipeline 取消和 provider-scoped pending 清理回归测试。

### TC-WNAE-11：忙碌会话附件队列具有内存预算

**操作步骤：**

1. 运行 `cargo test -p bifrost-admin queue_attachment_budgets_bound_retention_and_release_on_removal --lib`，并执行 `concurrent_external_events_cover_active_and_queued_sessions` 回归预算拒绝后的用户回执路径。
2. 用测试专用小阈值先向一个 session 放入附件，再分别触发单 session 与全局附件预算溢出。
3. 检查 queue status 快照不包含 Base64 附件正文，实际出队 item 仍保留附件。
4. 分别删除 queue item、清理 Provider 和清理 session，检查全局附件计数归零后可再次入队。

**预期结果：**

- 单个忙碌 sender 不能超过单 session 附件预算，多个 sender 合计不能超过全局预算。
- queue/progress 状态快照只复制序号、消息和 reply context，不复制图片或文件 Base64 数据。
- pop/remove/clear session/clear provider 都释放准确的全局预算，不永久占用额度。

**实际执行结果：**

- 2026-08-13 PENDING：已新增上述回归测试；按用户要求不在本地运行，执行结果以本次推送触发的远端 CI 为准。

### TC-WNAE-12：最终回复裸路径复用微信原生图片、文件和媒体链路

**操作步骤：**

1. 执行共享路径解析聚焦单测：
   ```bash
   SKIP_FRONTEND_BUILD=1 cargo test -p bifrost-admin agent_reply_ -- --nocapture
   ```
2. 使用当前 debug 二进制执行真实 Bifrost Service + mock iLink/CDN：
   ```bash
   SKIP_BUILD=true BIFROST_BIN="$PWD/target/debug/bifrost" BIFROST_PORT=18937 bash e2e-tests/tests/test_weixin_provider_e2e.sh
   ```
3. 检查 mock Runner 的 final 只输出 PNG、Markdown 文档和 MP4 的裸绝对路径，不使用 Markdown 图片或链接语法。
4. 核对 `sendmessage` 的 IMAGE/FILE/VIDEO item、统一 `run_id` 与 CDN upload；使用请求 AES key 解密三份密文并与原始 fixture 逐字节比较。

**预期结果：**

- 微信与飞书共享同一个路径发现结果，不需要 Provider 专属 Markdown 解析分支。
- 裸 PNG 进入微信 type 2 IMAGE，裸 Markdown 文档进入 type 4 FILE，裸 MP4 经 MIME + 签名检查后进入 type 5 VIDEO。
- 三份 CDN 密文解密后逐字节等于原文件；最终文本、Typing、工具进度、client ID 和 `run_id` 语义保持不变。
- 路径提取只决定 artifact 分类，发送仍复用微信既有 iLink CDN 加密上传和原生媒体协议。

**实际执行结果：**

- 2026-08-13 PASS：更新用例后立即执行共享 `agent_reply_` 聚焦测试；两轮 review 补齐路径、SVG 与安全边界后最终复跑 29/29 通过。随后使用当前 debug 二进制、18937 隔离端口和临时数据目录执行完整 Weixin Provider E2E，输出 `[weixin-provider] PASS`。mock Runner final 中 PNG、Markdown 和 MP4 均为裸绝对路径，无 Markdown 图片/链接语法；请求记录包含 type 2 IMAGE、type 4 FILE、type 5 VIDEO，统一 `run_id` 与不重复 client ID 保持通过，三份 CDN 密文经 AES-128-ECB 解密后逐字节等于 fixture。测试 trap 已清理隔离服务、mock iLink 和临时目录。

## 清理步骤

- 删除用于核验官方仓库的 `/tmp/openclaw-weixin.*` 临时目录。
- 自动化 E2E 使用临时 `BIFROST_DATA_DIR`、`--no-system-proxy`，退出时清理进程和临时目录。

### TC-WNAE-13：微信表格内部保留单换行

1. 运行 `cargo test --locked -p bifrost-admin --lib weixin_table`，核对模拟 iLink 收到的单条定时菜单。表头、对齐分隔行、数据行之间应为单 LF，表格与上下文之间为双 LF。无外侧竖线、转义竖线、空单元格、加粗、多表与 CRLF 均不丢失内容，管道正文与代码示例沿用原有间距。
2. 使用当前 debug 构建运行 `e2e-tests/tests/test_weixin_provider_e2e.sh`，核对 CLI 文本文件通过模拟网关发送的三列菜单和段落间距。
3. 新版本发布并重启后，在微信手机端检查三列中文菜单，确认表格连续、列对齐，前后正文正常换行。模拟请求只能验证发送内容，不能判定客户端渲染效果。

**验收状态**：实机部分待新版本发布和服务重启后执行。

### TC-WNAE-14：微信宽表本地渲染、混排和文字降级

1. 在有中文字体的环境设置 `BIFROST_TEST_TABLE_SAMPLE` 为新的临时 PNG 路径，执行 `cargo test --locked -p bifrost-admin --lib weixin_table`。打开从模拟 CDN 上传内容解密得到的样图，检查六列中文、表头、长句折行和数字对齐。
2. 核对模拟 iLink 请求，短菜单与前文、宽表图片、后文按顺序各出现一次。相同 ID 重试不重复发送。缺字、超限、上传失败、拒收和预算不足时保留表格文字。限流后恢复只续发未确认的内容。
3. 运行 debug 版微信 Provider E2E，核对同一宽表在预算充足时发送原生图片，余量只够一次时发送完整文字。
4. 新版本发布并重启后，在微信手机端检查宽表图片的实际显示及点开大图的可读性。

**验收状态**：实机部分待新版本发布和服务重启后执行。

### TC-WNAE-15：高清午餐菜单与超宽、超长表格分页

使用临时目录、当前 debug CLI 和回环模拟 iLink/CDN。全程不接入真实微信，不操作已有服务。

1. 在有中文字体的环境运行 `BIFROST_TEST_TABLE_SAMPLE="$PWD/target/lunch.png" cargo test --locked -p bifrost-admin --lib weixin_table`。打开解密后的 PNG，与旧图等宽查看。六列午餐示例应为单张 2184 × 1248 PNG，字形按 84 px 绘制。检查片皮鸭、黄花鱼、黑豆腐、时蔬、米饭茶位和合计 363，备注“先确认按份还是按重量计价”完整分两行，数字靠右。三列短菜单保持原文。
2. 检查同组测试中的 12 列列组、65 行导出和异常输入。各列组保留首列和表头，转义竖线与强调可从每页文字恢复，数据列逐一覆盖。纵向数据行按序拼回应等于原文。巨格、稀疏网格、缺字和预算不足时保留文字。第二张被拒或限流后，仅补未确认页及后文，重复请求不多发。
3. 运行 `SKIP_FRONTEND_BUILD=1 cargo build --locked --bin bifrost`，指定空闲端口运行 `SKIP_BUILD=true BIFROST_BIN="$PWD/target/debug/bifrost" BIFROST_PORT=18937 bash e2e-tests/tests/test_weixin_provider_e2e.sh`。检查大于 32 KiB 的 62 行表按前文、两张图片、后文顺序发送，模拟 CDN 解密的两张图包含两行表头、62 个数据行和两个页码，单图至多 10 MiB、16777216 像素。确认预算只剩一次时完整回退，最终回复预留不变。

手机端缩略图压缩与点开原图的效果需另行实机确认。
