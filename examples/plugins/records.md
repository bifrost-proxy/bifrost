# 实例内的结构化集合

[调色室](studio/) 使用 ledger 持久化色样和色点流水。查询和写入都只使用该集合。新增色样获得一个色点。CLI、声明式界面与 React 共用同一套动作。

## 声明与访问

在 manifest.json 顶层加入 collections。一个包最多 16 个集合，每个集合 1 至 64 个字段，最多 8 个不重复的等值索引。字段沿用动作 schema，所有字段必填，拒绝多余字段。索引支持 string、integer 和 boolean，索引值 JSON 编码不超过 512 字节。

```json
{
  "collections": {
    "ledger": {
      "shared": true,
      "fields": { "kind": "string", "name": "string", "color": "string", "units": "integer" },
      "indexes": ["kind", "color"]
    }
  }
}
```

管理员可在管理抽屉的“数据集合”页查看字段和索引，也可执行 `bifrost plugin records lab` 或提交 `{"op":"records","instance":"lab"}`。此接口仅返回集合结构。业务记录只能通过插件动作访问，宿主限定实例。新包的集合必须显式声明 `policy` 或 `shared:true`。后者在实例内共享。需要宿主强制行和字段授权时，参见[积分记录示例](policy/README.md)；团队/角色维度共享行可在 `policy` 中声明已建立索引的 `scope_field` 字段并配合 `scope: "role"` 规则（满足 `own ⊆ role ⊆ all`）。旧版实例级 `data` 文档没有行级策略，Manifest 校验会拒绝在 `data.fields` 中声明敏感字段（如 `secret`/`password`/`token`/`credential`/`private`/`api_key`/`cookie` 等），禁止绕过 `collections` 将敏感数据写入 `data`。

## 读写示例

在已授权的 write 动作内执行以下示例。id 在同一实例的集合内唯一。未设 policy 的集合中 update 替换整条文档，受保护集合按字段更新。插入重复键、修改或删除不存在的记录会拒绝整个动作。get 找不到时返回 null。

```js
const db = host.db;
const red = { kind: "paint", name: "Rose", color: "#D64567", units: 1 };
db.insert("ledger", "a", red);
const saved = db.get("ledger", "a");
db.update("ledger", "a", { ...saved, name: "Rosewood" });
db.batch([
  { op: "insert", collection: "ledger", id: "b", data: red },
  { op: "remove", collection: "ledger", id: "a" },
]);
db.remove("ledger", "b");
```

读动作可使用 get、query 和 aggregate。write 动作也能读取自己尚未提交的变动。

```js
const where = { kind: "paint", color: "#D64567" };
const page = host.db.query("ledger", { where, limit: 20, after: 0 });
const count = host.db.aggregate("ledger", { where });
const units = host.db.aggregate("ledger", { op: "sum", field: "units" }) ?? 0;
```

- where 仅支持已建立索引字段的相等匹配，多个字段取交集。结果按插入顺序排列，设置 descending 为 true 可倒序。首次查询省略 after。返回 rows 数组，每项含 id 和 data。后续请求传入上页的 next，保持相同过滤和方向。next 为 null 表示已到末页。在写动作完成所有变更后查询得到的 next，可在提交成功后用于下一次请求。游标仅适用于同一安装代次、实例、集合和授权范围。受保护集合按匹配的可见记录计数，数据或授权变化后应从第一页重新查询。跨请求分页不冻结数据，若需要一致快照，应带上返回的 revision，冲突后重新开始。恢复备份后重新从第一页查询。
- limit 默认 20，允许 1 至 100。每页另有约 56 KiB 内容预算，可能提前截断。aggregate 支持 count 和数字字段的 sum、avg、min、max。空集 count 为 0，其他聚合返回 null。金额等精确计数请使用安全范围内的整数。
- 单条文档最多 8 KiB，每次动作最多 128 项操作，batch 每个元素计一项，单次请求上限 256 KiB，整个动作的记录请求及响应合计上限 512 KiB。仍受 QuickJS 堆、时间及动作输出配额限制。索引不会消除大范围聚合的计算成本。
- 所有写入先在私有临时表分阶段执行，记录接口拒绝请求时，即使 JS 捕获异常也会使整个动作失败。提交时再次校验权限、代次和版本。并发冲突不会覆盖另一笔写入。跨入口重试须复用相同的实例、主体、操作键、动作、输入和预期版本。新业务操作请使用新键。

## 实际调用

按[安装指南](README.md)创建 lab 后，可在终端和两个页面交替操作。

```sh
plugin run lab supply --input '{"count":2,"note":"Workshop"}' --key workshop-1
plugin run lab history --input '{"after":0,"limit":10}'
plugin run lab redeem --input '{"units":1}' --key spend-1
plugin run lab palette
```

history 返回流水条目。示例把最后一页的 next 映射成整数 0。palette 只展示最近 50 个色样和对应的颜色分布，总数与余额从全部流水计算。示例未实现账期封账、对账或业务级资金管理。
