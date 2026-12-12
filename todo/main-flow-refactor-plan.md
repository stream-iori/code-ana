# 主流程简化与职责收敛实施计划

**先修复取消收尾和可见性别名，再简化公共流程，分别梳理 Java、Rust、Python、JS/TS 的语义提取。** 保留现有进程边界、公共执行器和原子发布。

评审基线 `8e38961`。当前均待实施。两项复现来自同提交的隔离副本，正式回归需在仓库内重新建立。原 [CLI R1–R3](refactor.md) 的完成状态保持不变。

**按语言查看**　[Java](#h1-java-调用事实) · [Rust](#h2-rust-来源筛选与增量) · [Python](#h3-python-目标分类与覆盖) · [JS/TS](#h4-javascript-与-typescript-的绑定和组图) · [四后端混合验收](#h5-四后端混合验收)

## 1. 执行顺序

| 编号 | 优先级 | 工作 | 建议前序 | 交付标准 |
|---|---|---|---|---|
| A | P1 | 取消后等待全部暂存工作退出 | 无 | 返回时无遗留写入，提交前失败不发布 |
| B | P1 | 规范化 Java 可见性，核对其他语言的过滤范围 | 无 | 别名返回同一批公开 ID，未知值明确报错 |
| C | P2 | 统一严格质量判断 | A、B 的缺陷修复 | 未变化、事务和任务终态使用同一谓词 |
| D | P1 | 区分索引计划和实际执行结果 | A、C | 一处选择交付方式，按实际来源确认 |
| E | P1 | 复用编译后的查询计划 | B 的别名修复 | 每次执行只编译一次，续页零次 |
| F | P2 | 合并有重复的 Java 工具链复核 | D | 保留每个必要的漂移检查时点 |
| G | P2 | 拆分任务编排和 worker 通信 | A、D、E | 主流程只调度步骤，异常出口一致 |
| H | P2 | 四个后端分别收敛目标选择、证据与组图规则 | A、B 的缺陷修复后分后端实施 | H1–H4 各自验证，H5 验证混合项目 |
| I | P3 | 隔离检查点存储实现 | D | 索引流程仅依赖所需操作 |
| J | P3 | 修正版本与 worker 复用说明并补检查 | 可独立做 | 版本只维护一处，文档与实际收发一致 |

- [ ] A、B 分开提交，分别保留修复前失败和修复后通过的记录。C 是 D 的小前置。D、E 可以分线推进。
- [ ] D 按计划选择、执行结果、发布确认拆开。E 按编译接口、路由迁移、删除旧入口拆开。G 的任务和 worker 各自提交。每步都能单独验证和回退。
- [ ] 只在受影响的入口改动。沿用 `Engine` 装配、CLI 到本机 daemon 的 gRPC、四类独立 worker、GRA1 和查询读端口。保持项目隔离、公开 ID、协议、数据库格式、摘要与请求幂等语义。能力扩展单独评审。

## 2. 主流程验收目标

```text
索引   捕获 → 识别基线和单元 → Discover → 选择计划
                                        ├─ 未变化 → 复核输入和证据 → 返回原版本
                                        └─ 有更新 → 流式或归档 → 等待暂存完成
                                                     → 事务裁决 → 提交后确认
       各出口都回收本次资源。续跑成功且任务回执落盘后再清理检查点，失败保留有效进度

查询   接入校验 → 绑定 ┬─ 续页 → 读冻结结果
                       └─ 新请求 → 编译一次 ┬─ 工作区源码 → 读取指定文件
                                           ├─ 工作区文本 → 捕获后搜索
                                           └─ 图查询 → 固定版本后执行
       新结果按同一套证据、排序和分页规则交付
```

| 判断放在哪里 | 归属 | 保留在操作现场的检查 |
|---|---|---|
| 参数是否合法、如何规范化、阶段如何衔接 | 查询输入契约和编译结果 | CLI 和 daemon 各自校验外部输入，绑定时核对项目、版本和 cursor |
| 能否复用、如何更新、如何交付 | 单元合并模型与应用层计划 | 重新读取实际基线、文件哈希、检查点身份与归属 |
| 是否满足严格质量要求 | `Evidence` | 事务内决定提交或回滚，任务层决定状态和退出码 |
| 本次是否需要确认 | 单元实际结果 | 提交后核对 worker、attempt、revision，等待确认或回收 |
| 会话能否转移、记录是否完整 | 现有 `Session`、`Receiver` | 收发时检查取消、截止时间、范围、计数、摘要和结束标记 |

- [ ] 按上表逐项删除主流程里的重复推导。保留会随时间变化的检查。纯模型不访问文件、进程或 SQLite，应用服务不拼 SQL。
- [ ] 用 [Session](../crates/worker-runtime/src/session.rs) 和 [AnalysisSession.analyzeCaptured](../lang-java-adaptor/java-bridge/src/main/java/dev/codeana/adapter/AnalysisSession.java) 核对状态与步骤的分工。按职责拆分，验收看调用者能否直接读出正常路径、失败出口和资源所有者，文件行数仅作定位参考。

## 3. A · 取消、失败与暂存收尾

入口见 [stream_unit](../crates/application/src/indexing/execution.rs)、[archive_unit](../crates/application/src/indexing/execution/delivery.rs)、[Worker::analyze](../crates/application/src/worker.rs) 和 [stage_with_blobs](../crates/application/src/ports.rs)。

| 证据 | 需要保证的行为 |
|---|---|
| 已复现。单单元流式续跑在 Begin 后取消，`receive_batch_checkpoints` 分支提前返回，`CANCELLED` 返回时仍有 1 个暂存任务排队，临时修复后为 0 | 等所有已启动的写入退出再返回。该实验只证实等待缺口，未观察到半图发布 |
| 待验证。归档写入、批次保存和正文安装同其他分支竞争 | 用独立用例确认任一分支先结束时，另一分支的写入句柄仍有人等待 |

- [ ] 在模块内加测试夹具，用模拟 IPC、单个阻塞线程和屏障固定顺序。收到 Begin、确认暂存已排队后取消，释放屏障前不得返回，释放后断言任务计数为 0。测试辅助代码限定在测试构建中。
- [ ] 将 `select!` 两侧结果汇入同一收尾路径。先停止生产并关闭发送端，解除背压，再等待暂存和已启动的保存工作。处理尚未收到 Begin、已启动、已结束三种状态，避免提前 `?` 丢失句柄。
- [ ] 分别验证归档写入、`save_batch`、正文安装先失败及先完成的组合。若能复现遗留写入，同步修复句柄归属。失败后停止接收新写入，等待结束后再移除临时目录、释放租约和执行许可。
- [ ] 固定错误优先级。保留取消、超时、检查点和协议的原始原因。若传输只报告 `CandidateStreamClosed`，返回导致关闭的底层存储错误。收尾错误保留诊断。
- [ ] 验收覆盖 Begin 前后、队列阻塞、写入中、保存失败、断流和完成竞态。提交前失败时旧图与活动 checkout 不变，无发布 Ack，终态后无在途写入。提交后的中断按持久回执恢复，确认、报告或清理失败不能撤销提交。

## 4. B · 可见性过滤

链路为 [JavaDeclarationFacts](../lang-java-adaptor/analysis-core/src/main/java/com/anatomist/extract/JavaDeclarationFacts.java) → [查询预检和过滤器](../crates/query/src/lib.rs) → [SQL 读取](../crates/storage/src/graph_query.rs)。当前 Java 写入 `package`，查询允许别名，SQL 按原字符串匹配。

- [ ] 在同一临时 SQLite 图放入包级和私有声明各一条。按 `package / package-private / private` 顺序查询，复现命中数 `1 / 0 / 1`，修复后要求 `1 / 1 / 1`。两种包级写法的公开 ID、顺序和证据相同，私有对照 ID 不同。
- [ ] 在查询编译入口统一解析 `VisibilityFilter`。未指定返回无过滤，`package-private` 规范为 `package`，未知值返回 `INVALID_VISIBILITY`。传输层保留字符串，编译后的 `Selection` 和 `FactFilter` 只传规范值，SQL 保持精确匹配。
- [ ] 对照 [输入契约](../crates/query/src/input_contract.rs) 检查 CLI 帮助、daemon 直接请求、`search-code`、允许该过滤的 pipeline 和冻结续页。验证空值、已有合法值、非法值、混合语言和不同 world，保留不支持的操作组合错误。
- [ ] 单列能力差异。对照 [DDL](../crates/storage/src/anatomist-schema.sql)、[Rust 模型](../crates/model/src/rust.rs) 和 [JS/TS 模型](../crates/model/src/typescript/semantics.rs) 记录 Rust 的 `crate/restricted` 与 JS/TS 的 `module/namespace/local` 可入库但预检拒绝。
- [ ] **独立决策**。建议另一个变更开放这五个规范值，逐项补生产者、查询、帮助、语言范围与真实 fixture 对照。若维持现有范围，文档和测试须明确拒绝。别名修复保持当前公开范围，不放宽 Java 或 DDL，不把不支持当作零命中。

## 5. C · 严格质量判断

- [ ] 在 [Evidence](../crates/model/src/lib.rs) 增加 `meets_strict_quality()`，只返回 `semantic && enumeration`。替换 [未变化分支](../crates/application/src/indexing/execution.rs)、[enforce_strict](../crates/application/src/task_runner.rs) 和 [发布事务](../crates/storage/src/staged.rs) 的重复条件。
- [ ] 保留各处的 `strict` 开关、执行成功和完成状态前置条件。交付字节预算、分页截断、报告和其他门禁各自判定，保留上游证据缺口。
- [ ] 用四种布尔组合 × 严格开关覆盖三处调用。严格模式仅双真通过质量判断，拒绝时核对退出码 3、原版本保留和候选事务回滚。普通模式保留实际证据。取消、运行失败和交付失败不能被改写为质量拒绝。

## 6. D · 索引计划和实际结果

入口见 [IndexPlan](../crates/application/src/index_plan.rs)、[UnitStagingPlan](../crates/application/src/indexing/unit_plan.rs)、[UnitMergePlan](../crates/model/src/unit_merge.rs)、[索引入口](../crates/application/src/indexing.rs) 和 [交付](../crates/application/src/indexing/execution/delivery.rs)。

### D1 · 先确定需要做什么

- [ ] 捕获后由 `IndexPlan` 固定基线、稳定单元身份、原来源和 `Ready / FilesOnly / Removed`。发现完成后再按冻结输入、实际 profile、producer 和归属账本选更新动作。保持普通、自动准备、显式 prepared 和混合入口一致。
- [ ] 收敛基线是否可用的判断。覆盖无基线、其他 checkout、归属版本不符、账本损坏和预期版本冲突，区分合法全量重建与必须拒绝。保留 `UnitMergePlan::new` 对实际交付的独立复核。
- [ ] 将实际读到的 verified commit 作为计划输入。未变化还要满足 manifest 或自动准备的等价输入、profile、producer、归属与更新种类约束。区分显式 `--full`、`--activate` 与配置 `mode=full`。保留定时刷新重新捕获及 `stale` 的设置和清除时机。
- [ ] 从后端能力选择增量。Java、Rust 支持 Delta，Python、JS/TS 维持保守策略。覆盖辅助输入、零输出、删除模块、语言禁用与 world 变化，防止丢失清理动作。
- [ ] 用 `ResumePlan` 表达续跑资格，分请求准入和发现后校验。`--resume` 要求 `--full`，排除 `--activate` 和 mock。实际至少两个 Ready，或单 Ready 且声明可恢复批次能力。已提交任务按请求身份、提交回执与活动版本恢复，跳过重复分析。

| 交付选择，按顺序匹配 | 动作 |
|---|---|
| 满足未变化条件且提交证明一致 | `Unchanged`，核验原图、输入和证据，沿用原 revision |
| 恰有一个 Full/Delta，普通执行或续跑仅一个 Ready | `Stream`，允许普通任务同时有复用单元 |
| 其他合法更新，包括零个执行单元和多 Ready 续跑 | `Archives`，保留删除、纯文件及宿主附加记录 |

### D2 · 再记录实际发生了什么

- [ ] 用 `DeliveryPlan` 表达上表。`UnitOutcome` 分开记录计划动作与实际来源，保留最终模式、替换范围和来源归属。移除 `executed` 先按计划填充、命中检查点再删除的双重含义。

| 实际来源 | 收尾规则 |
|---|---|
| 新执行 Full/Delta，含批次命中后仍执行 Analyze、Delta 重规划为 Full | 按最终头部校验，只在事务提交后向本次执行的 worker 发送 Ack |
| 完整单元检查点命中 | 重新验证身份、头部和归档，退出未使用的 worker，免发 Ack |
| 基线复用 | Java 完成 `Reuse/Reused` 后按健康状态归池，其他后端退出未使用的 worker，免发发布 Ack |
| FilesOnly / Removed | 处理归属与覆盖变化，免启动分析 worker |

- [ ] 共用候选暂存、正文安装、`PublicationFence` 和 `publish_candidate`。提交前完成记录校验和写入等待。基线复核、质量裁决、活动图切换与提交回执保持在同一 SQLite 事务内。复用原图时跳过多余的正文安装。
- [ ] 扩展 `delivery_depends_on_executing_units_and_resume`，覆盖上表交叉组合、重规划、部分恢复及零执行。核对事件、实际模式、Ack 次数和对象。用相同输入的全量图对比增量图的公开事实、归属和覆盖。
- [ ] 在 `--activate` 竞争、检查点损坏、进程被终止、提交后回执写入中断时验证恢复。要求无重复发布、无旧图误切换、无错误确认。mock 只作 Rust 开发回归。

## 7. E · 查询只编译一次

入口见 [预检和执行](../crates/query/src/lib.rs)、[CompiledQuery](../crates/query/src/command.rs)、[pipeline](../crates/query/src/pipeline.rs)、[文本](../crates/query/src/text.rs) 和 [QueryService](../crates/application/src/query_service.rs)。

- [ ] 先加测试计数器，记录 daemon 内每个请求、阶段和批次分支的编译次数。定位 `preflight` 编译后丢弃、`run_query`、`stream_search` 和文本执行再次编译的位置。
- [ ] 由 query 提供返回已检查计划的入口，以及消费计划的普通、已验证源码和流式执行接口。复用现有 `CompiledQuery`，内部字段保持私有。`codeana-model` 不反向依赖 query。
- [ ] 在应用层绑定后生成只供本次执行使用的计划。前台、后台、批次和分页共用路由。移除 `uses_live_text` 忽略命令后重读请求、`text_selection` 重建单阶段请求、业务代码同时接收两份查询参数的路径。原始请求用于接入、幂等摘要、持久化和交付。
- [ ] `pipeline::compile` 改用共享选项加阶段参数，移除每阶段克隆完整请求再清空 `stages` 的做法。按有效参数复用正则和路径匹配器。先校验形状、端点、终止阶段和源行号，再开始读取。保留无输入、共享预算、上游证据和最终记录限制。

| 应用层分支 | 必须覆盖的行为 |
|---|---|
| `FrozenPage` | 只恢复冻结请求和结果。原文件删除或活动图更新后续页仍固定原版本。过期明确失败，零编译、零重新捕获 |
| `WorktreeSource` | `source --path --lines` 仅前台读取指定文件，保留路径、行范围和字节校验 |
| `WorktreeText` | 单查和单阶段文本 pipeline 使用同一捕获。支持无语言配置，可选 revision 守卫。后台排队复用已捕获字节，不长持读租约 |
| `GraphQuery` | 名称、注释、关系、归档文本与按图定位源码固定一次 revision。保持 stale、正文缺失、哈希不符及资源耗尽的证据 |

- [ ] 迁移 [前台](../crates/application/src/foreground_query.rs)、后台 `bind_request`、[分页](../crates/application/src/paging.rs) 和 [独立批次](../crates/application/src/query_batch.rs)。保留 `compare` 及其核验的独立入口。批次只覆盖已支持的 resolve、一跳 calls、call-sites、source，共享版本、截止时间和预算。
- [ ] 验收单查一次、pipeline 外层和每个阶段各一次、批次每支一次，执行和续页不重复编译。对照改造前后记录、顺序、阶段错误位置、截断、cursor、退出码。非法请求在读取前失败，断连能取消在途分支。

## 8. F · Java 工具链复核

[PreparedJava::verify](../crates/application/src/java.rs) 会重读文件并计算哈希。新执行归档在 `archive_unit` 内两次、外层 `stage_units` 再一次，尚无耗时结论。

- [ ] 按任务、单元和阶段记录验证次数与读取量。分别覆盖普通归档、写入检查点、完整恢复、流式交付和未变化路径。
- [ ] 明确必须保留的时点。新归档在保存检查点前验证，所有待发布输入在发布前复核，未变化路径返回前复核。只有相邻检查保护同一动作且漂移测试通过，才合并重复工作。哈希读取安排在阻塞执行路径，禁止跨任务沿用验证结果。
- [ ] 在保存前、保存后至发布前、恢复后和未变化返回前分别替换测试工具链文件。断言 `TOOLCHAIN_INPUT_DRIFT`，漂移内容不得封存或发布，原图保留。稳定输入对照实际验证次数和图摘要，不从调用次数推算耗时收益。

## 9. G · 任务与 worker 分开拆

### G1 · 任务生命周期

- [ ] 以 [TaskRunner](../crates/application/src/task_runner.rs) 的 `submit → register → capture → execute → finish` 为阅读入口。把准入与重复请求、捕获与调度、终态与恢复、daemon 生命周期分成独立职责。复用现有 `TaskContext` 和事件端口，只传各阶段需要的上下文。
- [ ] 统一正常结束、拒绝、取消、超时和已提交中断的终态准备。明确 `prepare_terminal → persist → notify` 的顺序。持久化重试复用原结果，`after_receipt` 在成功落盘后只运行一次。
- [ ] 将 drain、空闲退出、任务观察、读租约和后台 GC 留给生命周期管理。覆盖相同请求重试、同 ID 异参、队列饱和、排队期间输入变化、停机取消、进程重启和事件重放。活动读者不被 GC 提前回收，许可最终归还。

### G2 · worker 通信与进程

- [ ] 拆分 [Worker::analyze_into](../crates/application/src/worker.rs)。用类型化请求携带一次尝试的输入，分别处理发送、Begin 前重规划、记录交付和诊断。只有首次 Delta 在 Begin 前收到 Replan 才可改为 Full 重试一次，换新 attempt，沿用总截止时间。
- [ ] 继续由 [Receiver](../crates/worker-runtime/src/delivery.rs) 校验身份绑定、来源范围、分块、计数和 SHA，再发送 `VerifiedEnd`。保留有界通道、背压取消和 A 的等待规则。拒绝错序、重复 Begin、截断、错误摘要、越界及错误确认。
- [ ] [WorkerService](../crates/application/src/worker_service.rs) 管启动和复用，进程管理代码管退出观察、进程组终止与回收。四个后端共用会话。Java G1 每进程只建一个 isolate，健康任务复用，取消或致命失败更换进程。
- [ ] 验收错误 attempt 或 revision、延迟和丢失 Ack、重复重规划、真实崩溃、停止超时与进程组回收。旧进程组不能再次收到信号，未验收的 worker 不得归池。

## 10. H · 四个语言后端的实现

公共执行器决定何时分析、发布和回收。适配器决定一条调用能证明什么、哪些来源需要重算、哪些缺口必须披露。以下依据源码列出重构点和待验证风险，新增条目均未做运行时复现。

| 后端 | 主流程应能直接读出的步骤 | 决策放在哪里 |
|---|---|---|
| H1 Java | javac 绑定 → 选择目标 → 判定证据 → 写边或未解析现场 | 调用恢复结果和证据模型 |
| H2 Rust | 建立声明目录 → 选文件与 world → HIR 绑定 → 计算替换范围 → 写图 | 来源筛选、绑定结果和增量模型 |
| H3 Python | 按 world 恢复输入 → Pyrefly 求解 → 判定目标 → 输出边、样例和覆盖 | 类型推断结果、目标分类与诊断归因 |
| H4 JS/TS | Go 绑定 → 封存 TSF1 → Rust 验收 → 转换坐标和组图 | Go 判定语义，Rust 校验并投影 |

- [ ] 每个后端独立提交。先用现有 fixture 固定输出，再移出纯判断，最后删除旧分支。共享测试核对公开契约，语言特有的分派、可见性和完整性判断留在本后端。

### H1 Java 调用事实

[JavaCallFacts.call](../lang-java-adaptor/analysis-core/src/main/java/com/anatomist/extract/JavaCallFacts.java#L104) 同时选目标、调整可信度和写边。遇到证据变化时还会[重新解析刚生成的 JSON](../lang-java-adaptor/analysis-core/src/main/java/com/anatomist/extract/JavaCallFacts.java#L318)。沿用 [JavaModeledCallRecovery.Result](../lang-java-adaptor/analysis-core/src/main/java/com/anatomist/extract/JavaModeledCallRecovery.java#L20) 表达选择结果。

- [ ] 先用自建 Java fixture 固定原始边、未解析现场和跳过条件。覆盖 javac 源码、生成声明的 MODEL/PROCESSOR、外部 classpath、构造器、lambda、方法引用、缺失、二义与预算耗尽。
- [ ] 第一步选目标。沿用 `Selected / ExternalSelected / Unavailable / Blocked`，区分无法恢复后仍可检查 javac 绑定和已明确阻断。沿用 `ModeledTypeOps` 等小接口，避免引入第二套解析器。
- [ ] 第二步判证据。按来源、绑定完整性和 `InputEvidence` 的 `PRESENT / ABSENT / INCOMPLETE` 推导 confidence、resolution、生成来源与原因。预算不足保留未解析原因和 partial 证据。
- [ ] 第三步组装输出。统一填充调用双方、位置、接收者和上下文，按原语义产出边、未解析现场或跳过。元数据在内存中组装，输出时只序列化一次，移除对刚生成 JSON 的 `parseTree`。
- [ ] 对照原始事实和落库查询，核对公开 ID、world、坐标、现场序号、边方向、元数据、证据、诊断及稳定摘要。核对 `calls`、`call-sites` 和严格模式，防止推断边升级为已确认边。

### H2 Rust 来源筛选与增量

[collect_comments](../lang-rust-adaptor/src/extract.rs#L573)、[collect_implementations](../lang-rust-adaptor/src/extract.rs#L919) 和 [collect_bindings](../lang-rust-adaptor/src/extract.rs#L1000) 各自判断批次、发布范围、排除项与增量范围。`collect_bindings` 还处理语法分类、HIR 解析、目标归属和缺口。

- [ ] 提取按 `(path, world)` 判断是否处理来源的规则，供上述三处复用。保留建立全局声明目录所需的辅助来源。测试同路径多 world、排除项、只读依赖、syntax 模式和批次命中。
- [ ] 分开节点识别、HIR 绑定、内部或外部目标判定和关系输出。把跳过、内部、外部、未解析表示为互斥结果，保留调用现场、失败查找和 trait 动态派发缺口。检查取消、预算和宏来源的位置保持可见。
- [ ] 对照 [增量模型](../lang-rust-adaptor/src/incremental.rs) 和 [输出准备](../lang-rust-adaptor/src/records.rs)。`analyze_attached` 在绑定前算要处理的来源，`prepare_with_context` 在绑定后算实际替换集。分别记录输入与产物，保留新增依赖和失败查找，证明等价后才复用计算。
- [ ] 在 [Rust worker](../crates/rust-worker/src/main.rs) 核对普通、增量和整批恢复。以同输入全量图为对照，覆盖函数体修改、重导出、接口变化、缺失名称补齐、删除和零输出。检查每个 world 的依赖、图行、注释及覆盖，不遗漏旧来源清理。

### H3 Python 目标分类与覆盖

[analyze_inner](../lang-python-adaptor/src/facade.rs#L386) 同时组织诊断、声明和表达式提取。[missing_internal_target](../lang-python-adaptor/src/records.rs#L88) 与 [edge](../lang-python-adaptor/src/records.rs#L118) 重复计算声明键，[emit_with_context](../lang-python-adaptor/src/records.rs#L239) 在生成边、样例和逐文件覆盖时多次判断目标。

- [ ] 保留 [visit_worlds](../lang-python-adaptor/src/frozen.rs) 的世界隔离。分开 Pyrefly 会话、诊断归因和模块事实提取。`call_targets` 输出已知目标和未知原因，允许 union 同时包含两者，保持去重、顺序、深度和资源计费。
- [ ] 统一模块起点 `0..0` 到声明键的转换。一次区分内部已提取、内部未提取、外部模块或 stub、未知。内部未提取的引用只记缺口，未解析调用保留现场，二者都不能误标成外部目标。
- [ ] 由同一分类结果生成边、每类有限样例与文件覆盖。按文件汇总调用和引用缺口，避免逐文件重扫全量记录。保留错误实际影响的消费者、归因未知时的上下文覆盖及 `source / auxiliary / backend` 区分。
- [ ] 用 [Python worker](../lang-python-adaptor/worker/src/main.rs) 验证单 world 求解与多 world 恢复。覆盖 Any、union、工厂和绑定方法、同名模块、`.pyi`、缺依赖及其恢复。核对目标、原因、候选可信度和 strict 回执。输入变化继续全量重算，命中已封存 world 时跳过该次求解。

### H4 JavaScript 与 TypeScript 的绑定和组图

[Go 的 semanticBuilder.call](../lang-typescript-adaptor/overlay/engine/semantics.go#L420) 同时处理诊断、动态调用、签名选择与唯一实现判断。Rust [Projection::call](../crates/typescript-worker/src/facts/projection.rs#L504) 根据目标字段生成边，[Quality::call](../crates/typescript-worker/src/facts/quality.rs#L39) 根据原因判断覆盖。重构时分别核对边和覆盖，不能用其中一个推断另一个。

- [ ] Go 侧先处理错误与动态表达式，再选签名，最后判定是否有唯一实现。保留 `implementation / declaration / external / unknown`、原选中声明、最终目标与原因。重载选中声明和实际实现可以不同，参数与隐式构造器不能凭名称升级为实现。
- [ ] Rust 侧用经校验的事实生成边和覆盖，逐项列出 `target_kind`、内部目标、外部证据和原因的合法组合。验证 `dynamic_property`、`dynamic_callee_type` 与 `call_type_error`、`unresolved_signature` 的覆盖差异，先固定现有语义，再独立评估是否需要变更。
- [ ] 保留 [TSF1 读取](../crates/typescript-worker/src/facts.rs) 的顺序、条数、长度、EOF、SHA 及来源校验，Rust 继续用冻结字节换算 UTF-16 坐标。核对 [按文件恢复](../lang-typescript-adaptor/overlay/engine/checkpoint.go) 前后的全局声明目录、诊断和图摘要。禁止回读活动源码、运行插件或构建目标项目。
- [ ] 分别用 JS、TS、JS 调 TS、TS 调 JS 验证别名、重载、多实现、`.d.ts`、any、union、JSX 和非 ASCII 坐标。核对 JSX 引用不会增加运行时调用。覆盖共享库取消、通知后 EOF、损坏记录及旧图保留。

### H5 四后端混合验收

先用下表中的现有用例固定各语言的结果，再验证公共执行器。表中列出待核对的断言，执行命令见第 13 节。

| 范围 | 现有回归入口 | 重构前后都要核对 |
|---|---|---|
| Java | [重载与错误实参](../lang-java-adaptor/java-bridge/src/test/java/com/anatomist/core/javac/JavaBindingEvidenceIT.java#L22)、[未解析现场](../lang-java-adaptor/java-bridge/src/test/java/com/anatomist/core/javac/JavaBindingEvidenceIT.java#L337) | 歧义调用不误选重载，未解析现场保留接收者和控制流证据 |
| Rust | [函数体修改](../lang-rust-adaptor/tests/semantic.rs#L496)、[重导出变化](../lang-rust-adaptor/tests/semantic.rs#L529) | 局部修改只重绑受影响的来源，重导出变化能让下游失效 |
| Python | [union 与 Any](../lang-python-adaptor/tests/core.rs#L12)、[落库后核对](../lang-python-adaptor/tests/graph.rs#L83) | 已知目标与未知原因可并存，未提取的内部引用记为覆盖缺口 |
| JS/TS | [跨语言别名与调用证据](../lang-typescript-adaptor/overlay/engine/semantics_test.go#L165) | JS 别名指向 TS 实现，接口与参数保留声明，动态目标保持未知 |
| 混合 | [四后端共同发布](../tests/multilang_analysis_e2e.py#L245)、[中断恢复](../tests/index_checkpoint_e2e.py#L80) | 普通与 prepared 入口事实一致，更新结果与全量一致，恢复不重复发布 |

- [ ] 同一项目同时启用四个后端。逐次只修改一种语言，核对 D 的计划、实际执行、复用、删除和 Ack 对象。以同输入全量重建为对照，核对未改语言的公开 ID、关系、注释和证据，检查同名符号不会跨语言或 world 错连。
- [ ] 分别中断 Java 模块、Rust 来源批次、Python world、JS/TS 文件批次，再执行续跑。核对命中和重算范围、旧图可读性、单次提交及清理。任一后端发生交付失败时整个候选不得发布，允许降级的场景分别验证普通与 strict。
- [ ] 对照 B、C、E 的结果，区分不支持、支持但无命中、已命中但证据不足。对四个后端分别验证适用的查询、分页、取消和资源限制，保留各自的能力差异。

## 11. I · 检查点接口

- [ ] 从 [`IndexService<IndexAdapter>`](../crates/application/src/ports.rs) 的特化方法提取最小能力。用关联句柄或窄接口按需提供打开与身份校验、单元和批次读写、发布标记、提交查询、清理与丢弃。
- [ ] `indexing.rs`、`execution.rs`、`delivery.rs` 移除对具体 `codeana_storage::IndexCheckpoint` 的依赖。[storage](../crates/storage/src/index_checkpoint.rs) 保留文件布局、校验、原子写入、租约、配额和过期回收。应用层决定何时恢复、发布和清理。
- [ ] 用测试替身核对调用次序，再用真实存储覆盖身份不符、归档损坏、写入中断、活跃租约、容量与过期。身份不符返回 `INDEX_CHECKPOINT_MISMATCH`。提交前失败保留可恢复进度，续跑成功待任务回执落盘再清理，普通全量成功只清理同目标和 checkout 的旧检查点。清理失败记录诊断。
- [ ] 给架构门禁增加反例，阻止业务模块再次直接引入具体检查点类型。验证生产适配器和测试替身遵守同一恢复与错误契约。

## 12. J · 文档和门禁

- [ ] [Python 模块说明](../docs/modules/python-worker.md) 的物理 schema 仍为 19，[存储常量](../crates/storage/src/graph_store.rs) 和[现行版本表](../docs/contracts.md#现行版本) 为 20。改为引用版本表，检查其他现行模块说明，保留明确标注的历史数据。
- [ ] 核对 [JS/TS 模块说明](../docs/modules/typescript-worker.md) 中的 `Reuse/Reused`。[worker](../crates/typescript-worker/src/product.rs) 可接收该消息，[宿主](../crates/application/src/indexing/execution.rs) 当前只对 Java 调用 `reuse_java`，其余后端调用 [retire_unused](../crates/application/src/worker.rs) 发送 Cancel 并等待退出。用同输入二次索引检查帧序列，明确区分图事实复用、协议能力和进程复用，按实修正文档。
- [ ] 扩展 [check-docs.py](../scripts/check-docs.py)，用一条过期现行值和一条合法历史记录验证检查范围。随各步骤同步 [架构](../docs/architecture.md)、[索引](../docs/modules/indexing.md)、[查询](../docs/modules/query.md)、[运行时](../docs/modules/runtime.md) 和受影响的模块契约。
- [ ] 文件或边界移动时，同步 [架构检查](../scripts/check-architecture.py)、[边界测试](../tests/architecture_boundary_tests.py)、后端选择、导入、打包与覆盖映射。去掉失效入口和重复实现，保持原有检查强度。

## 13. 验证与完成条件

| 范围 | 定向验证 |
|---|---|
| A、D、F、I | application、model、storage 的相关单测，`tests/index_checkpoint_e2e.py`、`tests/live_index_e2e.py`、`tests/prepared_inputs_e2e.py`、`just test-git-worktree` |
| B、C、E | query、model、application、storage 的相关单测，`tests/cli_contract_e2e.py`、`tests/query_batch_e2e.py`、`tests/rust_graph_e2e.py`，补跨语言和 SQLite 对照 |
| G | application、worker-runtime、graph-io 的相关单测，`just check-architecture`，真实 worker 生命周期及进程回收 |
| F、H1 Java | `just test-java` 优先，再按影响运行 `just test-java-source-audit`、`just test-java-native` 与图产品用例 |
| H2 Rust | `cargo test --locked -p codeana-rust-adaptor -p codeana-rust-worker`，覆盖 [semantic.rs](../lang-rust-adaptor/tests/semantic.rs)，再跑 `just test-rust` |
| H3 Python | 先 Java fixture，再用 `just test-python` 覆盖独立 workspace、[核心语义](../lang-python-adaptor/tests/core.rs)、[图查询](../lang-python-adaptor/tests/graph.rs) 和 CLI |
| H4 JS/TS | `just test-typescript-semantics SOURCE GO_HOME EVIDENCE` 验证 Go，`just test-typescript-core SDK FIXTURE_SDK EVIDENCE` 验证 ABI 与 Rust。用同轮产物跑 `test-typescript-handoff`、`test-typescript-graph`、`test-typescript-product` 和 `test-typescript-faults`，各用独立证据目录 |
| H5 混合项目 | `just test-multilang` 只覆盖 Java、Rust、Python。四后端使用 `just test-typescript-multilang SDK EVIDENCE`，再核对 [检查点用例](../tests/index_checkpoint_e2e.py) 中各后端与混合恢复的回执 |
| J 文档 | `just check-docs`，核对模块链接、协议版本和复用帧记录 |

- [ ] **每步**记录基线、改动路径、用例、预期和实际结果、回执目录。用仓库自建 fixture、隔离 home，沿用已放行的二进制路径。Java 在 `lang-java-adaptor/` 执行 `sdk env`，按影响核对目标 JDK 8、17、25。禁用目标项目构建及注解处理器。
- [ ] **每次合入前**先跑定向用例，再按[实施与验收](../docs/delivery.md#2-验证入口与顺序)执行 `just test-pr BASE EVIDENCE`，核对受影响后端与改动覆盖。综合验收执行 `just test-verify BASE EVIDENCE`。BASE 取实际比较提交，EVIDENCE 使用 `target/` 下的新目录。
- [ ] **中断与回退**。仅中断或超时使用 `just test-resume EVIDENCE`。断言失败保留原回执，修复后换新目录。若重构改变契约、公开结果或提交时序，回退对应步骤，保留前序缺陷回归，禁止用重写预期掩盖差异。
- [ ] **收尾**逐项复核 A–J，确认旧判断和旁路已删除、异常路径仍有测试、文档反映实际范围。验收结果按实写入[当前实现](../docs/current-state.md)及本地产物。标出未执行的后端、分发和性能范围，单测与模拟结果不作为正式放行依据。
