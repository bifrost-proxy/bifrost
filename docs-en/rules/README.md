> **English** | [中文](../../docs/rules/README.md)

# Bifrost Rules Reference

This directory describes rule protocols by category. Start with [Rule syntax](../rule.md), [Matching patterns](../pattern.md), and [Operation reference](../operation.md), then use the category pages below.

## Navigation

- [Standalone switches and process identification](./routing.md)
- [Proxy protocols, accounts and certificates](./proxy-setup.md)
- [Policy Center](./policy-center.md)
- [Routing rules](./routing.md), including `proxy`, `proxy-https`, `pac` and [Shadowsocks and Trojan over TCP and UDP](./routing.md#native-shadowsocks-and-trojan)
- [Request modification rules](./request-modification.md)
- [Response modification rules](./response-modification.md)
- [URL manipulation rules](./url-manipulation.md)
- [Body manipulation rules](./body-manipulation.md)
- [Delay and throttling rules](./timing-throttle.md)
- [Status code and redirect rules](./status-redirect.md)
- [Filters](./filters.md)
- [WebSocket rules](./websocket.md)
- [Script rules](./scripts.md)
- [Rule matching patterns](./patterns.md)
- [Rule priority and execution order](./rule-priority.md)

## Quick Capability Index

### 1) Routing & Forwarding

- `host` / `xhost`, `http` / `https`, `ws` / `wss`, `http3` / `h3`, `upstreamUnsafeSsl`
- `proxy` / `proxy-https` / `pac`, [`shadowsocks` / `trojan` (TCP & UDP)](./routing.md#native-shadowsocks-and-trojan)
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
