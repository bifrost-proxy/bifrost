---
title: "匹配模式"
description: "域名、IP/CIDR、通配符、路径通配、正则与否定规则的完整匹配规范。"
editLink: false
---

> 此页面由 `docs/pattern.md` 自动同步生成。
> **中文** | [English](../en/reference/patterns)

# 匹配器

`pattern` 是 Bifrost 规则中的第一部分，用于匹配请求 URL。

## Pattern 类型

Bifrost 支持五种 Pattern 类型，系统会按以下顺序自动检测：

| 类型         | 触发条件                                    | 优先级范围 |
| ------------ | ------------------------------------------- | ---------- |
| Regex        | 以 `/` 开头且以 `/`、`/i`、`/u`、`/iu` 结尾 | 80         |
| PathWildcard | 以 `^` 开头                                 | 60-70      |
| IP           | 符合 IPv4/IPv6/CIDR 格式                    | 70-95      |
| Wildcard     | 包含 `*`、`?` 或以 `$` 开头                 | 40-60      |
| Domain       | 默认类型                                    | 100+       |

所有类型均支持 `!` 前缀表示同协议否定排除规则（见下文「否定规则」）。

## Domain 匹配

精确匹配域名、端口和路径。

### 格式

```txt
[protocol://]domain[:port][/path]
```

### 协议匹配

| 格式        | 说明               |
| ----------- | ------------------ |
| `http://`   | 仅匹配 HTTP        |
| `https://`  | 仅匹配 HTTPS       |
| `ws://`     | 仅匹配 WebSocket   |
| `wss://`    | 仅匹配 WSS         |
| `tunnel://` | 仅匹配隧道代理     |
| `http*://`  | 匹配 HTTP 和 HTTPS |
| `ws*://`    | 匹配 WS 和 WSS     |
| `//`        | 匹配所有协议       |
| 无协议      | 匹配所有协议       |

### 端口通配符

| 格式  | 示例              | 说明                       |
| ----- | ----------------- | -------------------------- |
| `*`   | `example.com:*`   | 匹配任意端口（必须有端口） |
| `8*`  | `example.com:8*`  | 匹配以 8 开头的端口        |
| `*80` | `example.com:*80` | 匹配以 80 结尾的端口       |
| `8*8` | `example.com:8*8` | 匹配 88、808、8008 等      |

### 路径匹配

| 格式      | 说明                 |
| --------- | -------------------- |
| `/path`   | 匹配该路径及其子路径 |
| `/path/*` | 匹配该路径前缀       |

**示例**：

```txt
example.com/api              # 匹配 /api、/api/users、/api?q=1
example.com/api/*            # 匹配 /api/ 开头的所有路径
https://example.com:8443/api # 完整匹配
```

> ℹ️ 含 `*` 的 `example.com/api/*` 在类型检测时会被归类为 **Wildcard**（优先级约 60），而非 Domain。只有裸 `/path` 前缀形式（如 `example.com/api`）才保持为 Domain 模式。这里仅描述其运行时匹配行为（命中 `/api/users`、`/api/`，但不命中裸 `/api`）。

## IP 匹配

匹配 IP 地址或 CIDR 网段。

| 格式 | 示例                           | 说明     |
| ---- | ------------------------------ | -------- |
| IPv4 | `192.168.1.1`                  | 精确 IP  |
| IPv6 | `::1`、`2001:db8::1`           | 精确 IP  |
| CIDR | `192.168.0.0/16`、`10.0.0.0/8` | 网段匹配 |

## Wildcard 匹配

域名通配符匹配，自动识别包含 `*`、`?` 或以 `$` 开头的 pattern。

### 通配符

| 通配符 | 说明                 | 示例                                                             |
| ------ | -------------------- | ---------------------------------------------------------------- |
| `*`    | 匹配单级（不含 `.`） | `*.example.com` 匹配 `www.example.com`，不匹配 `a.b.example.com` |
| `**`   | 匹配多级（含 `.`）   | `**.example.com` 匹配 `a.b.c.example.com`                        |
| `?`    | 匹配单个字符         | `example?.com` 匹配 `example1.com`                               |
| `$`    | 域名通配符前缀       | `$example.com` 匹配 `http(s)://example.com` 及其路径             |

### 示例

```txt
*.example.com                # 单级子域名
**.example.com               # 多级子域名
*example*                    # 包含 example
example.*/api/*              # 域名后缀 + 路径
$*.example.com               # 域名通配符，匹配单级子域名的所有路径
$**.example.com              # 域名通配符，匹配多级子域名的所有路径
```

### 通配 host + URL 片段路径

host 通配符后可以直接跟普通 URL 片段路径。路径本身不含通配符时，它按带边界的前缀匹配：命中该路径本身、query 和子路径，但不会命中仅仅字符串前缀相同的其他路径。

```txt
*/get_domains/v5   # 匹配 http://api/get_domains/v5、?query 和 /detail
                   # 不匹配 http://api/get_domains/v50
**/get_domains/v5  # 与上面相同，但 host 可包含点，例如 api.example.com
```

单个 `*` 的 host 部分不跨越 `.`；需要匹配常见的多级域名时使用 `**/path`。如果路径本身也需要通配符，继续使用 `example.com/api/*`，或用 `^` 前缀获得严格的路径段语义。

> ⚠️ **不要在 Wildcard 模式前加协议前缀**。协议前缀（`http://`、`https://`、`http*://`、`ws*://`、`//`）只对 Domain 和 PathWildcard（`^` 前缀）模式可靠；与 Wildcard 模式组合会出现以下错误行为：
>
> | 写法 | 实际行为 |
> | ---- | -------- |
> | `*.example.com`（裸写，推荐） | 正确匹配单级子域名（HTTP + HTTPS） |
> | `http://*.example.com` / `https://*.example.com` | 能匹配，但单星 `*` 会跨越 `.`，等价于 `**`（丢失单级限制） |
> | `http*://*.example.com` / `ws*://*.example.com` | **永不匹配**（静默失效） |
> | `//*.example.com` | **匹配所有 host**（过度匹配，等价于无差别命中，存在误伤风险） |
>
> 需要按协议限定时：裸 Wildcard 已覆盖 HTTP/HTTPS；要限定单一协议或匹配 WS/WSS，请改用 Domain 模式（如 `http*://api.example.com`）或 PathWildcard（如 `^http*://example.com/api/*`）。

## PathWildcard 匹配（`^` 前缀）

路径通配符匹配，以 `^` 开头显式声明。支持三种级别的通配符：

| 通配符 | 正则等价 | 说明                        |
| ------ | -------- | --------------------------- |
| `*`    | `[^?/]*` | 单级路径（不含 `/` 和 `?`） |
| `**`   | `[^?]*`  | 多级路径（不含 `?`）        |
| `***`  | `.*`     | 任意字符（含 `/` 和 `?`）   |

### 示例

```txt
^example.com/api/*/info      # 匹配 /api/users/info，不匹配 /api/a/b/info
^example.com/api/**          # 匹配 /api/a/b/c，不匹配 /api/a?q=1
^example.com/api/***         # 匹配任意内容，包括 /api/a/b?q=1
```

## Regex 匹配

正则表达式匹配，语法与 JavaScript 正则兼容。

### 格式

```txt
/pattern/[flags]
```

### Flags

| Flag | 说明         |
| ---- | ------------ |
| `i`  | 大小写不敏感 |
| `u`  | Unicode 模式 |

### 示例

```txt
/\.example\.com/             # 匹配 .example.com
/api\/v\d+/i                 # 大小写不敏感匹配
/测试/u                      # Unicode 匹配
```

## 否定规则（`!` 前缀）

所有 Pattern 类型都支持 `!` 前缀，用于在同协议规则中**排除特定目标**（而不是“单独匹配除该目标之外的所有域名”）：

```txt
# 对 example.com/api/** 生效，但排除 example.com/api/admin
!^example.com/api/admin http://127.0.0.1:3000
^example.com/api/**     http://127.0.0.1:3000
```

> 如果只想从某条正向规则中剔除部分路径或方法，通常优先使用 `excludeFilter://`（例如 `example.com host://127.0.0.1:3000 excludeFilter:///admin`），语义更直观且不依赖多条规则配合。

## 子匹配传值

Wildcard、PathWildcard 和 Regex 支持捕获组，通过 `$1`-`$9` 引用：

### Wildcard 传值

```txt
*.example.com file:///data/$1        # $1 = 子域名
example.*/api/* file:///mock/$1/$2   # $1 = TLD, $2 = 路径
```

### PathWildcard 传值

```txt
^example.com/api/*/info file:///mock/$1.json   # $1 = 单级路径
^example.com/*/*       file:///data/$1/$2      # $1, $2 = 各级路径
```

### Regex 传值

```txt
/api\/v(\d+)\/users\/(\d+)/ reqHeaders://X-Version=$1 reqHeaders://X-ID=$2
```

> `reqHeaders://` 支持用 `&` 拆分多个 Header：`reqHeaders://(X-Version=$1&X-ID=$2)` 会设置两个独立请求头。需要在 Header 值内保留字面 `&` 时，请使用 JSON 对象或多行 Values，详见 operation.md。

## 优先级

规则按优先级从高到低匹配：

| 类型           | 优先级 | 说明                   |
| -------------- | ------ | ---------------------- |
| Domain（带路径） | 111+   | `100` 基础 `+5` 协议 `+10` 端口 `+(10+段数)` 前缀路径或 `+(15+段数)` 精确路径 |
| Domain（基础） | 100    | 仅域名                 |
| IP（精确）     | 95     | 单个 IP                |
| Regex          | 80     | 正则表达式             |
| IP（CIDR）     | `70 + prefix_len / 4` | IPv4 为 70–78；IPv6 可更高 |
| PathWildcard   | 60-70  | `*`(70) > `**`(65) > `***`(60) |
| Wildcard       | 40-60  | 路径通配(60) > 前/后缀(55) > `$`域名通配(50) > 混合(45) > 包含(40) |

## 配置示例

### 域名匹配

```txt
example.com proxy://127.0.0.1:8080
http*://api.example.com cache://3600
example.com:8*/api/* file:///mock
```

> 上例第三行的 `example.com:8*/api/*` 是裸 Wildcard，不要写成 `//example.com:8*/api/*`：`//` 前缀与 Wildcard 组合会匹配所有 host（见上文 Wildcard 协议前缀说明）。

### IP 匹配

```txt
192.168.1.1 proxy://127.0.0.1:3000
10.0.0.0/8 reqHeaders://X-Matched-Private=1
!192.168.0.0/16 proxy://external
```

### 通配符匹配

```txt
*.example.com proxy://127.0.0.1:8080
**.cdn.example.com cache://86400
$api.example.com file:///mock
```

### 路径通配符匹配

```txt
^example.com/api/*/info file:///mock/$1.json
^example.com/static/** cache://3600
^api.example.com/v*/users/*** reqHeaders://X-Api-Pattern=path-wildcard
```

### 正则匹配

```txt
/^https?:\/\/.*\.example\.com/ proxy://127.0.0.1:8080
/\/api\/v(\d+)\// reqHeaders://X-Version=$1
/\.(jpg|png|gif)$/i cache://86400
```

## 扩展阅读

- [规则语法文档](./rule-engine)：了解完整的规则语法结构
- [操作指令文档](./operations)：学习如何配置操作指令
- [匹配模式速查与案例](./rules/patterns)：常见匹配真值表与边界案例
- [规则协议手册](./rules/)：按协议查看各能力说明与示例
