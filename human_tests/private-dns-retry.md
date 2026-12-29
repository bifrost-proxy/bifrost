# 私网 DNS 丢包恢复

## DNS-01 丢失首次响应后重新发现服务

在 Mac 开发机执行 `cargo test -p bifrost-vpn probe_recovers_lost_service_and_address_queries`。回环 WireGuard 对端丢弃每个不同 DNS 请求的第一份报文。确认三秒内可发现 Sill 7455、设备地址和授权列表。随后执行 `cargo test -p bifrost-vpn retries_are_bounded`，确认否定响应终止重试，重复响应不能恢复旧记录。

## DNS-02 实际网关授权和撤权

构建调试版 bifrost 和 bifrost-vpn 单测程序。将 BIFROST_BIN 和 BIFROST_VPN_TEST_BIN 分别指向这两个程序的绝对路径，执行 `python3 e2e-tests/tests/test_native_vpn.py`。确认独立网关签发的双端身份可发现服务，TCP、UDP 和 Ping 通过，撤权后发现结果清空。测试使用临时身份，不占用正在运行的隧道。
