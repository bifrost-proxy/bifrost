---
name: "bifrost-remote"
description: "兼容入口：Remote Invoke 与远端桌面/浏览器自动化技能已整合到统一多文件技能目录 skills/bifrost/，请优先安装并阅读 skills/bifrost/SKILL.md。"
---

# Bifrost Remote Invoke（已整合至 `skills/bifrost/`）

原独立的 `bifrost-remote` 技能已合并到统一的 `bifrost` 多文件技能目录中，避免会话初始化重复占用上下文 token，并支持按需加载参考文档：

- 统一入口路由：[skills/bifrost/SKILL.md](skills/bifrost/SKILL.md)
- Remote Invoke（配对连接、Shell/长任务、文件操作与断点续传、远端流量、macOS 防休眠）：[skills/bifrost/references/remote-invoke.md](skills/bifrost/references/remote-invoke.md)
- 远端/本机桌面与浏览器自动化（`remote doctor`/`setup`、持久化 QuickJS `remote repl`、`remote mcp`、`remote computer`、`remote browser`）：[skills/bifrost/references/remote-automation.md](skills/bifrost/references/remote-automation.md)

执行 `bifrost install-skill --tool all -y` 即可自动安装完整的 `bifrost/` 目录（含 `SKILL.md` 及全部 `references/*.md`），并自动清理标准技能根目录中旧的 `bifrost-remote/` 目录。
