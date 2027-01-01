# 离线发布、升级与恢复

在仓库根目录按[调色室指南](../README.md)准备本地服务、plugin 命令和管理凭据。本例使用空测试目录，避免与已有 studio 冲突。命令使用 Bash、jq。真实分发时，发布者和使用者应各自核对公钥，私钥必须放在包和分发目录之外。

## 打包到离线目录

```bash
work="$(mktemp -d)"
publisher="$(plugin release keygen "$work/signing.pk8" | jq -er .publisher)"
plugin release pack examples/plugins/studio --key "$work/signing.pk8" --output "$work/v1.json"
plugin release publish "$work/v1.json" "$work/releases" --publisher "$publisher"
plugin release list "$work/releases" --publisher "$publisher"
plugin release install "$work/releases" studio 1.0.0 --publisher "$publisher"
plugin create studio palette-demo --space demo
plugin run palette-demo paint --key first --input '{"name":"Iris","color":"#7766CC"}'
```

仅复制 releases 中的 index.json 与摘要命名的 JSON 文件即可离线分发。校验公钥必须来自独立的可信渠道。篡改制品、替换公钥、重发同版本和索引与制品不匹配都会被拒绝。也可在插件管理页选择“导入签名制品”，上传单个 v1.json 并填写可信公钥。打包、签名和凭据处理只在本地完成。

## 迁移、回滚与恢复

[upgrade.sh](upgrade.sh) 从原调色室生成 2.0.0。新清单的 data.version 为 2，增加 label 字符串字段及初值，声明 `"migrations":[{"from":1,"add":{"label":"Imported palette"}}]`。多步升级依次声明每一步的 from，可用 `"rename":{"old":"new"}` 重命名字段。不允许覆盖已有字段或跳步。可选 `"dependencies":{"other":"^1.2"}` 要求名为 other 的插件已启用且版本匹配，拒绝循环和破坏现有依赖的禁用或卸载。

```bash
bash examples/plugins/lifecycle/upgrade.sh "$work/studio2"
plugin release pack "$work/studio2" --key "$work/signing.pk8" --output "$work/v2.json"
plugin release publish "$work/v2.json" "$work/releases" --publisher "$publisher"
plugin release install "$work/releases" studio 2.0.0 --publisher "$publisher"
plugin run palette-demo palette
snapshot="$(plugin backup studio | jq -er .backup)"
plugin history studio
plugin rollback studio 1.0.0
plugin restore studio "$snapshot"
plugin audit
```

升级后仍有一个色样。升级、回滚、恢复或卸载前会自动保存当前代码和所有实例数据。回滚选择指定旧版本最新备份，恢复选择具体备份 ID。两者都替换代码和数据，之后新增过实例则拒绝，避免删除新实例。已投递回执、操作历史和当前撤权结果保持不变。history 在卸载后仍可按插件 ID 查询。快照在原库中，需额外准备整库灾备和磁盘空间。

已有未签名目录包除仅改版本号外，需要先核对新旧来源，执行 `plugin history studio` 查看 digest，再用 `plugin install <目录> --replace-digest <当前摘要>`。转为签名包时将该参数传给 release install。签名包后续只接受同一发布者。兼容升级不必重复授权。遇到扩权先审查新动作和权限，再显式传入 `--confirm-permissions` 以撤销旧授权，之后按需重新授予。恢复或回滚也遵循此规则。

管理 API 沿用 `POST /_bifrost/api/plugins` 与管理 token。支持 `{"op":"history","plugin":"studio"}`、`{"op":"backup","plugin":"studio"}`、`{"op":"rollback","plugin":"studio","version":"1.0.0"}` 和 `{"op":"restore","plugin":"studio","backup":"备份ID"}`。release 传 artifact 对象和 publisher 公钥。install 和 release 可选 replace_digest，升级及恢复可选 confirm_permissions。凭据恢复无 HTTP 或 MCP 入口。

## 管理凭据

`plugin init` 一次性输出 token 和 recovery。分别安全保管，切勿发送给 Agent。使用有效管理 token 执行 `plugin credential rotate`，旧库也可借此首次获得恢复码。遗失 token 时在本机执行 `plugin credential recover`，按提示输入恢复码。两种操作均仅显示一次新 token 和新恢复码，旧值同时失效。更新当前终端凭据并重新登录 Web。若两者都遗失，没有免验证找回入口。测试完成后清理本次临时目录，正式签名私钥需独立安全备份。
