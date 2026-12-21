---
title: "规则协议手册"
description: "按协议类别组织的 Bifrost Rules 语法与能力目录。"
editLink: false
---

> 此页面由 `docs/rules/README.md` 自动同步生成。
> **中文** | [English](../../en/reference/rules/)

# Bifrost 规则协议手册

本目录用于按“协议”拆分说明规则的具体能力（如路由、请求/响应修改、脚本、WebSocket 等）。

在阅读本目录前，建议先了解整体语法与基础概念：

- 规则整体语法：[rule.md](../rule-engine)
- URL 匹配（pattern）：[pattern.md](../patterns)
- 操作指令（operation/value/模板变量/Values 引用）：[operation.md](../operations)

---

## 文档导航

- [无匹配器开关与进程识别](./routing)
- [代理协议、账号与证书配置](./proxy-setup)
- [策略中心](./policy-center)
- 匹配模式详解：[patterns.md](./patterns)
- 规则优先级与执行顺序：[rule-priority.md](./rule-priority)
- 路由与转发规则：[routing.md](./routing)
- 请求修改规则：[request-modification.md](./request-modification)
- 响应修改规则：[response-modification.md](./response-modification)
- URL 操作规则：[url-manipulation.md](./url-manipulation)
- Body 操作规则：[body-manipulation.md](./body-manipulation)
- 状态码与重定向：[status-redirect.md](./status-redirect)
- 延迟与限速规则：[timing-throttle.md](./timing-throttle)
- 过滤器规则：[filters.md](./filters)
- 脚本规则：[scripts.md](./scripts)
- WebSocket 规则：[websocket.md](./websocket)

---

## 快速索引（按能力分类）

### 1) 路由与转发

- `host` / `xhost`
- `http` / `https`
- `ws` / `wss`
- `http3` / `h3`
- `upstreamUnsafeSsl`
- `proxy` / `proxy-https` / `pac`
- [`shadowsocks` / `trojan`（TCP 和 UDP）](./routing#原生-shadowsocks-和-trojan)
- `redirect`
- `file` / `tpl` / `rawfile`
- `tunnel`

详见：[routing.md](./routing)、[status-redirect.md](./status-redirect)

### 2) 请求修改

- 头部/Cookie：`reqHeaders`、`reqCookies`、`auth`、`forwardedFor`
- 方法与常用字段：`method`、`ua`、`referer`、`reqType`、`reqCharset`
- CORS：`reqCors`
- Body：`reqBody`、`reqPrepend`、`reqAppend`、`reqReplace`、`params`（兼容别名 `reqMerge`）
- 延迟与限速：`reqDelay`、`reqSpeed`
- DNS / 上游协议：`dns`、`http3` / `h3`

详见：[request-modification.md](./request-modification)、[body-manipulation.md](./body-manipulation)、[timing-throttle.md](./timing-throttle)、[routing.md](./routing)

### 3) 响应修改

- 头部/Cookie/CORS：`resHeaders`、`resCookies`、`resCors`
- 常用响应字段：`resType`、`resCharset`、`cache`、`attachment`、`responseFor`、`trailers`
- Body：`resBody`、`resPrepend`、`resAppend`、`resReplace`、`resMerge`
- 状态码：`statusCode` / `replaceStatus`
- 延迟与限速：`resDelay`、`resSpeed`

详见：[response-modification.md](./response-modification)、[body-manipulation.md](./body-manipulation)、[status-redirect.md](./status-redirect)、[timing-throttle.md](./timing-throttle)

### 4) URL 操作

- `urlParams`
- `urlReplace`

详见：[url-manipulation.md](./url-manipulation)

### 5) 脚本与 decode

- `reqScript` / `resScript` / `resStreamScript`
- `decode`
- `bp` + `decode://bp`

详见：[scripts.md](./scripts)（脚本规则）与 [../scripts.md](../scripting)（管理端 Scripts 使用与开发指南）

### 6) TLS / DevTools / 控制规则

- `tlsIntercept` / `tlsPassthrough`
- `tlsOptions` / `upstreamUnsafeSsl` / `sniCallback`
- `passthrough` / `tunnel`
- `devtools`
- `breakpoint`

详见：[routing.md](./routing)、[../operation.md](../operations)、[../breakpoint.md](../breakpoint) 与 [filters.md](./filters)

### 7) WebSocket

- `ws` / `wss`

详见：[websocket.md](./websocket)
