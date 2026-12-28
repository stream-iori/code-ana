# 存储与原子发布

图库和 catalog 的版本见[现行版本表](../contracts.md#现行版本)。读取端通过逻辑视图查询，SQLite 连接和整数引用留在存储层。见 [公共契约](../contracts.md#现行版本)。

## 1. 布局

```text
<home>/
  catalog.db                    工作区定位、过期观测、任务、续页和报告
  projects/<target-hash>/facts.db   活动图、当前输入和提交回执
  candidates/                   私有 GRA1 行暂存和分页暂存
  blobs/<content-hash>[.zst]     归档正文
  pages/                        冻结查询记录
  reports/                      报告附件
  cache/java-signatures/        有界 NoCode 缓存
```

一个应用 home 内，同一项目的 worktree 共享项目身份和固定图库路径。当前目录、revision 和已核实的 Git 源信息从 `live_index` 恢复。旧格式使用空 home 重建。

升级到物理版本 22 时保留原 home，指定新的空 home 重新建库。catalog 为 13，上游逻辑图仍为 38。旧版程序回退时使用原 home。共享的 world 字典只用于正式图库，暂存、传输、签名和排序仍使用字符串。Rust 专用依赖表继续使用自身的字符串字典。

全量写入在同一事务中延后创建普通二级索引，保留唯一约束。调用点写入复用预编译语句，只缓存上一条相同单元、调用者、路径和 world 的 owner。增量按事实哈希和 world 跳过未变化节点的写入。派生依赖按物理引用去重，仍完整核验跨文件和跨单元关系。统计按表更新，摘要复用已验证的表计数。后台回收在协调锁外扫描文件，删除前再次核对所有项目的活动版本和仍被占用的正文。

## 冻结查询页

冻结页按原顺序保存类型化记录。SQLite 用块起始序号索引定位续页区间。常规块最多 32 条、原文至多 1 MiB，长记录独立成块。块内记录带长度，块带原始长度和用于校验序号、记录数与原始内容的 SHA-256。zstd 压缩更小时写压缩块。续页只读相交块，校验版本、长度和摘要后按原顺序交付。

游标在文件及目录同步、catalog 提交后返回。冻结页和比较核验引用共用 1 GiB、24 小时留存额度。按实际页文件和存储元数据计费，页文件物理删除后释放其配额。核验引用保存项目、固定 Git SHA、活动 revision/profile 和类型化锚点，仅在可见候选随回执交付时原子留存。配额耗尽时回执保留手工核验坐标。

## 正文归档

| 对象 | 保留范围 |
|---|---|
| 输入 manifest | 包含完整的捕获路径、world、原始大小及 SHA-256，用于失效、刷新和证据核对。 |
| 活跃索引 | 归档项目源码、控制文件、公开资源及图和诊断需要回读的正文。Java 依赖 JAR、Rust 借用的 crate 源码、Python 非发布依赖及 JS/TS 编译辅助包正文按分析输入处理。 |

暂存完成后确认归档范围。引用同一内容的路径共享 blob，GC 依据活动图清单与在途引用保留正文。索引回执和报告的 `source_archive` 提供保留和省略的实例数，并按内容哈希汇总原始字节数。相同内容同时被保留和省略时，字节数计入保留侧。

`storage.blob_compression` 是应用 home 的写入策略，由 daemon 启动时载入。默认 `auto` 对大于 4 KiB 且至多 32 MiB 的 UTF-8 文本尝试 zstd level 3，只在节省 4 KiB 块时写入 `.zst`。二进制、短文件和压缩收益不足的正文使用原始字节。`off` 直接用原始字节归档新内容。切换后复用已有 SHA-256 对象，语义索引可照常复用原 revision。

读端按对象的实际编码读取，以原始大小限制解压并验证 SHA-256。同一个 home 可读取两种编码，行列根据原始内容计算。


## 2. 物理布局与逻辑读取

| 物理表 / 对象 | 逻辑入口 | 压缩与不变量 |
|---|---|---|
| graph_nodes | nodes | 公开 id 不变；整数 node_pk 支撑关系、注解和 FTS；UPSERT 保留未变节点主键 |
| graph_edges | edges | 节点引用为整数；保留 fact_hash / fact_ordinal，边 source_file 独立保存 |
| graph_call_site_owners / graph_call_sites / graph_call_site_targets | call_site_owners / call_sites / call_site_targets | 调用点与目标分离；不额外展开方法 CALLS 边 |
| graph_annotations | annotations | Java 源码注解；引用节点和路径字典 |
| annotation_meta_relations / annotation_meta_sources / annotation_meta_owners | annotation_meta_owned | 定义复用、归属独立，owners 为 WITHOUT ROWID |
| graph_file_cache / graph_file_dependencies / graph_symbol_dependencies | file_cache / file_dependencies / symbol_dependencies | 源文件字典 + 增量契约/依赖 |
| graph_index_diagnostics / graph_analysis_coverage | index_diagnostics / analysis_coverage | 零事实文件与 partial 缺口仍保留 |
| index_providers / project_meta | 同名表 | provider 身份、逻辑 schema 与计数 |
| graph_rust_source_states / graph_rust_analysis_dependencies | rust_source_states / rust_analysis_dependencies | world/key 字典与整数引用，WITHOUT ROWID；依赖只保存一次，baseline 批量还原 |
| worlds | world / target_world | 物理版本 22。整数 0 对应空字符串。逻辑视图还原原文，目标 world 也参与回收检查 |
| source_files | 路径逻辑列 | 全局复用路径，NULL 与空字符串分开 |
| external_targets / external_evidence_values | 外部目标及类型和来源 | 边与调用目标归属对应的单元和 world。相同的类型、坐标和摘要在字典中共享。 |
| metadata_values | metadata 逻辑列 | 仅原始 UTF-8 ≥256 bytes 且重复至少两次共享 |
| node_names | FTS5 | external-content 为 graph_nodes，以 node_pk 连接；4096 字节页 |

逻辑视图负责恢复字符串列，私有候选的写触发器负责翻译整数引用。查询只读逻辑投影，解码稳定属性时不输出 `site_pk`、`owner_pk` 等物理列。`facts(body)`、整条 Fact JSON、Java raw type/binding/syntax 表均不在产品图库中。图库物理结构由 code-ana 管理。

DDL 生成入口：[generate-compact-schema.py](../../scripts/generate-compact-schema.py) 从 [anatomist-schema.sql](../../crates/storage/src/anatomist-schema.sql) 和 [compact-meta.sql](../../crates/storage/src/compact-meta.sql) 生成 [compact-schema.sql](../../crates/storage/src/compact-schema.sql)。修改生成输入并运行生成器，不手改生成文件；`--check` 已纳入 `just test-rust`。

metadata 共享保持原始文本，不做 JSON canonicalization。SHA-256 只是候选索引，完整字节相等才合并；同 SHA 不同内容不合并。分组使用临时 SQLite，每次处理一个值，不把全库文本装入 Rust map。仅 nodes/edges/call_sites 的合格重复值共享。

元注解保留各来源首次位置、各归属 resolution_status 和定义聚合状态。全局路径字典保留 NULL/空；元注解 identity_file 仍遵守上游无文件身份规则。删除/停用 producer 时清理对应归属，封存时删除孤儿定义。

## 3. 导入和提交

| 阶段 | 行为 |
|---|---|
| 暂存 | 校验 GRA1 行及 End，解析新引用与必要的基线投影。分析期间可读当前图 |
| 准入 | 持久安装归档正文。取消可用空间预检，实际写满时按 ENOSPC 或 SQLITE_FULL 处理。关闭本项目的新图查询，最多等待现有读者 5 秒，同时遵守任务截止时间 |
| 写入 | `BEGIN IMMEDIATE`。全量在原文件重建事实，增量替换受影响归属。派生关系按差集更新 |
| 校验 | 在同一事务中检查引用、FTS、SQLite 完整性和质量门禁，写入输入清单、坐标检查点和提交回执 |
| 提交 | `journal_mode=DELETE` 和 `synchronous=EXTRA`。提交后开放新 revision，事务失败则继续开放旧 revision |
| 恢复 | SQLite 先回滚未提交的热日志。任务服务从图库回执裁决提交前中断和提交后交付失败 |

阶段性空间包含活动库增长、SQLite 日志、输入捕获和分析暂存。不预查磁盘余量。主库和阶段库实际写满时返回 `DISK_FULL`。全量可能需要接近旧图库大小的临时日志。GC 在图库空闲时分批回收空页和不再引用的正文。冻结页和报告独立留存。

Java 的派生装配查询使用临时整数查找表，以注入目标为键获取当前单元可见的实现。显式装配关系和派生边的差集仍在发布事务内处理。

### 只读图库连接

数据库按 revision 借出只读连接。连接池覆盖全 home，容量由 `limits.max_query_tasks` 约束，默认 2。首次打开时校验 schema 与 revision。读句柄及其版本元数据在读请求结束时归还，暂存读连接在落盘前释放。写方在所有旧读者离开后清理旧版本的空闲连接。

普通查询、分支对比、索引来源、工作区证据和版本元数据都在协调锁内核对活动 revision 并登记读者，再在锁外读取和解码版本元数据。登记在元数据读取期间保护原 revision，失败时自动释放。其他项目可以并发取得自己的读者登记。过期标记按活动版本串行写入，等待 catalog 时只保留版本租约，写入完成再更新相同版本的内存状态。

| 资源 | 互斥范围 |
|---|---|
| 分页和留存对象 | 读取和安装共享访问。过期、孤儿排队和物理清理独占访问，删除成功后返还配额 |
| 候选目录和分页暂存 | 创建和登记与恢复扫描互斥，移除文件在登记锁外执行。活动分页的 SQLite 日志一并保留 |
| 共享正文 | 登记新引用、开始发布或隔离图库前先取得共享访问，再取协调锁。GC 从最终复核到删除结束独占正文访问，文件删除在协调锁外执行 |
| 图库空页 | 只为没有读者的当前版本保留更新权，跳过忙碌图库。逐库执行增量回收 |

## 注释物理布局（C1 已交付）

紧凑图库保留 graph_comments、graph_comment_links 与 comment_terms FTS5；逻辑视图 comments/comment_links 只输出公开身份。暂存层使用冻结源码读取器，验证 hash、字节/UTF-16 范围、body_map、显式 world 及声明引用。所有语言使用同一个分词实现；tokenizer 身份写入保留元数据，查询不匹配时要求全量重建。关联只接受 documents/enclosing_callable，basis 只接受 language_rule。FTS 和图库事实在同一事务提交。失败保留旧 head；C1 Native/JVM 公开查询和 ABI 验证已通过；三语言生命周期与实际分发已由 C2—C4 覆盖，A7 验证最终重构产物。

### 显式语言补全

`graph_store/language_completion.rs` 执行语言注册表声明的批量 SQL 补全。当前只有 Java 声明按符号与 source/module/scope 顺序唯一匹配、外部 ID/符号、反射 `$` 名和 arity 补全；顺序与唯一性检查保留。Rust/Python 的精确 producer ID 引用在行交付时已指定，不进入这些 Java 规则。缺失或未知语言的模糊引用不补成 Java 关系。注释关联始终只校验精确声明 ID、world 与捕获范围，不进入此模块。

CommentReader 将已有 `project_meta.inputs.unit.*` 和不可用输入 coverage 投影为类型化注释输入缺口。JSON 及 scope/world 字符串先按存储长度准入，再解码/复制；SQL VM 与读取共用当前账户和取消 token。仅消费已冻结字段，不新增 schema 或修改历史库。

历史版本中，物理 schema 17 将 source/world 联合用于替换和基线保留。边、注解、元注解来源、文件缓存及依赖保留 world；文件依赖同时保存目标 world，反查不再按路径挑第一个来源。声明匹配、重复事实 ordinal 和调用点来源/重建使用对应 world；注释/FTS 与 Rust 状态/依赖只删除指定来源实例。路径字典仍只代表字节路径，内部 file_pk 不充当语义来源身份。无 source 的汇总诊断沿用重新交付策略，NULL 不因复合 NOT IN 比较被额外保留。


公开节点 ID 不允许跨 world 覆盖，公开关系/注解的 hash+ordinal 与调用点 stable_hash 有物理唯一约束。producer 的身份不满足隔离要求时返回 GRAPH_WORLD_OWNERSHIP_CONFLICT，不能靠改名或静默合并生成假精确结果；失败保留旧 head。

整项目复用使用显式入口并独立复核身份、归属与语义输入。Reused 与重新分析的空 delta 分开：复用须保留原全局诊断、CLASSPATH_UNAVAILABLE coverage 和无来源元数据；重新分析时旧汇总由新结果替换。准备 generation 和根配置展示字节的例外由 model 的 same_semantic_sources 共用，辅助绑定内容/角色变化不能借旧 input_digest 绕过检查。

`UnitMergePlan::all_reused` 核对 project/checkout/target、完整归属清单及 FilesOnly 单元是否变更。`UnitMergePlan::new` 从新旧清单确定 Full、Removed 和 FilesOnly 的来源范围。Delta 必须覆盖本单元新增、变更和删除的来源，Reuse 的替换范围须为空。辅助输入的发布单元消失或身份变化时，消费者重新分析。每份实际分析结果独立取得 VerifiedEnd 后才可归并。

生产候选入口接收带主机来源的 `graph_io::records::Record`，再按 Ready 单元的完整输入、语言和观察模块校验。未知、FilesOnly 或跨单元的来源拒绝；共享辅助输入不能授权节点发布。Host 仅可写准备说明及 coverage，保留原行大小/列数/world 准入。旧无来源行接口仅供显式 fixture，应用架构门禁禁止回到该入口。

历史版本中，物理 schema 17 将 diagnostics、coverage、providers 与 project_meta 按主机来源持久化。unit_catalog 保存内部整数键与稳定单元 ID；0 仅为显式 Host/Fixture 桶。coverage 的物理唯一键含 unit_pk，公开视图列与业务 ID 保持；unit_providers、unit_project_meta 保存原始逐单元值，不存完整 Row/Fact 日志。活动集合来自执行计划的 Ready 单元，不能从输出推断；即使零输出也替换其全局观察，未活动单元保留。Delta 继承活动单元未替换来源的文件观察。NULL、空串和 `*` 的全局观察均要求重新交付。整项目 Reused 保留原单元观察。

公开摘要由所有保留单元重新计算，保留 source_only、classpath unavailable 等覆盖缺口。同一 provider 只有一条公开摘要。不同 profile 按稳定单元 ID 排序后生成聚合 hash，相同 profile 保持原值。运算能力取交集，版本或语言不同时显示 mixed／`*`。同一 world 的编译上下文必须相容。


历史版本中，物理 schema 17 保存 node_units 的逐单元最终定义摘要、声明摘要与 arity，不记录原始行日志。相同公开节点 ID 只有最终定义兼容时才能共享；无来源节点只能被实际交付该定义的单元引用。边、注解和调用点 owner 保存主机分配的 unit_pk，推导 wiring 使用独立 host_derived 标记，不从 producer 名猜归属。精确引用与 Java 名称／arity 补全均限制在本单元及显式声明的输入路径/world 内；辅助输入只授权目标绑定，不授权发布调用者或注解 owner。Delta 对活动单元的无来源定义和观察采用完整快照替换，显式 Reused 保留原归属。基线事实沿用原 hash，避免数据库默认值在复用重算时制造重复边。元注解与辅助缓存/依赖的单元归属见下节；公共执行器现经逐单元入口驱动该合并。


混合暂存入口按固定基线复核 `UnitMergePlan`。在一个活动库事务内替换 Full 的全部归属和 Delta 的受影响归属，保留 Reuse，清理 Removed/FilesOnly。项目汇总 profile 可改变，复用仍逐单元核对。Full 单元交付完整行集，Delta 来源须在本单元替换闭包内。Host 行表示本次任务完整观察。节点、边、注解、调用 owner、metadata 和辅助依赖均按单元校验。


历史版本中，物理 schema 17 将元注解来源、file_cache、显式 file/symbol dependencies 按主机 unit 保存。模式表区别 Full/Delta/Reuse/Removed/FilesOnly：Full、不可用与删除清理该单元所有原始观察，Delta 继承未替换来源，Reuse 保留原值；全局元注解每次活动单元重新交付。辅助输入的四类观察独立于语义发布范围，首次新交付只替换该单元、该输入、该表的继承快照，后续行累积并保持首个位置；诊断和语义行仍不能借辅助输入或其他单元的替换范围。共享元注解定义保留，来源/状态/位置分单元。

依赖的 `host_derived` 和 `unit_pk` 是私有列。重建只清理推导行，公开视图按逻辑列去重。推导包含静态调用点，注解和元注解的名称依赖限定在本单元输入。Java 增量依赖反查按单元过滤。只有路径的文件依赖在本单元声明的目标 world 内展开，未声明目标拒绝。可导航的文件依赖须有来源。

元注解查询以真实直接 occurrence 为锚定位 unit，拒绝伪造 hash/ordinal 或来源归属，再读取该 unit 的原始元注解观察；查询缓存使用稳定 unit/world/producer 上下文。重复事实按逻辑 backend/unit ID 排列序号，保证 Full+Reuse 与 Full 的公开 occurrence/元注解 ID 一致。公开属性过滤内部整数行号及 *_pk，保留文本业务 ID。

## 源码查询的坐标检查点

至少 64 KiB 的归档文本使用稀疏 UTF-16 坐标检查点，按内容哈希和坐标规则索引，随图库事务更新。已有检查点可复用。缺失或损坏时，查询在预算内扫描经哈希核验的原文。

## 索引连接与批量写入

暂存库独立于生产事务，按任务期限、取消、输入与可用空间边界写入。图库写连接只在提交窗口使用，基线连接只读。SQLite 长语句通过进度钩子遵守截止与取消。最终 COMMIT 开始后由真实持久结果裁决。

## JS/TS 声明词汇

JS/TS 支持 21 种声明和 6 种可见性，Java 使用独立约束。真实 Go 语义经 Rust worker 转成 GRA1，走公共候选入库并提供静态调用和源码查询。现行逻辑及物理版本见 [公共契约](../contracts.md#现行版本)。

## 图库恢复与正文保护

| catalog 13 和图库证据 | 处理 |
|---|---|
| 首次写入尚无提交意图，文件缺失或 SQLite 回滚为空库 | 空项目，允许首次索引 |
| 已确认版本或提交意图与活动版本、项目和提交回执吻合 | 加载该图，按任务回执恢复发布结果 |
| 有已确认版本或意图但缺库、库损坏、版本不一致或不可读 | 隔离该项目，返回 `GRAPH_UNAVAILABLE`，未知任务保留为 `recovery_pending` |
| catalog 不兼容、损坏或项目目录非空但 catalog 丢失 | 拒绝启动。保留原 home，另建空 home |

[图库恢复](../../crates/storage/src/graph_recovery.rs)负责探测、隔离和重新核对，活动图连接入口和读写协调留在 `live.rs`。存储诊断中的 `GraphFault` 保留目标、状态和原因。[展示层](../../crates/application/src/presentation/recovery.rs)为 doctor、GC 和恢复回执补充 `GraphIssue.action`，统一生成命令建议。

提交前在 catalog 记录任务和待发布版本。图库事务原子写入活动版本与任务回执，成功后再确认 catalog。任一项目引用不明时，手动和后台 GC 都暂停删除共享正文，仍可清理无关临时文件。GC 固定读者，在协调锁外展开清单，删除前复核所有版本和在途引用。

用 `doctor` 或 `storage recover` 查看 `graph_issues`。恢复匹配的原库和日志后，空闲时运行 `storage recover --apply` 或重启。重新核实后再查原任务。缺少匹配库时保留原 home，在新 home 重建。

### 归档正文修复

`BlobInstallPolicy` 只绑定单次冻结输入安装。并行暂存安装和发布前安装共用同一策略。共享 Store 不持有修复权限。

普通查询继续校验内容，`unchanged` 只说明输入未变。`storage recover --apply` 不改正文。显式 `index build --full` 可修复本次冻结输入包含的损坏副本，包括原文和 zstd。按摘要串行安装并固定 GC 引用，校验临时文件解码后的长度与 SHA-256，落盘后原子替换并同步目录。摘要不符时保留旧副本。日志 `blob_repaired` 记录项目和摘要，`blob_repair_summary` 记录数量。

## 直接调用归属

调用点身份与[公共字段](../contracts.md#直接调用归属)一致。发布前核对 call_site_owners 与 graph_nodes 的文件、world 及 node_units 的单元归属。相同位置的不同 world 可独立查询。增量替换删除旧 caller 的调用点和绑定，包含新版本零调用的情况。

## 导航索引

物理 schema 24 在同一发布事务内构造 navigation_refs。声明、独立调用点、仍在使用的外部符号以公开 ID 的 SHA-256 二进制摘要排序，定位键仅在当前图库使用。每次发布都从最终有效记录重建，涵盖增量删除和零输出。navigation_config 记录全图无冲突的最短整字节前缀长度，至少 4 字节。完整摘要相同则保留全 ID。解析同时检查前缀的上下界，命中多个实体必须报歧义。旧 home 保留，使用独立空 home 重建。
