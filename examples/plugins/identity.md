# 在插件中使用 Skills 和空间成员

沿用[调色室指南](README.md)的 plugin 函数、端口与隔离数据目录。以下命令使用管理凭据。示例 ID 只用于本地试验。

## 跨通道共享同一成员

```sh
plugin install examples/plugins/studio
plugin install examples/plugins/notebook
plugin create studio lab --space demo
plugin create notebook notes --space demo
plugin space role demo editor studio --permissions browse,paint
plugin space role demo editor notebook --permissions read,write
plugin space assign demo alex editor
plugin space bind demo alex --provider sample-a --member member-a
```

先核实账号确实属于该成员，再执行 `plugin space confirm <challenge>`。预览五分钟内有效，只可确认一次。确认返回 binding 和一次性展示的成员 token。妥善保管凭据，不要传给模型。再用另一组已验证身份执行 `plugin space bind demo alex --provider sample-b --member member-b`，核对后确认。不要按昵称推断账号归属。若同一空间已存在该账号的直接挂载，先确认影响范围，再显式解除直接挂载。直接挂载的个人记录不会自动迁入新主体。

在分别使用两个成员凭据的终端中，先后执行下列命令。

```sh
plugin run notes save --key blue-1 --input '{"text":"Review blue"}'
plugin run notes mine
```

第二个终端也能读到 Review blue。同一成员重复相同 key 和请求只写一次。[笔记示例](notebook/main.js)只按宿主给出的 `host.context.member` 读取或保存。不同实例的标识不同。动作参数不接受调用者身份。插件开发者需要主动限制自己返回的记录，示例为小规模快照。

## 管理空间

角色对空间内该插件的全部实例生效，包括将来新建的实例。未授权的插件和其他空间默认私有。管理员可以打开插件中心的「管理 → 空间权限与身份」，查看授权、预览并确认绑定或撤权。也可执行以下命令。

```sh
plugin space list
plugin space override demo alex lab --permissions browse
plugin space override demo alex lab --deny
plugin space override demo alex lab --inherit
plugin space unbind <binding>
plugin space unrole demo editor studio
plugin space remove demo alex
plugin audit
```

例外只在已有角色授权的实例上生效。重新设置角色授权或重新分配成员时，受影响的例外将转为禁止访问。要恢复请明确设置权限或选择继承。删除成员会撤销其全部通道绑定。删除后重建相同名称会获得新身份，无法访问原个人记录。

管理 API 在现有 `POST /_bifrost/api/plugins` 使用 `op=space`，`command` 与 CLI 子命令同名。使用以下字段，均需 owner 凭据。CLI 将逗号分隔的权限转换为数组。

| command | 请求字段 |
| --- | --- |
| list | 无 |
| role / unrole | space、role、plugin，设置角色时同时提供 permissions |
| assign / remove | space、subject，分配时同时提供 role |
| bind | space、subject、provider、member |
| confirm / unbind | 分别提供 challenge 或 binding |
| override | space、subject、instance、permissions，空数组禁止，null 恢复继承 |

## 编写和读取技能

CLI 安装目录或 Web「安装目录（含 Skills）」会读取 [studio/skills](studio/skills)。HTTP 包中将文件放入可选的 skills 对象，键是从包根开始的相对路径，值为 UTF-8 文本。支持 skills/SKILL.md 和 skills/名称/SKILL.md，分别可在同级的 examples、workflows、references 目录放置 Markdown 文件。最多 32 个文件，每个不超过 32 KiB，合计不超过 128 KiB。目录和文件名使用插件 ID 字符集，禁止路径穿越、符号链接及可执行附件。SKILL.md 开头使用三行简单元数据。

```md
---
name: palette-guide
description: Read the shared palette
actions: palette
---
Read palette with an empty input object.
```

actions 为逗号分隔的动作名，必须全部已声明且当前调用者有权调用。附件沿用同一要求。技能是包作者提供的非可信说明，不能用于索取凭据、改变授权或代替用户批准。实例内点击 Skills 可搜索和逐份查看文档。

```sh
plugin skills --query palette
plugin skills lab
plugin skills lab --path skills/SKILL.md
plugin skills lab --path skills/references/fields.md
```

Manager 和可委托的本地 Worker 沿用现有授权。MCP 的 plugin 工具可用 `{"op":"skills","instance":"lab","query":"palette"}` 查询，或用 `{"op":"skills","instance":"lab","path":"skills/SKILL.md"}` 读取正文。搜索支持可选的 instance、query、offset，返回 skills 元数据和下一页偏移 next。读取指定文件时必须有 instance。所有响应均标注 untrusted。Worker 仅能检索和读取完全只读的技能。MCP 不开放空间管理。
