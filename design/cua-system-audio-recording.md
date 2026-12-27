# Bifrost CUA 系统音频录制能力评估与架构设计

## 1. 背景与目标

当前 Bifrost Computer Use（`crates/bifrost-automation/src/computer/`）已具备完整的桌面观察与控制能力（AX Tree、ScreenCaptureKit 截图、窗口遮蔽脱敏、快捷键/键鼠控制、独立 `Bifrost Computer Use.app` 权限载体），以及面向 Apple Silicon macOS 的离线/实时语音转写管线（`crates/bifrost-asr/`），但**尚未提供跨应用的系统输出音频录制能力**。

在多模态 Agent 场景（例如验证网页/App 音视频播放是否正常、听取语音播报/提示音、验收 TTS/视频生成结果、端到端调试播客/会议播放器）中，Agent 需要像截图一样按需采集系统扬声器输出音频，并通过 JS REPL / MCP 直接回传给支持音频输入的多模态模型。

### 1.1 对齐目标（OpenAI Codex CUA Computer Audio Parity）

对标 OpenAI Codex `unified-computer-use` 的系统音频录制契约，Bifrost 应提供以下等价能力：

| 维度 | 目标契约 |
| --- | --- |
| 采集范围 | 跨应用的**系统音频输出（loopback）**，不采集麦克风，不绑定单一 App |
| 音量/静音约束 | **严格保持用户系统音量与静音状态**，严禁自动取消静音或调整系统音量 |
| 并发约束 | 全局**单活录制保护（Single Active Recording Guard）**：同一设备同时最多允许 1 路活跃录制；重复调用 `start_audio_recording` 返回结构化错误 `AUDIO_RECORDING_ALREADY_ACTIVE` |
| REPL / JS API | `computer.startAudioRecording({ max_duration_ms })` / `computer.stopAudioRecording()`（以及 `computer.async.*` 异步镜像）+ `emitAudio(audioOrDataUrl)` |
| 时长边界 | `max_duration_ms` 默认 `60_000` ms，合法区间 `100..=300_000` ms；到达上限后自动停止采样并保留缓冲区，等待 `stop_audio_recording()` 读取并清理 |
| 输出格式 | `24 kHz`、16-bit signed PCM、立体声（2 ch）标准 WAV（`audio/wav`），返回 `data_url`（`data:audio/wav;base64,...`）及元数据（`duration_ms`、`sample_rate`、`channels`、`byte_len`、`truncated_by_limit`） |
| MCP 回传 | REPL `emitAudio()` 将音频提升到独立 `audios[]` 字段（避免把数 MB 的 base64 塞进 JSON 文本 `value`），MCP 层映射为标准 `{ "type": "audio", "data": "<b64>", "mimeType": "audio/wav" }` content block |

### 1.2 与现有 `crates/bifrost-asr` 的边界

检查 `crates/bifrost-asr/`（`Cargo.toml`、`src/platform.rs`）可知：
- `bifrost-asr` 当前通过 `SUPPORTED_ASR_TARGET = "macos-aarch64"` 严格限定在 Apple Silicon macOS，且绑定 `qwen3-asr` / `sherpa-onnx` 重型本地推理依赖，定位是**语音识别/说话人分离/唤醒词管线**。
- 系统音频录制属于 **CUA 底层观察原语**，必须放在 `crates/bifrost-automation/src/computer/` 中实现，**零重型 ML 依赖**、跨 macOS / Windows / Linux 平台编译无阻力；录制产出的 WAV 后续可按需交由 `bifrost-asr` 做离线转写，但二者解耦。

### 1.3 音频体积与带宽预算（24 kHz / 16-bit / Stereo PCM WAV）

`24,000 samples/s × 2 channels × 2 bytes/sample = 96,000 bytes/s`（≈ 93.75 KiB/s）：

| 录制时长 | 原始 WAV 体积 | Base64 体积（+33%） | 说明 |
| --- | --- | --- | --- |
| 5 s | ~0.48 MB | ~0.64 MB | 可直接内联单次本地/MCP 响应 |
| 15 s | ~1.44 MB | ~1.92 MB | 常见播放验证时长；本地直连流畅 |
| 60 s（默认上限） | ~5.76 MB | ~7.68 MB | 远超 `MAX_MCP_TEXT_BYTES`（32 KiB），必须走 `audios[]` 独立媒体通道与远端分片传输 |
| 300 s（最大上限） | ~28.80 MB | ~38.40 MB | 必须落盘临时文件流式写入 + E2EE v3 分片拉取，严禁常驻内存字符串拼接 |

---

## 2. 跨平台后端方案评估与对比

### 2.1 macOS 方案对比（在 `Bifrost Computer Use.app` Helper 中承载）

Bifrost 在 macOS 上已建立独立的权限载体 `Bifrost Computer Use.app`（`crates/bifrost-automation/src/computer/helper_protocol.rs`、`macos_helper_app.rs`、`macos_sck.rs`），所有 TCC 敏感能力统一由 Helper 承载并通过本地 authenticated RPC 暴露给 CLI/Daemon。

| 评估维度 | 方案 A：CoreAudio Process Tap（`AudioHardwareCreateProcessTap`） | 方案 B：ScreenCaptureKit `SCStream` 音频输出 |
| --- | --- | --- |
| 系统版本要求 | **macOS 14.2+ (Sonoma)** | **macOS 13.0+ (Ventura)** |
| TCC 权限与弹窗 | `NSAudioCaptureUsageDescription` -> **“仅系统音频录制（System Audio Recording Only）”**（独立于录屏权限，授权粒度更小） | 复用 `kTCCServiceScreenCapture`（**屏幕与系统音频录制**），已有录屏权限时无需二次弹窗 |
| 启动延迟 | 极低（~15–30 ms 创建 Tap + Aggregate Device + IOProc） | 中等（~120–250 ms，需 `SCShareableContent` 枚举并启动 `SCStream`） |
| 额外开销与副作用 | **纯音频管线**，无视频帧分配、无桌面录屏状态栏紫/蓝框闪烁，不依赖活跃显示器 | 必须附带最小视频配置维持流（如 1–2 fps 极小分辨率），触发录屏状态栏指示器 |
| 屏蔽敏感应用（Blocked Apps） | 原生支持 `CATapDescription` 进程排除列表（`muteBehavior = CATapUnmuted`，排除指定 PID / self PID） | 原生支持 `SCContentFilter` 的 `exceptingApplications` 排除敏感应用音频 |
| 音量与静音保持 | 捕获 CoreAudio post-mix 音频流，不改动硬件输出音量或静音状态 | 同样不改动系统音量或静音状态 |
| 与现有代码复用度 | 需新增 `macos_audio_tap.rs`（动态 `dlopen` `CoreAudio.framework` / `AudioToolbox.framework`，无额外 Rust C 依赖） | 可复用 `crates/bifrost-automation/src/computer/macos_sck.rs` 的 ObjC runtime 与 `ScreenCaptureKit.framework` 绑定，新增 `SC_STREAM_OUTPUT_TYPE_AUDIO = 1` 输出回调 |

**macOS 推荐决策：双层策略（Process Tap 优先 + SCStream 降级）**
1. **首选后端（macOS 14.2+）**：在 `Bifrost Computer Use.app` Helper 中使用 `AudioHardwareCreateProcessTap`（`CATapDescription` + `AudioHardwareCreateAggregateDevice` + `AudioDeviceCreateIOProcIDWithBlock`），并在 `helper_protocol.rs` 生成的 `Info.plist` 中增加 `NSAudioCaptureUsageDescription`。优势：启动快、无视频管线开销、支持仅授“系统音频录制”最小权限、且可按 PID 排除敏感应用。
2. **兼容回退（macOS 13.0–14.1 或仅授 Screen Recording 未授 Audio-Only 时）**：复用 `macos_sck.rs` 中已加载的 `ScreenCaptureKit.framework`，增加 `SCStreamConfiguration.capturesAudio = true`、`sampleRate = 24000`、`channelCount = 2` 及 `SC_STREAM_OUTPUT_TYPE_AUDIO = 1` delegate 回调。
3. **Helper RPC 扩展**：在 `macos_helper_app.rs` 的 RPC 分发器中新增：
   - `audio.capabilities`（探测 macOS 版本、Process Tap 可用性、SCStream 可用性、TCC 状态、screen_locked）
   - `audio.start`（参数 `max_duration_ms`、`blocked_pids`）
   - `audio.stop`（停止采集、封装 WAV、返回临时文件路径与元数据）
   - `audio.abort`（立即丢弃录制并清理临时文件，接入 `AbortSwitch`）

### 2.2 Windows 方案评估

| 维度 | 推荐方案：WASAPI Loopback |
| --- | --- |
| 核心 API | **默认路径**：`IMMDeviceEnumerator::GetDefaultAudioEndpoint(eRender, eConsole)` -> `IAudioClient::Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, ...)` -> `IAudioCaptureClient::GetBuffer`。**进阶隔离（Windows 10 Build 20348+ / Windows 11）**：`ActivateAudioInterfaceAsync` + `AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS`（`PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE`）实现进程级排除。 |
| 权限与弹窗 | 系统音频 loopback 无需 UAC 提权，也不触发麦克风隐私弹窗 |
| 重采样 | WASAPI 共享模式以系统混音格式输出（通常为 `48 kHz` 或 `44.1 kHz` float32 stereo）；在采集线程内做实时重采样（`48 kHz -> 24 kHz` 为精确 2:1 抽取，配合轻量级抗混叠低通 FIR；非整数倍如 `44.1 kHz -> 24 kHz` 使用线性/窗口 Sinc 重采样）并量化为 `i16` PCM 写入临时 WAV |
| 静音边界 | 系统静音或无活跃音频流时，WASAPI Loopback 可能不产生数据包（`AUDCLNT_BUFFERFLAGS_SILENT` 或 0 packet）；必须按 wall-clock 时间补齐静音帧或记录 `silent_frames`，且**严禁调用 `IAudioEndpointVolume::SetMute(FALSE)`** |
| 依赖选型 | 优先使用轻量 `windows` crate 精准开启 `Win32_Media_Audio` + `Win32_System_Com` 特性（仅 `target_os = "windows"`），避免引入重型 C++ 依赖影响 CI 编译速度 |

### 2.3 Linux 方案评估

| 维度 | 推荐方案：PulseAudio / PipeWire Monitor Source |
| --- | --- |
| 生态现状 | 现代桌面 Linux（Ubuntu 22.10+、Fedora、Arch）默认使用 **PipeWire + `pipewire-pulse`**，传统发行版使用 **PulseAudio**；两者均暴露 `@DEFAULT_SINK@.monitor` 监控源 |
| 实现策略 | **零静态 C 链接依赖策略**（保障 `x86_64/aarch64-unknown-linux-musl` 与 `armv7` 交叉编译不破）：优先运行时 `dlopen("libpulse-simple.so.0")` 调用 `pa_simple_new(..., PA_STREAM_RECORD, "@DEFAULT_SINK@.monitor", ...)` 直接请求 `PA_SAMPLE_S16LE / 24000 Hz / 2 ch`；若 `libpulse-simple` 不可用，降级到子进程 `pw-record` 或 `parec` 管道读取 PCM 并封装 WAV |
| 无头服务器降级 | 无活跃 PipeWire/PulseAudio 会话（如 CI / 纯 SSH 服务器）时，快速返回结构化错误 `AUDIO_UNAVAILABLE`（附清晰 `hint`），不阻塞也不崩溃 |

---

## 3. 架构设计（跨层数据流与状态机）

### 3.1 统一后端 Trait 与状态机

在 `crates/bifrost-automation/src/computer/` 新增 `audio.rs` 模块，向 `ComputerBackend` 扩展 3 个可选默认方法（默认返回 `AutomationError::Unsupported`）：

```rust
pub struct AudioRecordingStartOptions {
    pub max_duration_ms: u64, // clamped to 100..=300_000, default 60_000
    pub blocked_pids: Vec<u32>,
}

pub struct AudioRecordingStartResult {
    pub recording_id: String,
    pub backend: String,      // "macos_process_tap" | "macos_sck_audio" | "windows_wasapi" | "linux_pulse_monitor"
    pub sample_rate: u32,     // 24_000
    pub channels: u16,        // 2
    pub max_duration_ms: u64,
    pub started_at_ms: u64,
}

pub struct AudioRecordingStopResult {
    pub recording_id: String,
    pub mime_type: String,    // "audio/wav"
    pub file_path: PathBuf,   // 0600 临时 WAV 文件，交由调用层消费后立即清理
    pub byte_len: u64,
    pub duration_ms: u64,
    pub sample_rate: u32,
    pub channels: u16,
    pub truncated_by_limit: bool,
}
```

**生命周期状态机**：
`Idle` --(`start_audio_recording`)--> `Recording { id, deadline, cancel_tx, temp_path }`
- 到达 `max_duration_ms` 或达到 `MAX_WAV_BYTES (32 MiB)`：`Recording` 自动停止采样并进入 `CompletedPendingStop { id, temp_path, metadata, expires_at }`（保留 120s 等待 `stop_audio_recording()` 读取，超期自动删除文件并回归 `Idle`）。
- 收到 `stop_audio_recording()`：停止采集线程、回填 WAV RIFF/data 头长度、返回结果并回归 `Idle`；若当前处于 `Idle`，返回结构化错误 `AUDIO_NOT_RECORDING`。
- 收到 `AbortSwitch`（Esc）或锁屏事件或 REPL session 关闭：立即取消采样、删除临时 WAV 文件、回归 `Idle`。

### 3.2 REPL 与 MCP 集成设计

1. **JS REPL 宿主绑定（`crates/bifrost-automation/src/repl/mod.rs` & `docs.rs`）**：
   - `computer.startAudioRecording({ max_duration_ms })` / `computer.async.startAudioRecording(...)`
   - `computer.stopAudioRecording()` / `computer.async.stopAudioRecording()`
   - 新增全局 `emitAudio(audioOrDataUrl)`（镜像 `emitImage(shot)`）：
     - 接受 `stopAudioRecording()` 返回对象或 `data:audio/wav;base64,...` 字符串；
     - 每次 eval 最多 `MAX_AUDIOS_PER_EVAL = 2`，总内联音频字节上限 `MAX_INLINE_AUDIO_BYTES = 16 MiB`；
     - 在 `ReplEvalOutcome` 中新增 `audios: Vec<ReplAudio>` 与 `dropped_audios: usize`；
     - 若脚本直接 `return computer.stopAudioRecording()`，同样执行 `lift_audio_from_value`（将 `data_url` / `data_base64` 提升到 `audios[]`，并在 `value` 中替换为 `lifted_to_audios: true` + `omitted_data_base64_chars`），避免大 base64 污染 LLM 文本上下文。
2. **MCP 输出映射（`crates/bifrost-cli/src/commands/remote_mcp.rs`）**：
   - 保持 `MAX_MCP_TEXT_BYTES = 32_768` 不变；
   - 将 `resp["audios"]` 映射为 MCP 标准 `audio` content block：
     ```json
     { "type": "audio", "data": "<base64>", "mimeType": "audio/wav" }
     ```
   - CLI 本地命令（`bifrost computer audio-start` / `audio-stop --out <path>`）支持直接落盘 WAV 文件，避免在终端刷屏输出 base64。

---

## 4. 隐私、安全与远端传输护栏

| 风险面 | 强制护栏 |
| --- | --- |
| **敏感应用音频泄露** | 启动录制前解析 `AutomationConfig.computer_use.blocked_apps` 对应的活跃进程 PID 列表：macOS Process Tap 通过 `CATapDescription` 排除、SCStream 通过 `exceptingApplications` 排除、Windows 11 通过 Process Loopback 排除；在不支持按进程排除的系统回退路径上，若检测到 blocked app 正在运行且策略为 `strict`，**fail-closed 拒绝启动**并返回 `POLICY_DENIED` |
| **锁屏状态采集** | 复用 `macos_helper_app.rs` / `macos_capture.rs` 的 `screen_locked` 检测：锁屏状态下禁止启动录制；录制过程中发生锁屏时立即中止并销毁临时 WAV |
| **用户可见性与紧急中止** | macOS Helper 在录制期间复用 `macos_overlay.rs` 的顶部 HUD 状态胶囊（显示 `Recording Audio · Esc to stop`）；按下 Esc 触发 `AbortSwitch` 立即中止并删除临时文件 |
| **系统音量与静音保护** | 绝不调用任何 `AudioObjectSetPropertyData`（音量/静音）或 `IAudioEndpointVolume::SetMute`，保证静音时仅录得静音帧、不打扰用户 |
| **磁盘与内存上限** | 采样线程直接向 `<data_dir>/run/audio/<uuid>.wav`（权限 `0600`）流式写入，内存仅保留小环形缓冲（<= 256 KiB）；硬性上限 `300_000 ms` 且 `<= 32 MiB`；Helper/Daemon 启动与会话退出时清扫残留临时文件 |
| **E2EE v3 远端 Relay 传输** | Relay 单帧 JSON 有帧大小限制（见 `crates/bifrost-cli/src/commands/remote/transfer.rs`）：<br>1) **小音频（<= 512 KiB，约 <= 5 秒 WAV）**：可直接随加密 RPC 响应内联返回；<br>2) **中大音频（> 512 KiB，最高 32 MiB）**：远端节点仅返回 `{ artifact_id, byte_len, duration_ms, sha256 }` 句柄，本地 MCP/CLI 透明复用现有 E2EE v3 分片文件传输链路拉取并校验 SHA-256，拉取完成后立即触发远端临时文件删除；<br>3) 可选后续优化：远端传输层可增加无损 FLAC 或 64 kbps Opus 压缩（体积降至 ~1/12），本地按需解回 24 kHz WAV |

---

## 5. 分阶段实施路线与工作量评估

| 阶段 | 交付内容 | 核心修改文件 | 预估工作量 |
| --- | --- | --- | --- |
| **Phase 1：macOS Helper 音频采集 + 本地 REPL `emitAudio`** | 1) `computer/audio.rs` 统一状态机、WAV 流式编码器、时长/体积上限与单活锁<br>2) `macos_audio_tap.rs`（macOS 14.2+ Process Tap）+ `macos_sck.rs`（macOS 13–14.1 `SCStream` 音频回退）<br>3) `helper_protocol.rs`（`Info.plist` 加 `NSAudioCaptureUsageDescription`）与 `macos_helper_app.rs`（`audio.*` RPC + HUD + 锁屏/Abort 中止）<br>4) `repl/{mod.rs,docs.rs}` 新增 `startAudioRecording`/`stopAudioRecording`/`emitAudio` 与单测 | `crates/bifrost-automation/src/computer/{audio.rs,macos_audio_tap.rs,macos_sck.rs,macos_helper_app.rs,helper_protocol.rs,mod.rs}`<br>`crates/bifrost-automation/src/repl/{mod.rs,docs.rs,tests.rs}` | **3–4 人日** |
| **Phase 2：Windows WASAPI Loopback + Linux PipeWire/PulseAudio** | 1) `windows_audio.rs`：WASAPI Loopback（支持 Win11 Process Exclusion）+ 24 kHz 立体声重采样<br>2) `linux_audio.rs`：运行时 `dlopen` `libpulse-simple.so.0` + `pw-record`/`parec` 降级，确保 musl/armv7 零 C 静态链接依赖<br>3) 跨平台权限诊断集成进 `permissions.rs`（`bifrost computer status` 展示 `system_audio_recording` 就绪度） | `crates/bifrost-automation/src/computer/{windows_audio.rs,linux_audio.rs}`<br>`crates/bifrost-automation/src/permissions.rs` | **3–4 人日** |
| **Phase 3：MCP `audio` 内容块 + E2EE v3 远端分片传输 + ASR 桥接** | 1) `remote_mcp.rs` 支持 `audios[]` -> MCP `{ type: "audio", data, mimeType }` 内容块<br>2) 远端大音频（> 512 KiB）走 E2EE v3 分片拉取 + SHA-256 校验 + 远端阅后即焚<br>3) 可选 CLI/REPL 便捷入口将录制 WAV 交给 `bifrost-asr` 离线转写 | `crates/bifrost-cli/src/commands/remote_mcp.rs`<br>`crates/bifrost-cli/src/commands/remote/`<br>`skills/bifrost-computer-use/SKILL.md` | **2–3 人日** |

**总计预估**：**8–11 人日**（建议按 Phase 1 -> Phase 2 -> Phase 3 独立 PR 交付，每阶段均配套 90% 覆盖率单测与 `human_tests/` 真实音频播放验收用例）。

---

## 6. 关键决策结论

1. **可行性结论**：高可行性、低架构风险。Bifrost 已具备 `Bifrost Computer Use.app` 权限载体、`ScreenCaptureKit` 动态绑定、锁屏/敏感应用/Esc 护栏以及 E2EE v3 分片文件传输基础设施，可直接复用。
2. **macOS 首选 CoreAudio Process Tap（14.2+）+ SCStream 音频回退（13.0+）**：既能以最小权限（仅系统音频）低延迟采集，又不破坏旧版 macOS 兼容性。
3. **远端传输严禁大 WAV 直接塞进 JSON 文本**：必须采用 `emitAudio` 独立媒体通道 + 512 KiB 以上走 E2EE v3 分片拉取，同时保持用户系统音量与静音状态不被篡改。
