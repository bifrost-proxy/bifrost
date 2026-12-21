---
title: "Rules Protocol Reference"
description: "Bifrost Rules syntax and capability catalog organized by protocol category."
editLink: false
---

> This page is automatically synced from `docs-en/rules/README.md`.
> **English** | [中文](../../../reference/rules/)

# Bifrost Rules Reference

This directory describes rule protocols by category. Start with [Rule syntax](../rule-engine), [Matching patterns](../patterns), and [Operation reference](../operations), then use the category pages below.

## Navigation

- [Standalone switches and process identification](./routing)
- [Proxy protocols, accounts and certificates](./proxy-setup)
- [Policy Center](./policy-center)
- [Routing rules](./routing), including `proxy`, `proxy-https`, `pac` and [Shadowsocks and Trojan over TCP and UDP](./routing#native-shadowsocks-and-trojan)
- [Request modification rules](./request-modification)
- [Response modification rules](./response-modification)
- [URL manipulation rules](./url-manipulation)
- [Body manipulation rules](./body-manipulation)
- [Delay and throttling rules](./timing-throttle)
- [Status code and redirect rules](./status-redirect)
- [Filters](./filters)
- [WebSocket rules](./websocket)
- [Script rules](./scripts)
- [Rule matching patterns](./patterns)
- [Rule priority and execution order](./rule-priority)

## Quick Capability Index

### 1) Routing & Forwarding

- `host` / `xhost`, `http` / `https`, `ws` / `wss`, `http3` / `h3`, `upstreamUnsafeSsl`
- `proxy` / `proxy-https` / `pac`, [`shadowsocks` / `trojan` (TCP & UDP)](./routing#native-shadowsocks-and-trojan)
- `subscribe` / `node` / `select`, `dns`, `redirect`, `file` / `tpl` / `rawfile`, `tunnel`

### 2) Request Modification

- Headers & Cookies: `reqHeaders`, `reqCookies`, `auth`, `forwardedFor`, `headerReplace`
- Method & Metadata: `method`, `ua`, `referer`, `reqType`, `reqCharset`, `reqCors`
- Body & Timing: `reqBody`, `reqPrepend`, `reqAppend`, `reqReplace`, `params` (`reqMerge`), `reqDelay`, `reqSpeed`

### 3) Response Modification & Content Injection

- Headers & Cookies: `resHeaders`, `resCookies`, `resCors`, `resType`, `resCharset`, `cache`, `attachment`, `responseFor`, `trailers`, `headerReplace`
- Body & Status: `resBody`, `resPrepend`, `resAppend`, `resReplace`, `resMerge`, `statusCode`, `replaceStatus`, `resDelay`, `resSpeed`
- Injection: `htmlAppend` / `htmlPrepend` / `htmlBody`, `jsAppend` / `jsPrepend` / `jsBody`, `cssAppend` / `cssPrepend` / `cssBody`

### 4) URL Manipulation

- `urlParams`, `urlReplace` (`pathReplace`)

### 5) Scripts & Decode

- `reqScript`, `resScript`, `resStreamScript`, `decode`, `bp` + `decode://bp`

### 6) TLS, Control & Filters

- `tlsIntercept` / `tlsPassthrough`, `tlsOptions`, `upstreamUnsafeSsl`, `sniCallback`
- `includeFilter` / `excludeFilter`, `passthrough`, `delete`, `skip`, `enable` / `disable`, `devtools`, `breakpoint`
