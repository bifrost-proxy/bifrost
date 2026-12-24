---
title: "Documentation Overview"
description: "Bifrost documentation directory and recommended reading paths."
editLink: false
---

> This page is automatically synced from `docs-en/README.md`.
> **English** | [中文](../../reference/)

# Bifrost Documentation Overview

This directory is the complete English documentation index for Bifrost, mirroring `docs/` across four sections: Getting Started, Core Features & Remote, Rule System, and Engineering & Architecture.

## Getting Started

- [Project overview](../getting-started/overview) — Positioning, core capabilities, and product forms
- [Installation and startup](../getting-started/installation) — One-line installer, Homebrew, npm, desktop app, source build, and first launch
- [Desktop installation and build](../getting-started/desktop) — Tauri desktop app install, CLI integration, updates, uninstall, and local build
- [Connect a mobile device to Bifrost](../getting-started/mobile-proxy) — iPhone, iPad, and Android Wi-Fi proxy setup and CA trust
- [CLI quick start](../getting-started/cli-quick-start) — Task-oriented CLI workflows for daily debugging and collaboration

## Core Features & Remote

- [CLI command reference](./cli) — All top-level commands, subcommands, flags, traffic queries, and environment variables
- [Proxy protocols, accounts and certificates](./rules/proxy-setup) — HTTP, SOCKS5, HTTPS, Shadowsocks, Trojan, Hysteria 2, TUIC v5, and WireGuard setup and CAs
- [Policy Center](./rules/policy-center) — Device account issuance, protocol/account routing, sing-box rule sets, and local QUIC diagnostics
- [Client remote administration guide](./client-admin) — Manage another Bifrost directly over its Admin API, including the dedicated HTTPS admin listener
- [IM Agent Manager guide](./agent-manager) — Per-provider Manager mode, isolated workspaces, async worker progress cards, Git worktrees, and cross-device dispatch
- [Agent Skill installation guide](./agent-skill) — Install Bifrost Agent Skills and understand the Client vs. Remote Invoke boundary
- [Breakpoint user guide](./breakpoint) — Pause, inspect, edit, and resume matched HTTP requests and responses
- [Request replay guide](./replay) — Request collections, history, and rule-aware replay
- [Scripts management and development guide](./scripting) — QuickJS runtime objects, recipes, and sandbox configuration
- [Values guide](./values) — Global Values and embedded rule-file blocks in rules and scripts

## Rule System

- [Rule engine and syntax](./rule-engine) — Rule anatomy, multiline blocks, `@rule` references, save validation, global `Default` rule, share links, and auto TLS boundaries
- [Matching patterns](./patterns) — Complete specification for Domain, IP/CIDR, Wildcard, PathWildcard, Regex, and negated rules
- [Operations and template variables](./operations) — Value types, template variables, data formats, aliases, and full protocol index
- [Rules protocol reference](./rules/) — Protocol-by-protocol guides for routing, request/response rewrites, URL/Body ops, filters, scripts, and WebSocket

## Engineering & Architecture

- [Project structure and modules](./architecture) — Rust workspace crates, web, desktop, and site layout
- [Test coverage mechanism](./coverage) — Merged unit, integration, and E2E coverage and the 90% ratchet gate
