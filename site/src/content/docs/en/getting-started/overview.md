---
title: "Project Overview"
description: "Understand Bifrost positioning, scope, and common use cases."
editLink: false
---

> This page is automatically synced from `docs-en/overview.md`.
> **English** | [中文](../../getting-started/overview)

# What Is Bifrost

Bifrost is a high-performance proxy server written in Rust. It is inspired by Whistle, but its goal is broader than forwarding requests: it combines rules, scripting, traffic observability, TLS MITM, replay, and a Web UI into one workflow.

## Who Should Use It

- Frontend and backend engineers who need a local proxy for API debugging.
- QA engineers who need to capture traffic, rewrite requests, and verify edge cases.
- Advanced users who need custom scripts and complex rule orchestration.
- Teams that need a desktop-friendly workflow for network debugging and protocol inspection.

## Core Capabilities

- Multi-protocol proxy and encrypted listeners: HTTP/1.1, HTTP/2, HTTP/3, HTTPS, SOCKS5, WebSocket, SSE, gRPC, plus dedicated [Shadowsocks, Trojan, Hysteria 2, TUIC v5, and WireGuard](../reference/rules/proxy-setup) (TCP/UDP) listeners with multi-user authentication.
- [Policy Center](../reference/rules/policy-center): device account issuance, protocol/account-scoped routing, sing-box rule sets, revision rollback, and local QUIC diagnostics.
- TLS MITM with fine-grained control: CA management plus rule, domain, application, and client-IP intercept/passthrough policies.
- Expressive [Rule System](../reference/rule-engine): routing, dynamic egress subscriptions, request/response rewrites, mocks, HTML/CSS/JS injection, throttling, global `Default` rule, and verifiable share links.
- Interactive debugging: [Breakpoint](../reference/breakpoint) pause/edit/resume, [Request Replay](../reference/replay), and Super Performance Mode live observability.
- [QuickJS sandbox scripting](../reference/scripting): Request, Response, true streaming SSE (`resStreamScript`), Decode, and binary protocol Parser (`bp`) scripts.
- Temporary port bindings so one long-running service can isolate multiple tasks by entry port.
- Dual remote modes: direct Admin API management via [Client mode](../reference/client-admin), plus Relay-backed authorized remote files and shell commands via `bifrost remote`.
- AI and IM integration: [Agent Skill](../reference/agent-skill) installation and Feishu/Weixin IM Gateway channels.

## Product Forms

- `CLI`: service deployment, scripting, and automation.
- `Desktop`: daily local proxy debugging.
- `Web UI`: visual traffic inspection and rule management.
