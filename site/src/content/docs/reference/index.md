---
title: "文档总览"
description: "Bifrost 文档目录与推荐阅读路径。"
editLink: false
---

> 此页面由 `docs/README.md` 自动同步生成。
> **中文** | [English](../en/reference/)

# Bifrost 文档总览

本目录是 Bifrost 的完整中文文档索引，按「开始使用 → 核心功能与远程 → 规则系统 → 工程与架构」组织，方便按任务查找并避免跨文件重复阅读。

## 开始使用

- [项目概览](../getting-started/overview) — 了解 Bifrost 的定位、核心能力与产品形态
- [安装与启动](../getting-started/installation) — 一键脚本、Homebrew、npm、桌面端与源码安装及首次启动
- [桌面版安装与构建](../getting-started/desktop) — Tauri 桌面端安装、与 CLI 协同、更新、卸载与源码构建
- [移动端连接 Bifrost](../getting-started/mobile-proxy) — iPhone、iPad 与 Android 连接局域网代理及 CA 信任
- [CLI 快速开始](../getting-started/cli-quick-start) — 按常见调试与协作场景快速上手 CLI 工作流

## 核心功能与远程

- [CLI 详细命令](./cli) — 所有顶层命令、子命令、参数、流量检索与环境变量参考
- [代理协议、账号与证书配置](./rules/proxy-setup) — HTTP、SOCKS5、HTTPS、Shadowsocks、Trojan、Hysteria 2、TUIC v5 与 WireGuard 双端配置及证书管理
- [策略中心](./rules/policy-center) — 设备账号分配、按协议/账号分流、sing-box 规则集订阅与 QUIC 本机诊断
- [Client 远程管理使用手册](./client-admin) — 通过 Admin API 直连管理另一台 Bifrost（含独立 HTTPS 管理端口）
- [IM Agent Manager 使用手册](./agent-manager) — Provider 级管家模式、隔离工作区、异步 Worker 进度卡、Git Worktree 与跨设备派发
- [Agent Skill 安装说明](./agent-skill) — 为 AI Coding Agent 安装通用与远程 Skill，厘清 Client 与 Remote Invoke 边界
- [Breakpoint 使用手册](./breakpoint) — 在 WebUI 或 API 中暂停、编辑并放行匹配的 HTTP 请求/响应
- [请求重放说明](./replay) — 请求集合、历史记录与带规则对比重放
- [Scripts 管理与脚本开发指南](./scripting) — QuickJS 运行时对象、示例代码与沙箱配置
- [Values 使用说明](./values) — 全局 Values 与内嵌值块的存储、引用及脚本访问

## 规则系统

- [规则语法与引擎](./rule-engine) — 规则结构、多行语法、规则引用、保存校验、全局 `Default` 规则、分享链接与自动 TLS 解包边界
- [匹配模式](./patterns) — Domain、IP/CIDR、Wildcard、PathWildcard、Regex 与否定匹配完整规范
- [操作符与模板变量](./operations) — 6 种 Value 类型、模板变量、数据格式、别名与全协议索引
- [规则协议手册](./rules/) — 按能力分类查阅路由、请求/响应改写、URL/Body 操作、过滤器、脚本与 WebSocket 规则

## 工程与架构

- [项目结构与模块说明](./architecture) — Rust Workspace、前端、桌面端与文档站模块职责
- [测试覆盖率机制](./coverage) — 单元、集成与 E2E 合并覆盖率度量及 90% 棘轮门禁
