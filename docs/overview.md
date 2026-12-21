> **中文** | [English](../docs-en/overview.md)

# Bifrost 是什么

Bifrost 是一个由 Rust 编写的高性能代理服务器，灵感来源于 Whistle，但目标不只是“转发请求”，而是把规则、脚本、流量观测、TLS MITM 与回放工作流整合进同一套体验里。

## 适合谁

- 需要本地代理做接口调试的后端与前端开发者
- 需要抓包、改写请求或验证边界场景的测试工程师
- 需要自定义脚本逻辑和复杂规则编排的高级用户
- 需要桌面端工作流的网络调试与协议排查场景

## 核心能力

- 多协议代理与加密入口：支持 HTTP/1.1、HTTP/2、HTTP/3、HTTPS、SOCKS5、WebSocket、SSE、gRPC，以及 [Shadowsocks、Trojan、Hysteria 2、TUIC v5 和 WireGuard](./rules/proxy-setup.md)（TCP/UDP）独立监听与多用户认证
- [策略中心](./rules/policy-center.md)：支持按设备下发账号、按协议/账号分流、发布 sing-box 规则集、版本回滚与本机 QUIC 诊断
- TLS MITM 与细粒度控制：支持 CA 管理、按规则/域名/应用/客户端 IP 控制拦截或透传
- 强大的[规则系统](./rule.md)：支持路由、动态出口订阅、请求/响应改写、Mock、HTML/CSS/JS 注入、延迟限流、全局 `Default` 规则与可校验分享链接
- 交互式调试：支持 [Breakpoint 断点暂停改包](./breakpoint.md)、[请求重放](./replay.md)与超级性能模式实时观测
- [QuickJS 沙箱脚本](./scripts.md)：支持 Request、Response、真流式 SSE（`resStreamScript`）、Decode 与二进制协议 Parser（`bp`）脚本
- 临时端口绑定：一个常驻代理服务按入口端口隔离多个任务的规则与流量
- 双模远程协作：支持直连 Admin API 的 [Client 远程管理](./client-admin.md)，以及通过 Relay 与授权策略执行远端文件与命令的 `bifrost remote`
- AI / IM 集成：支持 [Agent Skill](./agent-skill.md) 安装与飞书/微信 IM Gateway 通道

## 产品形态

- `CLI`：适合脚本化、集成和服务化部署
- `Desktop`：适合日常代理调试和本地使用
- `Web UI`：适合流量检视、规则管理和可视化操作
