# 六语言分析结果、证据与交付架构

**决策草案，2026-12-30。** 先确定在什么输入上得到了什么结论，再决定如何展示和续读。改变页大小、格式或导出位置，不能改变已完成的计算、证据归属或发布事实。

[全局实施清单](../todo/multilang-result-refactor-plan.md) · [查询专项与 T01–T28](../todo/query-evidence-refactor-plan.md) · [现行架构](../docs/architecture.md) · [现行契约](../docs/contracts.md)

## 1. 为什么要跨层改

### 1.1 新复现：交付上限改变计算结论

同一次建库后，向本仓 mock daemon 查询同一归档文件。每组固定 revision、文件与计算配置，只变 `--max-bytes`。

| 文件字节 | max_work | 页预算 | 基线 delivery.total | 枚举结论 | 实际检查 |
|---:|---:|---:|---:|---|---|
| 4,096 | 100,000 | 2 KiB | 100 | 完整 | 13 页拼回原文件 |
| 4,096 | 100,000 | 32 KiB | 1 | 完整 | 1 页拼回相同文件 |
| 420,000 | 100,000,000 | 2 KiB | 未提供 | 受限，limits 为 records | 首屏 |
| 420,000 | 100,000,000 | 32 KiB | 103 | 完整 | 首屏 |

复现用 [CliContract](../tests/cli_contract_e2e.py) 和 [MockProductHarness](../tests/product_support.py)，每组独立空 home，显式 `--dev-mock-fixtures`。在 fixture 根目录的 raw.txt 写入对应数量的 ASCII 小写 a，不加换行。大文件组在 home 的 `[resources.query]` 设置表中 max_work。两档预算都用同一 revision 发起新查。

```sh
codeana-cli index build --full
codeana-cli source raw.txt --source-mode archive --revision "$REV" --json --max-bytes 2048
codeana-cli source raw.txt --source-mode archive --revision "$REV" --json --max-bytes 32768
```

大文件在默认 max_work 下两档都先触发资源限制。提高两边相同的工作上限才隔离出记录限制。大文件仅对比首屏计算证据，未验证两链最终字节。本次使用现有 target/debug 产物，CLI、daemon、mock-worker 的 SHA-256 前 12 位依次为 `2c92c94a7418`、`80f670476c42`、`9c79ddbee2ad`。这是公共查询路径的功能复现，六语言真实产品验收另做。

```text
--max-bytes    → source 切片长度 → Record::Source 数 → 10,000 条计算上限
  2,048              41 B              10,244                截断
 32,768           4,096 B                 103                完整
```

[源码切片](../crates/query/src/source.rs#L445) 按页预算算块长，每块还会计入工作量；[查询上限](../crates/query/src/lib.rs#L1051) 与 [pipeline 上限](../crates/query/src/pipeline.rs#L536) 按记录截断。[工作区行读取](../crates/application/src/query_service.rs#L313) 也传入页预算。后者需单独验证。目标是一段源码始终算一个逻辑结果，交付分片数可以不同。

### 1.2 上游近期变化与取舍

以此前审查终点为起点，核对本地 Anatomist `32a83ea9fee1505ead8955b97963f6baee074bc9..c9380df37d7376caff141738a0485af6f362336a`。共 49 个提交，12 月 29 日 15 个，30 日 34 个，涉及 282 个文件。`codeana-cli compare` 返回 `graph: unknown no_index`，已用固定 SHA 的 Git 差异、实现、测试及文档交叉核查。没有据此推断运行时调用图，也不改变 code-ana 固定的上游来源基线。

| 上游提交与入口 | 借鉴的约束 | code-ana 的选择 |
|---|---|---|
| `a62b96bd`、`5cf94a53`、`97017f10`，QueryExecutor、QueryScope、EvidenceReducer | 单查和组合查询共享执行规则，父路径只向下传播，局部结论单向汇总 | 在 Rust 编译计划与窄读端口上执行。批次仍独立借连接、分配额度，不串行化所有分支 |
| `ed8b241a`、`8af0ac2e`，CallSiteBatch、AnswerRows | 读取可合并，重复输入仍有独立结论，大结果有界暂存 | 沿用 world、唯一哈希索引、500 项读取批次与已有 SQLite spool。上游 256 项及其耗时不作为本仓阈值 |
| `38165eee`、`73670352`、`58f158ca`，ScopeSummary | 只有原因或来源的续页也能辨认其归属 | 每页带本页涉及的最小上下文，保持精简文本及短引用。完整证明按需展开 |
| `918f445e`、`1ff05f7d`、`dde249d6`，Answer、DeliveryUnit、PublicResponse | 查询身份、计算结果、交付页彼此独立 | 用 Rust 类型与 protobuf，复用现有任务、分页、报告生命周期。无需引入 Java CLI 或其版本号 |
| `9889e497`、`22c59645`、`1f27298c`、`30e1745f` | 完整结果与单页分别校验，脚本直接消费新契约 | 按本仓 36 条公开命令路径核对，独立验证实际二进制和分发产物。保留语言扩展边界 |

按[本仓产品场景](cli-application-scenarios.md)确定范围。保留 `source` 作为统一源码阅读入口，明确排除 `method-body`、方法体持久化、额外 AST 提取及对应查询协议。也不引入历史多图库、跨语言动态推断或新的语言后端。

## 2. 全局边界与依赖方向

```text
五个 worker / 六语言 → GRA1 校验 → 候选图与覆盖 → 原子发布 → 固定 revision
                                                            │
工作区捕获 / Git 两端 / 已保存报告 ────────────────┬──────────┘
                                                   ▼
    查询执行、索引、比较、诊断等各自处理业务 → 已确定的结果 Answer
                                                   │
                           结果校验 → 交付条目 → 有界分页与单页校验
                                                   │
                           CLI 文本 / JSON / 导出 / gRPC / 任务回放
```

| 边界 | 唯一职责 | 必须移出的逻辑 |
|---|---|---|
| config、worker、graph-io | 冻结输入，产生并验证事实与能力覆盖，保持 VerifiedEnd | 语言后端不决定 CLI 展示、分页或查询完整性 |
| model | 身份、业务记录、证据、状态和不变量 | 业务记录不持有编码字节预算、cursor 或已渲染 JSON |
| query | 编译阶段、读图、遍历、静态策略、源码逻辑范围、局部结论 | 删除 SourceOptions 中页预算、按输出字节切片和针对交付的补偿 |
| application | 绑定上下文、调度、发布裁决、结果收尾、交付生命周期 | 移除 compare、batch、普通页、任务各自判定同一业务状态的分支 |
| storage | catalog、回执、只读图、临时条目和冻结页的原子留存 | 不解析展示格式、不向上暴露整数键 |
| contracts、CLI、daemon | 版本、类型转换、传输完整性、用户输入与最终写出 | 格式器不筛业务候选、不重算质量、不推断发布状态 |

在现有 crate 内分模块，维持 [依赖门禁](../scripts/check-architecture.py)。查询共用执行器，索引、比较、运维保留各自用例，只共用结果与交付契约。保留无索引文本读取、无 daemon 的 Git 比较和本地准备路径。

## 3. 五种身份必须分开

| 身份 | 组成与作用 |
|---|---|
| 任务幂等 | [request_hash](../crates/storage/src/tasks.rs#L22) 负责重复提交和冲突裁决。继续比较规范化提交参数，不能当查询等价键 |
| 查询语义 | 规范化操作、输入顺序和重复项、阶段与端点、筛选、算法、计算上限、语言策略版本及实际绑定。排除格式、detail、导出、请求 ID、页大小和 cursor |
| 已绑定结果 | 固定项目与图 revision/profile，或工作区捕获摘要、Git 两端 SHA、报告 ID。组合读取明确标出各证据来源。查询相同不代表不同次执行的结果可互换 |
| 输入与执行 | 每次输入出现均有分支、序号和执行编号。解析出零个或多个主体，主体按阶段、world、完整公开 ID 标识。重复主体可以指向共享计算，保留每条输入的成功、拒绝、来源和依赖缺口 |
| 交付 | 绑定结果标识、投影版本、视图、格式、详细程度、顺序和位置。允许调整后续页大小，不允许切换结果或格式。任务观察的事件序号与查询游标分开 |

[冻结请求摘要](../crates/application/src/paging.rs#L101) 只服务于交付恢复。新增规范化语义描述，不复用它或任务摘要。`--count`、`--ids` 仅改变视图，允许有等价性测试保护的流式快路径。查询 strict 是结果策略，索引 strict 影响发布门禁，应进入索引任务参数。取消与耗时受实际执行影响，显式记录中断，不以查询身份跨请求复用答案。

### 执行与汇总

```text
输入 [A, 无效, B, A]    4 个输入结论，A 的底层读取可共享
上游 A 和 B → C          2 条直接来源，C 的局部计算只做一次
A 有缺口、B 完整         C 的本地结论一致，经 A / B 到达的路径状态分别保留
```

1. 先在组内按过滤条件解析，完成 `--unique` 判定后再展开实际主体。无效输入保留原 selector 与错误，禁止伪造现场。批次分支间不共用会改变剩余配额的计算。
2. 以直接父执行和父业务行建立来源边。共享计算只复用局部事实；执行记录引用结果并单独保存输入和上游状态。只保留相邻阶段的完整工作集，历史仅保留直接关系与已结算条目。
3. 每次执行恰好收尾一次。解析状态、执行状态、语义充分性、计算枚举、上游缺口、交付、发布分别表达。未执行是未知，不适用单列，失败和零结果都有归属。禁止请求汇总反写局部结论。
4. 记录已发现、已处理、失败、受限和跳过数量，发现中断时总数未知。按业务身份保留行的重数，去重仅用于声明可共享的读取与片段。理由以完整结构去重，保留不同维度及所有关联目标。

## 4. 用现有 source 贯通六语言

| 要回答的问题 | 直接使用的能力 | 必须保留 |
|---|---|---|
| 声明或可执行区域在哪里 | `resolve`、`structure`、`source ID` | 直接执行区域、声明范围与名称范围分离。嵌套调用不重复归到外层 |
| 某次调用发生在哪里 | `calls`、`call-sites`、`source SITE --before 3 --after 3` | 精确现场、world、行窗和静态绑定 |
| 谁执行了该调用 | `source SITE --owner` | 校验唯一 caller、同文件同 world。缺失范围返回原因 |
| 可能调用哪个目标 | `call-sites → dispatch → source --from target` | 运行策略、候选与证明、空派发、每个来源及共享片段 |
| 刚修改的文件或归档是什么 | `source --path FILE --lines A:B`、`--source-mode archive` | 捕获身份与图版本分离，归档缺失或哈希不符明确失败，不静默换源 |

**源码只在读取时确定逻辑范围。** 复用 [SourceSession](../crates/query/src/source.rs) 的来源校验与位置策略。按来源身份、world、文件摘要、范围和读取模式标识片段。范围使用 UTF-8 字节半开区间，公开位置保持一基 UTF-16。计算只按实际读取、定位和逻辑结果计费。正文可按固定内部块暂存，不为大文件强制分配连续大对象。

交付时按最终编码预算切分源码、超长调用现场列表和可分片证明，保留逻辑 ID、父执行、总长度和连续区间。只在 UTF-8 字符边界切正文，换行与原始字节不得改写。游标记录条目及片内位置，动态调小预算仍可前进。不得把交付块计入计算条数。无法容纳最小上下文及一个合法片段时返回明确预算错误，游标不推进。

| 语言 | 真实 fixture 必须证明的差异 |
|---|---|
| [Java](../docs/modules/java-worker.md) | 精确、建模恢复、外部、重载、默认方法及 CHA，workspace-open/closed 与深度分别披露。初始化块、匿名类和 lambda 验证 owner |
| [Rust](../docs/modules/rust-worker.md) | HIR 静态绑定、闭包和 async 归属，按 crate/world 区分同文件，宏与动态目标缺口保留 |
| [Python](../docs/modules/python-worker.md) | Pyrefly 的 Any/union、外部和未提取内部声明分开，默认参数及 lambda 的 owner 与名称范围分开 |
| [Go](../docs/modules/go-worker.md) | 离线准备，MAIN/TEST 变体、init、跨包与接口方法，函数值未定时保留现场 |
| [JavaScript](../docs/modules/typescript-worker.md) | JS 标签、动态属性、嵌套函数、JS→TS 目标和源码坐标。调用原因按实际覆盖规则汇总 |
| [TypeScript](../docs/modules/typescript-worker.md) | 选中签名与实现分离，声明文件、重载、TS→JS、TSX 与无源码目标分别核验 |

按 [LanguagePolicy](../crates/model/src/language_policy.rs) 和 [BuildContext](../crates/model/src/build_context.rs) 显式选择。JS/TS 共用后端，独立验收。除 Java 外显式拒绝 CHA 和运行时实现枚举。FILES、混合语言和无语义配置另测，不依据扩展名猜测派发策略。

## 5. 一份结果，三种交付生命周期

| 对象 | 写入时点 | 校验责任 |
|---|---|---|
| `Answer` | 业务结束或有界中断时封存。包含绑定、执行结论、逻辑记录、直接来源、错误、摘要和必要引用 | 完整结果校验。执行只结算一次，主体、父引用、片段和原因可追溯，计数与状态相符 |
| `DeliveryUnit` | 投影选择后按需读取一条逻辑记录、执行结论、原因或来源，可带片内位置 | 校验所属执行、单位种类、片段范围及顺序。附带的上下文不单独计数 |
| `ResponsePage` | 依据最终编码预算截取，写出前确认 | 单页校验。本页只有原因也有绑定和执行上下文。校验结果与传输终态一致 |

用不可变摘要加可顺序访问的类型化条目表示完整结果，不要求全部装入内存。事实与证据分别按确定顺序追加，保留原业务排序，以执行编号关联。最后阶段业务行优先，随后交付独立结论、原因和直接来源。每页补齐所引用执行的最小上下文，后续页重复上下文不重复计数。单条事实与所有关联明细无需挤在同一页。

| 生命周期 | 实施决策 |
|---|---|
| 图查询、工作区文本和源码、pipeline | 计算完成后冻结有序条目。复用 [PageSpool](../crates/storage/src/pages.rs) 的块校验、压缩、留存和回收。读图租约结束前固定所需数据，续页不读新图或工作区。仅在确实产生 cursor 时发布冻结页 |
| batch、单次运维、导出 | batch 保留独立分支额度、最多双路和无 cursor 约定。先为必要状态预留空间，再给各分支确定前缀。仅在两侧均已交付时输出 join。超限标记 partial、遗漏及重查动作，严格拒绝保留已完成分支。导出统一原子写新路径 |
| compare、任务观察 | compare 保持固定 Git 两端和按文件段惰性计算，支持无 daemon。冻结已结算段内剩余片段，段间游标绑定 SHA、范围、首屏图证据边界和文件序号。图版本变化时保留 Git 结果，图观察标未知。任务观察继续按事件序号续读，不重跑任务 |

`record_count` 表示本页实际业务载荷条数，`returned` 表示本次推进的交付单位数，`offset` 累计已交付单位，逻辑结果计数另列。动态切片时用逻辑条目加片内位置恢复，不拿 offset 反推切片边界。未知总数保持未知。`--count` 只数业务结果，`--ids` 仅返回允许导航的业务身份。仅有证据的页允许 record_count 为零。只有真实 cursor 能触发继续交付。禁止在中间页、仅证据页或计算有缺口时输出“无匹配”。

**比较的约束**　[当前比较](../crates/application/src/compare.rs#L308) 先试编码再按大小移除 patch、声明或图观察。新实现每 100 个文件组成一个计算段，末段取余量，分段与展示预算无关，明确区分未计算、不可用和交付未完成。无 daemon 路径不引入对活动图库的依赖，按固定 SHA 和段位置重新取得 Git 内容，缺少对象或解析环境变化时明确失效。已绑定图的段内剩余数据使用原冻结机制。仅对已交付且仍能核验的锚点保留 verify-ref。手工坐标路径继续可用。

## 6. 写侧、任务与消费者

| 基线入口 | 全局约束 |
|---|---|
| [索引收尾](../crates/application/src/indexing/reporting.rs)、[发布协调](../crates/application/src/publication.rs) | 沿用单活动图事务和发布屏障。区分本次运行与已发布版本统计，复用时不把本轮零处理量写成图库为空。候选失败、旧图保留和无可读图分别记录 |
| [任务终态](../crates/application/src/task_runner/terminal.rs#L46) | 已提交 revision 由持久回执裁决。现有交付失败分支可覆盖原错误码，改为首个业务失败固定主因，报告、清理、编码、导出各记后续错误和有界省略数。恢复无法确认的质量与门禁保持未知 |
| [报告](../crates/application/src/reports.rs)、doctor、GC、recover | 将展示用 JSON 记录换成类型化载荷。报告保存当次执行结果，读报告操作有自己的执行状态。Markdown 只用于已有的报告导出，不复制第二条结果路径 |
| [分页](../crates/application/src/paging.rs)、[批次](../crates/application/src/query_batch.rs)、[普通输出](../crates/application/src/output.rs) | 共用预算、校验和错误优先级。业务侧不试编码决定保留哪些事实，编码侧不改原始 TaskResult。保留批次、观察和查询不同的续读能力 |
| [前台传输](../crates/contracts/src/query_delivery.rs)、[任务观察](../crates/application/src/task_runner/watch.rs) | 保留前台编码字节块和后台类型化事件两种传输。检查帧序号、长度、版本、唯一终态与流闭合。交付断开不能撤销已提交索引 |

### 契约来源与发布

- 以 Rust 类型及操作登记为唯一字段来源。登记输入、输出变体、允许视图、身份要求、字段必填性、空值、分页能力和文本显示规则。复用 [应用输入](../crates/application/src/input_contract.rs) 与 [查询输入](../crates/query/src/input_contract.rs) 的分工。语言特有扩展限定在对应命名空间，公共字段封闭。
- 生成 JSON Schema Draft 2020-12 与操作清单，CI 检查再生成无差异。运行期直接校验类型化对象和跨记录不变量，独立测试程序校验真实 JSON。文本按显示、共享、压缩、详细、机器专用分类，每个隐藏字段有理由。文本可合并相同头部，缺口、来源、绑定和下一步必须可读。
- 校验失败且无更早主因时返回 `OUTPUT_CONTRACT_VIOLATION`、退出 1，禁止写出损坏正文、有效游标或导出文件。失败回执保留原发布事实与已知主因。业务失败已决定退出码时按主因保留，附带契约错误。
- 与查询专项一起切换 daemon 24、公开投影 15、catalog 14。由于报告持久化包含[旧 Evidence](../crates/application/src/reports.rs#L100)，计划将索引报告 7 升至 8。旧协议、游标、回放和报告只做明确拒绝。保留旧 home，独立新 home 重建。worker 31、SDK 6、GRA1、图库物理 24、逻辑 39 保持原契约。未发现需要为本轮修改解析器、图行或 ABI 的证据。
