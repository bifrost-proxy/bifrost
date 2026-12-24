> **English** | [中文](../docs/README.md)

# Bifrost Documentation Overview

This directory is the complete English documentation index for Bifrost, mirroring `docs/` across four sections: Getting Started, Core Features & Remote, Rule System, and Engineering & Architecture.

## Getting Started

- [Project overview](./overview.md) — Positioning, core capabilities, and product forms
- [Installation and startup](./getting-started.md) — One-line installer, Homebrew, npm, desktop app, source build, and first launch
- [Desktop installation and build](./desktop.md) — Tauri desktop app install, CLI integration, updates, uninstall, and local build
- [Connect a mobile device to Bifrost](./mobile-proxy.md) — iPhone, iPad, and Android Wi-Fi proxy setup and CA trust
- [CLI quick start](./cli-quick-start.md) — Task-oriented CLI workflows for daily debugging and collaboration

## Core Features & Remote

- [CLI command reference](./cli.md) — All top-level commands, subcommands, flags, traffic queries, and environment variables
- [Proxy protocols, accounts and certificates](./rules/proxy-setup.md) — HTTP, SOCKS5, HTTPS, Shadowsocks, Trojan, Hysteria 2, TUIC v5, and WireGuard setup and CAs
- [Policy Center](./rules/policy-center.md) — Device account issuance, protocol/account routing, sing-box rule sets, and local QUIC diagnostics
- [Client remote administration guide](./client-admin.md) — Manage another Bifrost directly over its Admin API, including the dedicated HTTPS admin listener
- [IM Agent Manager guide](./agent-manager.md) — Per-provider Manager mode, isolated workspaces, async worker progress cards, Git worktrees, and cross-device dispatch
- [Agent Skill installation guide](./agent-skill.md) — Install Bifrost Agent Skills and understand the Client vs. Remote Invoke boundary
- [Breakpoint user guide](./breakpoint.md) — Pause, inspect, edit, and resume matched HTTP requests and responses
- [Request replay guide](./replay.md) — Request collections, history, and rule-aware replay
- [Scripts management and development guide](./scripts.md) — QuickJS runtime objects, recipes, and sandbox configuration
- [Values guide](./values.md) — Global Values and embedded rule-file blocks in rules and scripts

## Rule System

- [Rule engine and syntax](./rule.md) — Rule anatomy, multiline blocks, `@rule` references, save validation, global `Default` rule, share links, and auto TLS boundaries
- [Matching patterns](./pattern.md) — Complete specification for Domain, IP/CIDR, Wildcard, PathWildcard, Regex, and negated rules
- [Operations and template variables](./operation.md) — Value types, template variables, data formats, aliases, and full protocol index
- [Rules protocol reference](./rules/README.md) — Protocol-by-protocol guides for routing, request/response rewrites, URL/Body ops, filters, scripts, and WebSocket

## Engineering & Architecture

- [Project structure and modules](./architecture.md) — Rust workspace crates, web, desktop, and site layout
- [Test coverage mechanism](./coverage.md) — Merged unit, integration, and E2E coverage and the 90% ratchet gate
