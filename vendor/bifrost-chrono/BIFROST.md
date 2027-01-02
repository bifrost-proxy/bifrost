# Bifrost 时间兼容库

这是项目自行维护的私有包。来源为 [chrono 0.4.46](https://crates.io/crates/chrono/0.4.46)，上游提交 `99a1d562396591b6b6785c976a902596aa1a0d27`，发布归档的 SHA-256 为 `5431821880927e54cba8ee9780c01a498b96e7ae3e8fc9916bdd85c073c1e8cb`。原始许可和版权见 [LICENSE.txt](LICENSE.txt)。

导入时保留了上游 src、tests、README、CITATION 和许可文件。清单基于 Cargo.toml.orig，包名改成 bifrost-chrono，保留库名 chrono，禁止发布并使用独立工作区。应用使用路径依赖，两个主工作区共用同一份实现。

源文件按项目 Rustfmt 规范排版，许可证仅规范化文件末尾空行。发布包省略了两份移动平台测试数据，从同一提交的 tests 目录补齐。它们只用于解析测试，SHA-256 如下。

- [android/tzdata](https://github.com/chronotope/chrono/blob/99a1d562396591b6b6785c976a902596aa1a0d27/tests/android/tzdata) 为 `13d8d2f8ff68377530a61bc79791c474f93eef08879ca4478d2c39d5d2f8d12e`。
- [ohos/tzdata](https://github.com/chronotope/chrono/blob/99a1d562396591b6b6785c976a902596aa1a0d27/tests/ohos/tzdata) 为 `562eeec1a61e6d46a9b32bf5c49bddbab6d23a55c84048047675805a90bbd634`。

## 与上游的差异

项目没有使用 rkyv 归档，已删除该可选功能及专属测试，避免独立测试锁文件引入存在 RUSTSEC-2026-0235 公告的旧版本。上游只在测试中使用 bincode，五个非自描述格式测试已改用 postcard，保留时间和可选字段的往返断言。产品持久化格式保持不变。

Windows 时区实现直接使用 windows-sys 0.101 的 Win32_System_Time 和 Foundation 接口，最低 Rust 版本调整为 1.85。删除上游自生成的 Win32 声明和生成器一致性测试，保留并在 Windows 上执行对照系统时区转换结果的测试。测试先检查系统调用成功，再读取输出缓冲区。

## 维护边界

现有调用依赖 UTC 和本地时钟、日期运算、格式化、RFC 3339、Serde 持久化及跨平台时间转换。升级时必须保持历史时间字符串和日志文件名兼容。新功能优先使用项目已引入的 Jiff。定时任务的 IANA 数据来自 Jiff，不在此目录冻结时区数据。

路径依赖可能被注册表审计跳过。每次依赖审计应人工复核 [上游公告](https://rustsec.org/packages/chrono.html) 和平台时区实现，按适用性回移修复。上游停止维护的公告仍适用于本副本的来源。不要把更改包名当作上游修复。

## 验证

在仓库根目录运行 `cargo test --manifest-path vendor/bifrost-chrono/Cargo.toml --locked --features serde --lib --test bifrost`，再运行根和桌面测试。独立测试锁文件不参与产品构建。CI 中的 Linux 单元测试会运行相同命令。更新此包时另行执行 `cargo audit --file vendor/bifrost-chrono/Cargo.lock --deny unmaintained --deny unsound --deny yanked`。

## 每周上游复核

[自动检查](../../scripts/ci/check_chrono_upstream.py) 以 0.4.46 发布归档和两个已审阅的 RustSec 公告为基准。RUSTSEC-2020-0159 已由上游 0.4.20 修复，RUSTSEC-2026-0543 记录上游停止维护。出现新版本、撤回、校验值变化或公告增删改时，先审阅差异、回移必要修复并复测，再更新脚本中的基准并在此记录结论。
