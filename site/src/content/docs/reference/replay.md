---
title: "请求重放说明"
description: "请求重放能力、集合管理、支持类型与使用建议。"
editLink: false
---

> 此页面由 `docs/replay.md` 自动同步生成。
> **中文** | [English](../en/reference/replay)

# 请求重放说明

Bifrost 提供请求管理与重放能力，用于保存、组织并再次执行已捕获或手工构造的请求，适合排查上游问题、复现异常和回归验证改写规则。

## 功能概览

- 支持 HTTP、HTTPS、SSE、WebSocket 请求重放
- 支持请求集合与文件夹分组
- 自动保留历史记录和执行结果
- 重放时可选择是否应用当前代理规则

## 支持的请求类型

| 类型 | 说明 |
| --- | --- |
| HTTP | 标准 HTTP/HTTPS 请求 |
| SSE | Server-Sent Events 流式请求 |
| WebSocket | WebSocket 双向通信 |

## 常见请求体格式

| 格式 | Content-Type |
| --- | --- |
| JSON | `application/json` |
| XML | `application/xml` |
| Text | `text/plain` |
| HTML | `text/html` |
| JavaScript | `application/javascript` |
| Form Data | `multipart/form-data` |
| URL Encoded | `application/x-www-form-urlencoded` |
| Binary | `application/octet-stream` |

## 推荐工作流

1. 通过 Bifrost 捕获目标请求，或在管理端 **Replay / Collections** 页面新建请求。
2. 在 Traffic 详情中一键发送到 Replay，或把常用请求归档到集合与文件夹。
3. 按需修改 method、URL、headers 或 body，并选择是否开启「应用规则」。
4. 执行重放，对比两次响应的状态码、响应头、正文、耗时与命中规则。

> 说明：确定性 HTTP 请求最适合直接重放；SSE、WebSocket 或携带一次性鉴权凭据的请求可能需要刷新令牌或配合额外会话前置步骤。CLI 侧也可通过 `bifrost traffic replay <id> --patch ...` 触发重放，详见[CLI 详细命令](./cli)。
