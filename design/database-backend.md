# 数据库后端与领域仓储

Bifrost Admin 目前只注册 SQLite。插件脚本、HTTP 请求、CLI 参数、Provider、Manager 和 Worker 都不能指定连接或传入 SQL。这里的目标是让相同的业务和脚本引擎可以使用不同仓储。当前没有 MySQL、PostgreSQL 驱动或可用的远端数据库连接选项。

## 实例与选择

- [宿主工厂](../crates/bifrost-admin/src/database/mod.rs)定义连接与存在性检查，以及不带连接参数的失败类型。插件的[注册入口](../crates/bifrost-admin/src/plugins/database/registry.rs)只读取当前数据根目录下的受信标记 `database.backend`。标记缺失或去除两端空白后为 `sqlite` 时使用该目录的 `plugins.sqlite3`。标记只接受小于等于 64 字节的普通文件。空值、未知名称、符号链接、不可读文件均在打开账本前失败。错误不回显文件内容。该标记仅选择插件账本，不能含凭据。
- 不要在服务运行中切换标记或替换实例目录。当前没有在线迁移和双写机制。未来切换需要暂停该实例所有写入者并完成一致性校验后重启。插件管理、授权、异步领取、撤销和恢复都走同一个实例入口。一次请求得到一个会话，其脚本快照由该会话的后端产生。没有全局可变连接或跨实例共享的配置缓存。
- [其他已发布服务的注册](../crates/bifrost-admin/src/database/registry.rs)独立于插件标记。Admin 登录配置、登录审计、IM Owner 授权、Manager 任务与信箱各有自己的构造入口和文件，现阶段固定注册现有 SQLite 适配器。其历史文件、锁、升级、备份和错误处理保持原样。Manager 及 Owner 原有构造函数在本地文件无法打开时仍记录日志并使用临时内存库，仅适用于这两个已有本地实现。不能把这一行为用于插件或未来显式选择的驱动。给这些模块引入可配置入口时应先在宿主配置加载阶段验证整组配置。
- 业务入口只消费领域接口。脚本仍使用 `host.db`，只能对当前实例内声明的集合进行有配额的操作。存储层不解释插件输入里的权限或身份。

## 插件一致性契约

[会话和事务](../crates/bifrost-admin/src/plugins/database/mod.rs)组合[领域接口](../crates/bifrost-admin/src/plugins/database/contracts.rs)。Core 提供身份、实例、包、审批键冲突、版本、回执与审计，Accounts 处理授权与绑定，Catalog 处理生命周期，Jobs 负责任务租约、委托和事件，Approvals 负责审批状态及模拟，Ledger 负责记录、索引、聚合、游标与暂存。所有写操作必须能参加调用者已有的事务，禁止在仓储方法中另开独立写连接提交部分结果。

1. 在一致的只读快照上验证有效身份、权限、安装代次和版本。脚本只写私有暂存，查询可看到本次未提交变更。截止时间只中断该会话。分页、聚合、绑定过滤条件、原子更新与锁等待上限由适配器负责。
2. 执行脚本时不占用主账本写锁。最后的写事务重新认证并检查当前主体、有效授权指纹、审批、版本和回执。跨通道同一空间主体可幂等重放，权限收窄后即使动作仍允许，也不能重放先前结果。直接挂载与空间授权通过相同的授权查询验证，撤销再挂载得到新主体。无旧会话回执回退。
3. 账本、时钟、索引、实例版本、回执、任务、审批与成功审计一次提交。异常和提前返回自动回滚。SQLite 适配器使用独立只读连接、临时表、进度中断、写事务和保存点。每个实例使用单调游标，暂存时已返回的游标不能被另一实例的提交挪动，删除行不回退时钟。
4. 首发库使用 SQLite application_id 0x4246504C 和 user_version 1。首次打开空文件时在写锁下复查标识，一次事务创建完整结构并写入标识。同版重开不执行建表语句。非空无标识文件、异构库与未知版本一律拒绝。每个集合必须且只能声明 `shared: true` 或带明确作用域的 `policy`，包括本地定义和备份。无旧表补丁、隐式共享、历史主体双读、空摘要重装或自动删库重建。插件包的版本迁移、升级、回滚、签名来源校验与同版服务重启仍受支持。业务备份保存包、状态、记录和索引，不恢复凭据、挂载、已撤销权限或异步副作用。

## 其他存储边界

| 领域 | 位置与当前约束 |
| --- | --- |
| Admin 登录与审计 | `admin_auth_db` 的 AuthRepository 保留 HTTPS-only 原子切换，`admin_audit` 的 LoginAudit 负责按页读取、记录和保留期。文件仍为 `admin/auth.db` 与 `admin/audit.db`。 |
| IM 授权与任务 | `im_gateway/owner_auth/store` 的 OwnerGrants 保留群、会话、风险等级和多次授权原子消耗。ManagerRepository 组合 Tasks、Mailbox、Authority、Delivery，共享一个实例以保证任务、身份校验、信箱和发件箱的一致性。原有 `admin/im_owner_auth.db`、`admin/im_manager.db` 及旧版非插件的迁移路径不变。Provider 配置及其跨进程锁、工作目录、设备凭据和本机 CLI 密钥仍属于宿主。 |
| 本地捕获、回放与帧 | `traffic_db` 与 `frame_store` 共用本地 `traffic.db`，`replay_db` 使用 `replay.db`。写入批次、分帧、清理、索引和磁盘生命周期仍依赖各自 SQLite 存储，未开放替换配置。 |
| 本地上下文与设备 | `notification_db`、`im_gateway/group_context`、`remote_invoke/ssh_keys` 分别保留通知、群上下文和 SSH 密钥的本地 SQLite 边界。Provider JSON、宿主配置、证书、文件缓存等文件存储不纳入插件账本。 |
| 独立同步服务 | `packages/bifrost-sync-server/src/dao` 已有独立 SQLite 和 MySQL 实现，未和 Rust Admin 共享连接或配置。 |

## 后端接入与验证清单

1. 在独立适配器中实现目标域所有方法。插件需实现 Factory、Backend、Core 及全部子仓储。管理员与 IM 仓储按上表独立接入。驱动依赖、建表、索引、版本校验、连接池、绑定参数和错误映射都在适配器内，不能给业务层增加驱动分支。另一个后端可采用不同物理表，但要保证相同的唯一性、排序、大小写、数值和空值语义。
2. 在对应 registry 和受信宿主配置注册。校验不支持的名称、凭据与不可用连接，禁止静默切换到本地库。多个进程和重启必须始终指向相同逻辑实例。网络驱动需提供等价隔离级别、有限等待、取消、租约围栏、失败回滚、快照和恢复，并明确数据库级备份及迁移验证流程。
3. 增加适配器级建库、同版重启、故障与迁移测试。让新实现通过同一 `credit_contract`，并使用真实驱动运行本域并发和崩溃恢复用例。新增具备现有能力的后端不需要修改业务分发、授权判断或 QuickJS 引擎。
4. `cargo test --locked -p bifrost-admin --lib plugins::` 覆盖全新建库、同版反复打开、兑换竞争、撤权、任务恢复、审批、回滚和备份。两个 `credit_contract` 用例通过同一工厂接口、dispatch 和 Studio JS 发放与兑换，最后一步写成功审计时注入错误，再用原键重试并校验版本、余额、回执和超额拒绝。纯 Rust 内存替身只实现该流程涉及的能力，未实现的操作明确拒绝，不作为生产后端。
5. `cargo test --locked -p bifrost-admin --lib database::tests::` 同时检查接口与业务目录无驱动类型和原始 SQL 入口。再运行 `admin_auth_db::`、`admin_audit::`、`im_gateway::owner_auth::tests::`、`im_gateway::manager_store::`、`im_gateway::manager_mailbox::` 和 `mailbox_policy_` 定向测试。隔离 CLI 联测使用 `e2e-tests/tests/test_plugin_policy.sh`、`test_plugin_lifecycle.sh` 和 `test_plugin_async.sh`。禁止在已有账号或生产目录上做故障注入。
