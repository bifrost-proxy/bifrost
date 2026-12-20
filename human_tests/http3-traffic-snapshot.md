# HTTP/3 流量详情一致性

在仓库根目录执行。使用独立数据目录和回环端口，保留客户端证书校验。

## H3-01 中断响应

执行 `cargo test --locked -p bifrost-proxy --all-features --test upstream_http3_e2e interrupted_http3_body_keeps_the_status_and_records_the_stream_failure -- --exact --nocapture`。用例启动真实 HTTP/3 源站和本地代理，依次通过普通 HTTP 代理和解码后的 CONNECT 发送请求。客户端读到 `first` 后通知源站断开。确认两条链路都保留 200 状态码、5 个已接收字节和上游中断错误。

## H3-02 并发读取

执行 `cargo test --locked -p bifrost-admin --all-features --lib traffic_snapshot_keeps_body_size_and_error_together -- --nocapture`。用例在临时 SQLite 数据库内交替提交两个版本，另一个线程读取完整详情。每次读取都应得到同一版本的字节数和错误信息，最终版本应为 5 字节并带有错误。
