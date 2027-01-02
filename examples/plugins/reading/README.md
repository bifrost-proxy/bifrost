# 私人阅读记录

需求为“记录我读的书名、每次分钟数，并能在手机和报表查看累计时间”。手记和报表使用同一条 summary。每人只能看到自己的累计分钟与最近 20 次记录。书名最多 64 个 UTF-16 单元，不接受链接和模板标记。分钟须为 1–1440 的整数。宿主填入记录归属。状态快照不存书名。管理员具有管理能力，请只用虚构数据演练。

## 从空目录验收

从仓库根目录使用本分支的 CLI。先离线执行以下命令，无需管理身份。若要从本地模板重新生成，可在空目录旁执行 `bifrost plugin dev new journal --id reading --request '记录我的阅读书名和分钟'`，再用 journal 替换以下示例路径。

```bash
bifrost plugin dev components Table --channel feishu
bifrost plugin dev check examples/plugins/reading
bifrost plugin dev test examples/plugins/reading --mount 0 > review.json
jq -e '.valid and .isolated and .passed == 3' review.json
```

从源码构建后运行 `BIFROST_BIN="$PWD/target/debug/bifrost" bash e2e-tests/tests/test_plugin_family.sh`。脚本在空数据目录和随机回环端口生成新包，故意改错第 2 项断言，确认诊断并修复。随后核对安装内容摘要、CLI/MCP/API、跨成员隔离、旧代次、撤权和原 family 回归，结束后清理。只调用匿名视图预览，不发消息。

## 浏览器验证

按[临时服务步骤](../../../human_tests/plugin-center.md)启动专用回环服务，仅在此隔离环境使用以下命令。管理和成员凭据仅留在当前终端，不放入 URL、源文件或报告。P0 应用会话启用后用宿主邀请或插件中心已授权入口进入。

```bash
export BIFROST_PLUGIN_TOKEN="$(plugin init | jq -er .token)"
plugin install examples/plugins/reading
plugin create reading desk --space demo
grant="$(plugin mount desk --provider demo --member local --permissions browse,log)"
member="$(jq -er .token <<<"$grant")"
BIFROST_PLUGIN_TOKEN="$member" plugin view desk journal
BIFROST_PLUGIN_TOKEN="$member" plugin view desk report
```

在该回环端口打开 /_bifrost/apps/reading/desk，使用上一步的合成成员。按[配对验收](../../../human_tests/plugin-development.md)写入两条，重复上面两条 view 命令，两个输出的 tree 相同。执行 `plugin unmount "$(jq -er .mount <<<"$grant")"` 后旧授权应失效。结束服务并清理临时数据。授权组合 1 只有 browse，不能跑含写入的整套样例。

## 开发方式与边界

本次由 Codex 根据上述需求编写模板与测试，并根据真实浏览器结果将被沙箱阻止的表单提交改为 SDK 按钮。dev new 是关键词选模板，不会将任意自然语言编译成业务规则。无需模拟 Runner 或远程模型 API，未做真实 IM 投递。新需求应按[开发指南](../../../crates/bifrost-cli/src/commands/plugin/plugin-dev.md)改写代码并复验。交付目录与 review.json 供审查，签名分发另走已有 release 流程。
