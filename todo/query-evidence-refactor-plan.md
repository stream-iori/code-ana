# 六语言查询证据模型与执行链路重构

2026-12-30 纳入[六语言重构总计划](multilang-result-refactor-plan.md)。本专项负责 Q01–Q11 和 T01–T28，实施顺序与发布门禁由总计划统一安排。新增的源码页预算反例、执行身份与交付模型见[全局设计](../design/multilang-result-contract.md)。

**待实施。** 在公共 Rust 查询层按主体执行，按调用点保存证据，按阶段汇总。直接替换旧查询模型、协议和交付格式，删除历史兼容路径。

| 项目 | 约定 |
|---|---|
| 调查基线 | 2026-12-29，code-ana `398c122`。本文所有版本变更和验收项均为计划 |
| 问题线索 | Anatomist `4102939`、`d3af2c2`、`32a83ea`。不变更仓库固定的上游参考提交，不移植其 schema 44 |
| 覆盖 | Java、Rust、Python、Go、JavaScript、TypeScript，五个 worker 共用查询实现 |
| 改造边界 | model、query、storage 查询、contracts、application、daemon、CLI、测试与现行文档。保留各语言的分析和派发策略 |
| 交付条件 | 证据可定位到主体和现场，空结果可解释，分页与回放不改变证据，精确查找不扫描调用点表 |

```text
已发布图，固定 revision
        │
        ▼
解析端点 → 按主体去重 → 批量取事实 → 独立执行 → 阶段收尾
                 │                      │           │
                 └── 保存直接来源 ──────┘           ├── 下游只消费业务记录
                                                    └── 生成有界摘要
交付顺序    业务记录 → 主体与现场证据 → 来源关系
```

## 1. 基线与故障判据

### 1.1 两个必须先复现的错误

```text
站点切换    caller ── site1，可能绑定 ──▶ callee ── site2，精确绑定 ──▶ end

查询        call-sites caller
            dispatch
            calls --from target
            source --from site
```

| 检查 site2 | 基线单查 `call-sites callee` | 基线多跳来源 | 目标 |
|---|---|---|---|
| binding | resolved | possible | resolved |
| binding_complete | true | false | true |
| 枚举 | not_requested | partial | not_requested |
| 原因 | 无 | 引用了 binding1 | site2 无局部缺口，site1 的原因仍可沿来源找到 |

```text
多主体      A → middle → end       trace 深度 1，未搜完
            B → 无调用             trace 深度 1，已搜完
```

两个入口同名、公开 ID 不同。用 `resolve entry` 接 `trace --target end --depth 1`，两个主体均返回零条路径。交换 A、B 的出边，改造前两次均只看到第二阶段 `limits=["depth"]`。改造后受限 ID 必须从 A 变为 B。Java 再用两个类型和一条超过深度的继承链，在 `workspace-closed` 下复现。

**证据边界**　基线 `codeana-query` 的 51 个单测通过。临时内存图按六种语言策略复现了现场错配和 trace 归属丢失，Java 还复现了运行时实现归属丢失。SQLite 在物理 schema 24 上验证过代表性谓词。真实 worker、完整生成 SQL、端到端交付和性能仍待验证。

### 1.2 代码核查清单

| 编号 | 级别 | 基线行为及改造入口 | 阶段 |
|---|---|---|---|
| Q01 | P0 | [现场 ID 和证据分别继承](../crates/query/src/pipeline.rs#L330)，新 ID 可配上旧证据 | S1、S3 |
| Q02 | P0 | [阶段与全局分别合并](../crates/query/src/pipeline.rs#L534)，丢失主体身份 | S2 |
| Q03 | P1 | [StageEvidence](../crates/model/src/query_protocol.rs#L59) 只有阶段字段，空主体无法独立交付 | S1、S6 |
| Q04 | P1 | [派发只取首个原因](../crates/query/src/dispatch.rs#L114)，[空候选由下游补原因](../crates/query/src/pipeline.rs#L490) | S4 |
| Q05 | P1 | [CallRelation](../crates/model/src/records.rs#L318) 同时维护 sites、locations，[展示时逐个查找](../crates/application/src/presentation.rs#L618) | S1 |
| Q06 | P1 | [按输出复制 incoming](../crates/query/src/pipeline.rs#L530)，多次汇合后可能放大中间内存 | S3 |
| Q07 | P1 | [每个 selector 进入 coverage](../crates/query/src/lib.rs#L1018)，相同范围可重复查询 | S5 |
| Q08 | P1 | [查询收尾统一补绑定](../crates/query/src/lib.rs#L1049)，内外层都可能读取同一批现场 | S5 |
| Q09 | P1 | [冻结页保存整份输出元数据](../crates/application/src/paging.rs#L392)，若把明细放入终态，每页都会重复编码 | S6 |
| Q10 | P2 | [整批哈希解析失败时退回表达式谓词](../crates/storage/src/graph_query.rs#L499)，可能扫描调用点表 | S5 |
| Q11 | P2 | [Evidence 合并](../crates/model/src/lib.rs#L721) 反复复制、排序和去重 | S2、S6 |

## 2. 实施清单

```text
S0 固定失败 → S1 身份与模型 → S2 主体执行
                               ├─ S3 来源追踪 ──┐
                               ├─ S4 派发收尾 ──┼→ S6 协议与分页 → S7 清理 → S8 验收
                               └─ S5 读图优化 ──┘
```

### S0　先固定失败

- [ ] 在实施前记录实际基线 SHA、工具链、SDK、二进制摘要、输入摘要、预算和应用 home。基线变化时重新核对上述入口。
- [ ] 在 [query 测试](../crates/query/src/tests/pipelines.rs) 中按 `LanguagePolicy::ALL` 建立两个反例，另补 Java runtime 反例。断言正确行为，保存旧实现失败回执。
- [ ] 固定查询顺序、结果、SQL 次数、实际查询计划、工作量、峰值 RSS 和编码字节。改造前后分别使用独立空 home。
- [ ] 登记 [场景](../tests/scenarios.toml)、[产品分片](../tests/product_cases.txt)、改动覆盖映射和架构规则。使用仓库自建 fixture。

### S1　替换身份与证据模型

| 类型 | 必须包含 | 约束 |
|---|---|---|
| `CallSiteId` | 32 字节哈希 | 对外唯一格式为 `call-site:` 加 64 位小写十六进制。短引用在入口展开，内部整数主键不可见 |
| `SiteKey` | world、CallSiteId | world 取现场所有者，不能取候选目标或源码目标的 world |
| `CallOccurrence` | SiteKey、path、range | `CallRelation.sites` 改为现场对象列表，删除 locations 和独立 ID 数组 |
| `CallSiteEvidence` | SiteKey、binding、dispatch | 现场身份与证据整体关联。binding 保留状态、完整性、原因集合，dispatch 显式区分未请求、未执行、已执行 |
| `SubjectResult` | branch、input_index、execution_id、stage、world、subject_id、state、semantic、enumeration、limits、reasons、next、output_count | 输入按出现顺序登记，执行编号在一次结果内唯一。主体身份用于共享局部计算，拒绝输入无虚构主体 |
| `EvidenceReason` | code、关联主体、现场或目标、details | 按结构化字段去重。生产者扩展保留原始代码和上下文，禁止拆字符串恢复身份 |

- [ ] 同步 calls、trace、批次关联、端点提取、排序、短引用和文本投影。遍历现场对象一次即可取得坐标与身份。
- [ ] 在输入组内先执行过滤与唯一性检查。允许多根时才展开实际主体，各根独立执行。未解析输入记录原始选择器、输入序号及错误，禁止伪造公开 ID 或把筛选失败当派发缺口。
- [ ] 主体状态使用 `completed / limited / unavailable / skipped / failed`。语义和枚举分别表示完整、不完整、未知。未执行的维度保留未知，零条业务结果也要登记已执行主体。
- [ ] 绑定、派发和源码读取的原因分别保存。派发记录算法、分析世界、语义、枚举、限制和全部原因。删除单值 `SiteEvidence.reason`。

### S2　按主体执行，按阶段收尾

- [ ] 单查按单阶段执行。批次的每个分支独立使用同一执行接口，保留分支预算、错误边界和固定 revision。pipeline 每阶段只从上阶段业务记录取端点。
- [ ] 请求上下文持有只读 reader、revision、现有 `ResourceBudget`、coverage 与绑定缓存、来源关系。缓存限于当前请求或独立批次分支，所有保留内存及工作量先计费。
- [ ] 阶段内仅对相同主体、策略和分析上下文的计算去重。重复输入分别结算，保留直接父执行和各自路径状态。在阶段边界统一汇总，移除内外两次可变合并和每次 merge 的全量排序。
- [ ] 预算耗尽时保留已完成主体，当前主体记为受限，已发现未执行主体记为跳过。输入发现中断时标记发现不完整，禁止推测未发现总数。阶段无输入与上游受限分别记录。
- [ ] 局部失败保留主体及重查动作。根版本冲突、图不可用和请求无效维持请求级失败。全局 coverage 单独归属到有效读取范围。

| 情况 | 主体语义 | 主体枚举 | 汇总与交付 |
|---|---|---|---|
| 完整空结果 | 完整 | 完整 | 允许在所选静态范围内作否定判断 |
| 开放世界、动态目标未知 | 不完整 | 按实际遍历 | 可与计算限制并存 |
| 深度、工作量或记录限制 | 按实际语义 | 不完整 | 标出受限主体和原因 |
| 上游有缺口、下游成功 | 下游独立判定 | 下游独立判定 | 请求保留上游缺口 |
| 仅发生交付分页 | 不变 | 不变 | 只更新 delivery 和 cursor |

### S3　只保存直接来源，交付时展开

```text
阶段 1      阶段 2      阶段 3
  A ──┐             ┌── D
      ├──── C ──────┤
  B ──┘             └── E
```

- [ ] 中间帧按阶段登记主体、业务行及直接来源边。C 只计算一次，保留 A、B 两条输入边。删除 `Vec<Vec<SourceLink>>`、逐输出 `incoming.clone()` 和逐跳复制完整 `input_rows`。
- [ ] 切换现场时建立新 SiteKey，批量获取该现场绑定。未运行该现场派发时标记 `not_requested`。同一现场的静态绑定可复用，派发证据限定到实际执行阶段、算法、分析世界和深度。
- [ ] 交付时按稳定顺序迭代展开来源，保留从 1 开始的输入行号、现场、目标及片段关联。内部引用不公开。相同 revision、world、内容摘要、范围及读取模式的片段仅交付一次。
- [ ] 展开、保留和编码均受预算约束。路径组合超限时披露来源不完整和动作，不丢弃已确认的主体状态。保持工作区正文哈希校验与归档读取边界。

### S4　派发返回完整结果

- [ ] 所有策略返回含 SiteKey、候选集合和局部证据的 `DispatchResult`。即使候选为零也返回证据，禁止由 pipeline 猜测原因或回写现场状态。
- [ ] 区分缺失绑定、部分绑定、算法过滤、无可执行候选、声明归属不明、开放世界和计算耗尽。删除取首条原因的逻辑。多个独立原因同时保留。
- [ ] Java 保留 CHA、精确绑定、抽象方法与默认方法、开放世界及 runtime-implementations 策略。其他五种语言只执行已发布的静态策略，显式拒绝不支持的能力。
- [ ] trace 和 Java runtime-implementations 复用主体收尾逻辑。上游语义缺口不能产生本地主体的深度限制。

### S5　批量读图与索引

| 读路径 | 改造 | 验收标准 |
|---|---|---|
| coverage | 按 revision、module、scope、world、实际覆盖范围缓存。incoming 和 runtime 使用扩展后的有效范围 | 同一有效范围的读取次数不随主体数量线性增长 |
| 现场绑定 | 汇集本阶段需要的 SiteKey，去重、扣除命中，再按最多 500 个一批读取 | 只缓存完整读取，已证实的空集合可缓存。删除内外层无条件补读 |
| 精确现场 | 解析合法哈希，SQLite 直接绑定 BLOB，使用 `stable_hash = ?` 或批量 `IN` | 命中 [idx_call_sites_public_identity](../crates/storage/src/compact-schema.sql#L388) |
| 绑定目标 | 单个 parent 与批量 parents 统一分类，按 call_site_pk 关联 | 命中 idx_call_site_targets_site |
| 非法与混合 ID | 只将合法哈希送入现场投影，无合法哈希时跳过该投影。声明投影仍按原始 ID 精确匹配 | 不回退到 `lower(hex(stable_hash))` 比较，不把空过滤误当无条件查询 |

- [ ] 保留 module、scope、world、路径和可见性过滤。哈希格式化只用于公开展示。区分合法 ID 不存在、输入不可用、资源耗尽与数据库错误。
- [ ] 对真实生成 SQL 及其绑定参数执行 `EXPLAIN QUERY PLAN`，检查调用点表访问方式。避免依赖 SQLite 对整棵计划的文本排版。

### S6　替换终态协议和冻结页

```text
Terminal    请求摘要 + 阶段摘要（最多 16 阶段）+ 交付状态
PageSpool   业务记录 → 主体与现场明细 → 来源关系
cursor      冻结序列位置，固定 revision、视图和顺序
```

- [ ] 摘要由主体结果、实际覆盖范围及输入发现状态一次性生成。摘要仅存状态、计数、有限原因类别及重查动作。主体和现场明细进入可分页条目，禁止在每页重复发送全部明细。
- [ ] 结果按业务键排序，明细按阶段、world、主体 ID、现场排序，来源按输入路径、现场、目标及片段排序。使用稳定公开身份跨页关联。分页条目不能重新作为 pipeline 业务输入。
- [ ] 在冻结前确定投影视图。默认文本列出缺口主体，详细文本和 JSON 提供完整明细。`--count` 只统计业务结果，`--ids` 仅投影可导航业务身份，两者保留有界摘要。
- [ ] 区分逻辑业务数、本页载荷数和交付推进量。cursor 记录条目与片内位置。交付分片不占计算记录额度，续页携带本页所需的执行上下文，不重复计数。枚举未完成时省略业务总数。零条业务结果仍能交付证据页。
- [ ] 复用 [PageSpool](../crates/storage/src/pages.rs) 和现有冻结生命周期。续页、重启恢复及任务回放读取冻结证据。单条必需记录超限返回明确错误，禁止静默裁剪。
- [ ] 批次无 cursor。预算不足时披露已省略条目、受影响分支和 next。保留其他可用分支。按请求摘要及实际交付判定 partial 与严格拒绝，严格拒绝退出 3。
- [ ] 同步 [protobuf](../proto/codeana/v1/task.proto)、双向映射、CLI、daemon、任务事件、冻结页顺序策略和最终字节计量。

### S7　一次切换，删除旧路径

| 接口 | 基线 | 目标 | 切换要求 |
|---|---:|---:|---|
| daemon | 23 | 24 | CLI 与 daemon 同步更换，拒绝混用 |
| 公开投影 | 14 | 15 | 仅新格式，移除旧输出与解码分支 |
| catalog | 13 | 14 | 隔离任务、事件、回放和冻结页。使用独立空 home 重建，保留旧 home |
| 索引报告 | 7 | 8 | 报告保存的 Evidence 同步切换，拒绝旧报告 |
| 图库物理 / 逻辑 schema | 24 / 39 | 24 / 39 | 沿用已有二进制索引，无新增图库 DDL |
| worker / SDK | 31 / 6 | 31 / 6 | 保持现有语言交付边界 |

- [ ] 删除旧 StageEvidence、单原因现场证据、平行数组、旧来源传播、空派发补偿及其协议映射。删除仅为上述旧格式存在的默认值、别名、快照和兼容用例。
- [ ] 禁止双读双写、自动迁移、旧格式转换和旧执行路径回退。仅保留清晰的版本拒绝测试。旧协议测试中仍有价值的行为断言改写为新契约用例。
- [ ] 同步 [架构](../docs/architecture.md)、[公共契约](../docs/contracts.md)、[查询](../docs/modules/query.md)、[存储](../docs/modules/storage.md)、[运行时](../docs/modules/runtime.md)、[Agent 指南](../docs/skills/code-ana/SKILL.md)、[当前实现](../docs/current-state.md) 和根目录版本约定。更新测试登记、架构检查、覆盖映射及文档版本检查。

## 3. S8 验证与放行

### 3.1 六语言矩阵

“必测”覆盖公共模型和真实产品路径。真实前端难以稳定构造的特殊绑定组合在内存图补测，单列覆盖边界，禁止用内存图替代产品实跑。

| 场景 | Java | Rust | Python | Go | JS | TS |
|---|---|---|---|---|---|---|
| 现场切换、静态绑定、未知目标 | 必测 | 必测 | 必测 | 必测 | 必测 | 必测 |
| 重复调用、共享片段、来源汇合 | 必测 | 必测 | 必测 | 必测 | 必测 | 必测 |
| trace 多主体截断、完整空结果 | 必测 | 必测 | 必测 | 必测 | 必测 | 必测 |
| 派发零候选与上游缺口 | 必测 | 必测 | 必测 | 必测 | 必测 | 必测 |
| 查询一致性、分页、回放、索引 | 必测 | 必测 | 必测 | 必测 | 必测 | 必测 |
| CHA、开放世界、runtime-implementations | 必测 | 验证拒绝 | 验证拒绝 | 验证拒绝 | 验证拒绝 | 验证拒绝 |

### 3.2 定向用例与判据

| 用例 | 输入与变化 | 必须断言 |
|---|---|---|
| T01–02 | 不确定 → 精确，精确 → 不确定 | 第二跳与独立查第二个现场相同，第一跳原因仅属第一跳 |
| T03–04 | 多个原因，两个现场调用同一目标 | 原因无遗漏，两份现场、位置和来源均可定位 |
| T05–06 | A 受限、B 完整，交换出边再测 | 仅受限主体 ID 随之切换。重排输入不改变归属 |
| T07–08 | 完整空分支与有结果分支并存，上游 partial | 空主体有独立结论，下游成功不覆盖上游缺口 |
| T09–10 | dispatch 首阶段或中间阶段无候选，exact 过滤全部候选 | 零候选、缺失绑定、过滤、计算受限分别可辨 |
| T11–12 | 多个来源共享片段，A/B 汇入 C 再分叉到 D/E | 正文去重、C 计算一次、四条来源路径正确 |
| T13–14 | 同位置不同 world，同一现场不同派发选项 | 不跨 world 或策略上下文复用派发证据 |
| T15–16 | Java 开放与封闭世界，多个类型各自枚举实现 | 开放原因只归对应主体，深度截断独立 |
| T17–18 | 发现输入、执行主体和展开来源时分别耗尽预算 | 已完成状态稳定，未知与跳过可辨，不伪造总数 |
| T19–20 | 大写、错误长度、非法字符、混合列表、前缀重叠声明、合法缺失 ID | 无现场全表扫描，声明仍可命中，未找到与存储失败区分 |
| T21–22 | 每页 1、2、10、100 条，中途调页大小，只有证据无业务行 | 跨页拼接无丢失、重复或空转，业务计数独立 |
| T23–24 | 续页前改源码、发布新 revision、重启 daemon，回放已完成任务 | 冻结结果与原 revision 一致，未执行新查图 |
| T25–26 | protobuf 往返、文本与 JSON、count 与 ids、批次超预算 | 状态映射无损，摘要一致，partial、next 及严格退出码正确 |
| T27–28 | 旧 CLI、旧 catalog、旧冻结页，当前客户端新 home | 明确拒绝旧格式，不迁移或破坏旧数据，新链路可用 |

### 3.3 等价性与性能

固定 revision、查询选项和选择范围。在没有计算截断的前提下，按完整主体身份对齐结果，比较候选、绑定、语义、枚举、限制、原因及来源。忽略页号、分支名和局部展示引用。

| 对照组 | 判定 |
|---|---|
| 单查 ↔ 批次分支 ↔ pipeline 对应阶段 | 限批次支持的 resolve、一跳 calls、call-sites、dispatch、references、source。批次显式指定 world |
| 单查 ↔ 多输入 pipeline | trace 和 Java runtime-implementations 逐主体对比。受限场景另按 T05–06、T15–18 判断 |
| 输入置换、重复选择器、加入无关受限主体 | 已完成主体局部结果稳定，重复来源保留 |
| 改变事实插入顺序、增量与全量建库 | 相同语义输入按公开身份和实际来源对齐，不依赖内部整数键或 revision 字面值 |
| 冻结页组合 ↔ 同一视图的一次完整交付 | 除分页元数据外，业务记录、主体证据和来源完全一致 |

| 容量场景 | 固定取值 | 记录与检查 |
|---|---|---|
| 精确查找及批量绑定 | 1、100、500、501、1,000 个现场 | 实际 SQL、执行计划、批次数，检查 500/501 边界 |
| 多主体与汇合 | 100、1,000、10,000 个主体，1,000 个共享目标 | coverage 次数、实际执行主体数、直接来源边数、预算耗尽点 |
| 深链 | 2、4、8、16 个阶段 | 中间保留内存、最终路径数、来源展开工作量 |
| 输出与预算 | 2 KiB、64 KiB、1 MiB、8 MiB，正常、临界、耗尽 | 最终编码字节不超限，摘要不随主体数线性增长，单条超限可解释 |

每版每组固定输入测一轮，使用独立空 home、固定产物路径、相同查询顺序和预算。Native 不分冷热。记录耗时、进程树峰值 RSS、工作量、SQL 次数和各类输出字节。性能异常必须查证原因，单次耗时差异不作为稳定收益结论。

### 3.4 验证入口与回执

- [ ] 先运行模型、查询、真实 SQLite、协议和应用层定向测试。Java fixture 优先，再运行 Rust、Python、Go、JS/TS 和五后端混合产品用例。
- [ ] 复用 [六语言 fixture](../tests/support/execution_regions.py) 的准备逻辑，单独新增 `multilang_analysis_e2e.PreparedGoMatrix.test_query_evidence`。同步更新原 `test_execution_regions` 的现场结构断言。核对两项均实跑，不依赖选测猜测覆盖范围。
- [ ] 运行风格、文档、预检、Rust 产品回归和综合门禁。记录已执行、复用、跳过、失败及改动行覆盖。沿用放行的二进制路径，不覆盖原始失败回执。

以下命令用于后续实施。若代码基线已前移，BASE 替换为 S0 记录的实施前提交。

```bash
BASE=398c122
EVIDENCE="$PWD/target/multilang-result-refactor/$(date +%Y%m%d-%H%M%S)"

cargo test --locked -p codeana-model
cargo test --locked -p codeana-query
cargo test --locked -p codeana-storage
cargo test --locked -p codeana-contracts
cargo test --locked -p codeana-application

just check-style
just check-docs
just test-preflight "$EVIDENCE/preflight"
just test-rust
just test-local "$BASE" "$EVIDENCE/local"
just test-verify "$BASE" "$EVIDENCE/verify"
```

综合门禁中断后，在同一证据目录执行 `just test-resume "$EVIDENCE/verify"`。另起一轮使用新目录。每轮保留原失败回执、基线与改造后结果、SQL 计划、预算、测试报告及门禁回执。

### 3.5 完成条件

- [ ] Q01–Q11 均有关联测试或测量证据，T01–T28 通过，六语言矩阵逐项登记。
- [ ] 单查、批查、pipeline、冻结页和任务回放满足适用的等价性约束。
- [ ] 证据不会跨现场、跨主体或跨 world 串用。零业务结果、未知和受限可区分。
- [ ] SQL 计划及读取次数达标，来源中间状态无按路径深拷贝，明细不挤占每页终态。
- [ ] 旧契约与兼容路径清理完成，五后端真实产品、风格、文档、PR 和完整门禁通过。
- [ ] 将实际版本、回执位置、失败与待验证项写回现行文档。开发构建、mock 和局部通过不能作为正式放行结论。
