---
title: "Values 使用说明"
description: "Values 存储、规则引用、CLI 管理与脚本访问说明。"
editLink: false
---

> 此页面由 `docs/values.md` 自动同步生成。
> **中文** | [English](../en/reference/values)

# Values 使用说明

Values 是 Bifrost 的统一变量管理机制，用于在规则和脚本中复用配置内容。

## 存储位置

Values 默认存储在数据目录下：

```text
~/.bifrost/values/
```

每个 key 对应一个文件，文件内容即变量值。

## 在规则中引用

规则侧通过在规则文件中定义内嵌值块来引用 Values：先用 ` ``` 名称 ` 起一个值块，块内即变量内容，再在规则行里用 `{名称}` 引用。

````txt
``` ua.txt
Mozilla/5.0 (iPhone; CPU iPhone OS 16_6 like Mac OS X)
```
pattern ua://{ua.txt}
````

内嵌值块同样可用于注入响应体或响应头，例如：

````txt
``` mockResponse
{"ec":0,"data":"mocked"}
```
pattern resBody://{mockResponse}
````

````txt
``` customHeaders
X-Injected: from-value
```
pattern host://127.0.0.1:3000 resHeaders://{customHeaders}
````

> 规则中的 `{名称}` 既可引用**同一规则文件内的内嵌值块**，也可引用通过 `bifrost value add` 存储在 `~/.bifrost/values/` 下的全局 Values（例如 `resBody://{myval}` 会直接输出对应内容）。注意 `file://` 和 `tpl://` 会把参数当作文件路径处理，若要把 Value 作为固定响应体返回，请使用 `resBody://{key}`。

使用建议：短值直接内联书写；属于单份规则的多行内容优先使用规则文件内嵌值块；只有体量较大或需跨多份规则长期复用的配置才建议创建全局 Values。

更多规则侧细节见：

- [操作符与模板变量](./operations)
- [规则语法与引擎](./rule-engine)

## 通过 CLI 管理

```bash
bifrost value list
bifrost value show <name>
bifrost value get <name>            # show 的别名
bifrost value add <name> <value>
bifrost value set <name> <value>    # add 的别名
bifrost value update <name> <value>
bifrost value delete <name>
bifrost value import <file>
```

## 在脚本中使用

脚本沙箱里通过 `ctx.values` 暴露 Values：

```javascript
var token = ctx.values["API_TOKEN"];
if (token) {
  request.headers["Authorization"] = "Bearer " + token;
}
```

> 运行时沙箱会自动把全局 Values 注入 `ctx.values`（`ctx` 包含 `requestId`、`scriptName`、`scriptType`、`phase`、`values`、`matchedRules`）。通过 `bifrost value add API_TOKEN ...` 创建后，脚本可直接读取 `ctx.values["API_TOKEN"]`。

Scripts 侧细节见：[Scripts 管理与脚本开发指南](./scripting)。
