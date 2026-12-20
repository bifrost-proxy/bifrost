# 设置中的账号策略与动态下发

使用隔离的数据目录、回环管理端口、临时账号及 sing-box 1.14。保持系统代理不变。不要把真实设备凭据写进测试数据或截图。

## AP-01 设置与账号草稿

1. 使用带 VPN 监听器的 Bifrost 打开旧入口 /_bifrost/policy。确认转到设置中的策略中心，桌面子菜单纵向排列。
2. 在共享方案中新增 family-test，给 family.example.org 选择设备直连。保存到草稿，校验通过。新增临时 TUIC 绑定 family-device，出口选 auto，在账号策略中关联该方案。
3. 发布并刷新，关联仍在。切换深色主题查看下发状态和历史，回滚前一版，确认新增方案消失。将窗口缩到 390px 宽，确认可以使用菜单选择器。

## AP-02 两个真实隧道账号

1. 使用同一测试入口的两个 TUIC 账号运行 sing-box，验证旧五份规则、按名称拉取及缓存。撤销其一，重启入口后仅该账号不可获取，再回滚。
2. 通过 CLI 发布同一共享方案，只有第一个账号覆盖 private.voice.test，选设备直连、系统 DNS、仅 IPv4、允许 UDP 443。检查覆盖项不会发给另一个账号。检查 CIDR 拒绝、按账号查询和版本统计。
3. 用模板实际拉取十五份规则，查询 private.voice.test 的 AAAA 应得到成功空回答，mapped.test 的 A 应得到 FakeIP。回滚后再次拉取应无账号覆盖。

## AP-03 设备配置兼容

使用隔离实例分别创建设备并导出五种协议的配置。核对文件和二维码内容一致，运行真实 sing-box 下载规则并检查吊销。测试完成后销毁临时数据目录。

对应执行入口为 web/tests/ui/policy-center.spec.ts、e2e-tests/tests/test_tuic_rule_feed.py 和 e2e-tests/tests/test_policy_devices.py。
