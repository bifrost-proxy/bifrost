---
title: "Bifrost 文档"
description: "Bifrost 中文与英文文档入口：快速上手、代理协议与远程管理、规则系统与工程参考。"
editLink: false
---

# Bifrost 文档

从这里进入 Bifrost 的安装、代理协议配置、规则系统、远程管理与调试参考。

> **中文** | [English Documentation](../en/reference/)

## 快速开始

- [项目概览](../getting-started/overview) — 了解 Bifrost 的定位、产品形态与核心能力
- [安装与启动](../getting-started/installation) — CLI、桌面端与源码构建安装方式及管理端入口
- [移动端连接 Bifrost](../getting-started/mobile-proxy) — iOS / Android 连接电脑端代理与 CA 信任
- [CLI 快速开始](../getting-started/cli-quick-start) — 按实际任务场景快速上手常用工作流

## 核心功能与远程

- [文档总览](../reference/) — 完整目录与推荐阅读路径
- [CLI 详细命令](../reference/cli) — 全部命令、子命令、参数与环境变量参考
- [代理协议、账号与证书](../reference/rules/proxy-setup) — HTTP、SOCKS5、HTTPS、Shadowsocks、Trojan、Hysteria 2、TUIC v5 与 WireGuard 配置
- [策略中心](../reference/rules/policy-center) — 设备账号发放、sing-box 订阅、路由策略与 QUIC 诊断
- [Client 远程管理](../reference/client-admin) — 通过 Admin API 直连管理远端 Bifrost
- [Agent Skill 安装说明](../reference/agent-skill) — 为 AI Coding Agent 安装 Bifrost 技能
- [Breakpoint 断点调试](../reference/breakpoint) — 暂停、检查并修改 HTTP 请求与响应
- [请求重放说明](../reference/replay) — 保存、组织与重放 HTTP / SSE / WebSocket 请求
- [脚本开发与沙箱](../reference/scripting) & [Values 使用说明](../reference/values) — QuickJS 脚本与变量复用

## 规则系统

- [规则引擎与语法](../reference/rule-engine) — 规则结构、默认规则 `Default`、分享链接与自动 TLS 解包边界
- [匹配模式](../reference/patterns) — 域名、IP/CIDR、通配符、路径通配与正则匹配规范
- [操作符与模板变量](../reference/operations) — Value 类型、模板变量与完整协议速查
- [规则协议手册](../reference/rules/) — 按协议分类查阅路由、请求/响应改写、Body 注入、过滤与脚本规则

## 工程与架构

- [项目结构与模块说明](../reference/architecture) — Rust Workspace 与各 crate 职责
- [测试覆盖率机制](../reference/coverage) — 单元、集成与 E2E 合并覆盖率门禁
