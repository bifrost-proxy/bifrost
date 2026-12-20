# TUIC 隧道内规则集

在仓库根目录将 BIFROST_BIN 指向新编译的 bifrost，将 SING_BOX_BIN 指向 sing-box 1.14 或更高版本。使用隔离目录与回环端口，不改系统代理。

1. 执行 `python3 -B e2e-tests/tests/test_tuic_rule_feed.py`。只启用 TUIC 认证和策略中心。检查真实客户端下载五个用途视图和指定集合，默认与显式格式的返回内容一致。未注册格式返回 400。发布后客户端自动刷新，回滚恢复原值，撤销权限后读取返回 404。用系统监听列表确认 Bifrost 没有额外监听规则端口。
2. 执行 `python3 -B e2e-tests/tests/test_policy_center.py` 和 `python3 -B e2e-tests/tests/test_udp_tunnels.py`。确认独立订阅、普通 TUIC 与其他 UDP 协议的认证、转发、拒绝和回滚仍然通过。
