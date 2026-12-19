# 管理专用 HTTPS 入口

## 前置条件

Linux 或 macOS 测试机、带真实 WebUI 的本次构建、OpenSSL 3、Python 3。可选浏览器验证使用 Linux Chromium、Playwright 与 NSS certutil。独立数据目录、临时回环端口和一次性测试密码。禁止使用真实凭据、系统信任库、公共服务或关闭证书验证。

设定 `CHROMIUM_BIN` 指向测试浏览器，运行 `BIFROST_BIN="$PWD/target/debug/bifrost" python3 e2e-tests/tests/test_admin_https.py --browser "$CHROMIUM_BIN" --evidence "$(mktemp -d)"`。不带两个可选参数只验协议和 CLI，不能将浏览器记为已通过。

## TC-AHTTPS-01 默认和配置边界

1. 只启用普通回环代理，检查原 HTTP 管理状态和未占用的管理端口。
2. 分别试用配置缺项、不匹配的私钥或 SAN、无效 PEM、占用主代理端口、组/其他用户可读的测试私钥。
3. 改用独立端口、专用测试 CA 签发的叶和 0600 私钥，保留远程访问关闭状态。

预期默认没有 HTTPS 管理监听，错误配置启动失败且不打印私钥。正确配置验证通过，未设密码或未启用远程时请求返回 403。本地 HTTP 仍可用。

## TC-AHTTPS-02 身份、登录与代理隔离

1. 用测试 CA 和 127.0.0.1 验证 TLS 1.2/1.3，再改用非签发 CA 或错误主机名。
2. 本地设密码，执行 `admin remote enable --https-only`。用指定的 Host 和 Origin 查询登录状态，登录并携带 JWT 或 Cookie 查看配置、订阅两个 SSE 入口、执行流式搜索并升级 WSS。
3. 验证未登录、错误来源、缺少浏览器 CSRF 头、公开证书路径、CONNECT 和绝对 URI 的拒绝响应。让普通代理和独立 HTTPS 正向代理读取本机测试站。
4. 本地关远程管理，重试已登录请求。重新启用后重启，改用证书 SAN 中的 DNS 名 localhost 重做鉴权。

预期仅正确名称和 CA 可验证。回环直连也要登录，转发头不能授予本地权限。Cookie 含 Secure、HttpOnly 与 SameSite=Strict。已登录 SSE 响应头为 text/event-stream，搜索收到 done 事件，WSS 升级 101。原两个代理都返回 echo。关闭后新请求 403，重启后 DNS 名通过。

## TC-AHTTPS-03 真实浏览器

1. 独立空配置打开管理 HTTPS，确认 CA 不受信时拒绝加载。
2. 仅在第二个临时 HOME 的 NSS 数据库导入测试 CA 公共证书，再打开同一 URL。
3. 确认显示登录页，登录后确认 Activity，再打开 Traffic，检查同源配置 API、受保护 Cookie、实际 WSS 入站消息和两张截图。

预期不使用忽略证书错误参数，网页在安全上下文中完成登录及实时通信。无浏览器或无 NSS 支持时明确记录未通过阶段。

## TC-AHTTPS-04 远程授权与回退边界

1. 设置密码后，在测试实例本地执行 `admin remote enable --https-only`。确认状态显示 HTTPS only。开启、关闭和普通重新开启均只作用于已选择的入口。删除启动配置后重启，主端口仍只允许本机管理。
2. 有第二个本机私网 IPv4 地址时，给脚本增加 `--peer-source <本机私网 IPv4>`。目标保持回环，确认登录审计记录实际非回环源地址、HTTPS 鉴权、SSE、WSS 和明文拒绝。没有可用源地址时单独记录未测。
3. 使用 IPv6 回环 `[::1]` 和匹配的 IP SAN 复验登录及流式请求。显式恢复测试实例的原 HTTP 模式后，确认 HTTPS 管理入口拒绝新请求。测试结束禁用远程访问。

## 清理

脚本关闭自己启动的服务、浏览器和回环站点，删除临时数据、密钥及信任库。截图只保存未输入密码的登录页和自建回环站点的测试流量页，核对后清理调用方指定的证据目录。
