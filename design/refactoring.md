# 五后端重构方案

**先让测试能证明行为，再消除影响结果的隐式规则，随后切换请求协议、收窄存储权限、拆开索引和语言实现。** 首两批分别改测试与 Maven 输入准备。第一处破坏性切换选 CLI 与 daemon 的任务请求。

基线为 `c2077eb`，2026-12-12。本文是设计提案，现行行为以[架构](../docs/architecture.md)和[公共契约](../docs/contracts.md)为准。允许直接删除旧接口、旧格式和对应的兼容测试。

| 决策 | 具体做法 |
|---|---|
| 保留正确性边界 | CLI → 本机 daemon → 独立 worker。冻结输入、单项目原子发布、固定 revision 查询、分析预算、取消和 G1 生命周期继续成立 |
| 直接切换 | 每项协议改动同时更新生产者、消费者、生成物、打包工具、测试和文档。只维护一种可写可读的现行格式 |
| 控制范围 | 优先改现有模块的调用关系。按实际独立依赖拆 crate，避免每个文件、后端或服务配一套框架 |
| 判断收益 | 修改一条规则时只改它的所有者及对应测试。重点审查跨层读字段、重复判断、相互引用和测试遗漏 |

## 执行决定

CLI 保留高频直达命令，例如 `calls main`。相关操作分组，例如 `search code foo`、`index build`。日常及 Agent 操作用精简文本，测试和显式脚本才使用 `--json`。新协议一次切换，使用空 home 建库。本文的统计和行号对应基线，实施结果见[检查清单](../todo/project-refactoring-plan.md)。

## 1. 证据与优先级

| 观察 | 基线证据 | 改动风险 |
|---|---|---|
| P0 测试比较范围不统一 | [公共图比较](../tests/graph_product_support.py#L18)未包含注释两张表。[Rust](../tests/rust_language_e2e.py#L135) 和 [Python](../tests/python_product_support.py#L68) 各写一份相同的调用查询，Rust 另查来源和分析依赖 | 只跑公共比较无法证明注释等价，直接合并又可能丢失 Rust 特有断言 |
| P0 输入降级依赖文案 | [Maven](../crates/application/src/maven_inputs.rs#L507) 生成错误文本，[准备入口](../crates/application/src/inputs/generation.rs#L340) 按三个字符串条件判断是否允许降级，[finish](../crates/application/src/inputs/generation.rs#L625) 再把失败转为 FilesOnly | 改日志措辞就可能改变控制流 |
| P1 同一命令有两套判断依据 | [TaskRequest](../proto/codeana/v1/task.proto#L39) 有 56 个有效字段，[Request](../crates/model/src/lib.rs#L733) 有 53 个，[QueryRequest](../crates/model/src/commands.rs#L6) 的 34 个字段都在 Request 中。[路由](../crates/application/src/operation_router.rs#L27) 匹配命令，[维护服务](../crates/application/src/maintenance.rs#L10) 又读原始 operation 和 execute | 新选项要跨协议、校验、配置和执行反复同步，预检和实际执行有分叉风险 |
| P1 应用服务可访问整个图库 | [任务](../crates/application/src/task_runner/lifecycle.rs#L5)、[对比](../crates/application/src/compare.rs#L519)、[路由](../crates/application/src/operation_router.rs#L6)、[查询](../crates/application/src/query_service.rs#L6)、[分页](../crates/application/src/paging.rs#L68)、[报告](../crates/application/src/reports.rs#L128)、[维护](../crates/application/src/maintenance.rs#L4) 共 7 个结构体直接保存 Store | 只需要查项目的路由也能写库。测试小规则常要提供完整环境 |
| P1 索引经常改动 | 最近 50 个非合并提交中，[execution.rs](../crates/application/src/indexing/execution.rs) 改过 12 次，[task_runner.rs](../crates/application/src/task_runner.rs) 9 次。[finish_index](../crates/application/src/indexing.rs#L340) 还直接组装报告 | 续跑、资源释放、确认和报告变化集中修改核心路径 |
| P2 后端公共逻辑分散 | 五个真实 worker 已共享 [Session](../crates/worker-runtime/src/session.rs)，但 [Rust](../crates/rust-worker/src/main.rs#L53)、[Python](../lang-python-adaptor/worker/src/main.rs#L186)、[Go](../crates/go-worker/src/main.rs#L116)、[JS/TS](../crates/typescript-worker/src/product.rs#L130)、[Java](../crates/java-worker/src/product.rs#L110) 各写握手和控制分派 | 改一次协议需分别核对五个循环，Java 与一次性进程的退出条件又不同 |
| P2 Java 拆类后仍互相依赖 | [JavaModeledCallRecovery](../lang-java-adaptor/analysis-core/src/main/java/com/anatomist/extract/JavaModeledCallRecovery.java#L14) 构造 Candidates、Inference、Selection 时都传 this。三个类都持有完整 recovery，Selection 还能经它访问 Inference | 改推断缓存、预算或递归边界时难以隔离验证 |

统计口径为两份 Cargo workspace 的 `cargo metadata --locked --offline --no-deps --format-version 1`，只数本仓生产直接依赖。22 个包中，19 个依赖 model，14 个依赖 contracts，application 直接依赖 9 个本仓包。文件频次来自 `git log c2077eb -50 --no-merges --name-only`，按路径计数。Go 接入提交 `a64ef4b` 涉及 68 个文件、8 个 Rust crate。规模和改动频次用于定位，表中的调用关系才是拆分依据。

### 已复现的测试缺口

使用 [compact-schema.sql](../crates/storage/src/compact-schema.sql) 和 [live-index.sql](../crates/storage/src/live-index.sql) 在临时目录创建最小 SQLite 库。写入一条注释和一条关联，每步提交后独立读取两个视图，并调用 `canonical_graph`。三次完整性和外键检查均通过。

| 操作 | comments 行数 | comment_links 行数 | 公共快照与首份比较 |
|---|---:|---:|---|
| 写入初始数据 | 1 | 1 | 基准 |
| 删除关联 | 1 | 0 | 相同 |
| 再删除注释 | 0 | 0 | 相同 |

比较函数只读取 11 组数据，漏掉这两个视图。该实验限定在测试工具，未执行产品索引。重构第一项验收应让后两次比较都报告差异，同时保留现有注释专项测试。

## 2. 目标依赖

```text
CLI / daemon 入口 ── protobuf 映射 ──> 类型化命令 + 交付选项
                                          │
                       ┌──────────────────┼──────────────────┐
                       ▼                  ▼                  ▼
                    索引用例           查询 / 对比          运维用例
                 计划 → 执行 → 发布    固定版本 → 求解     GC / 恢复 / 报告
                       │                  │                  │
                 暂存 / 提交接口       读图 / 分页接口     各用例专属接口
                       ▲                  ▲                  ▲
                       └────────── 存储适配器实现 ────────────┘
                                  单个 Store / SQLite

显式准备 → 冻结清单 → 单元执行器 → 进程监督 → 独立 worker → GRA1 → 暂存
```

| 设计原则 | 落地约束 | 验收方式 |
|---|---|---|
| 单一职责 | 输入提供方解释工具结果，索引控制执行，报告模块构造报告，展示模块编码 | 调整报告字段无需改发布函数 |
| 开闭 | 后端通过已有 BackendSpec 和专属输入模块接入。公共调度只看能力与单元结果 | 新语言的语法、准备失败规则不进入调度循环 |
| 里氏替换 | 同一接口的实现遵循相同失败、顺序和资源语义。仅向支持的后端提供增量、批次与复用操作 | 真实实现和测试替身跑同一组契约用例。不支持的操作在规划时拒绝 |
| 接口隔离 | 读图、续页、报告和维护各取所需能力 | 报告服务无法调用 GC，查询无法提交候选 |
| 依赖倒置 | 用例定义需要的行为，适配器实现，入口装配 | 架构反例测试拒绝业务模块直接引入 Store、SQLite 连接或编译器对象 |
| 最少知识 | 子模块拿到必要数据或单一回调 | Java 三个协作者不再持有完整 recovery，任务服务不再提供 query_store() |

### 2.1 先消除输入准备中的隐式降级

将 [generation.rs](../crates/application/src/inputs/generation.rs#L185) 的 `Result<bool>`、可变 mode、reason 和成功标记合为 `Result<PreparedInputs, PreparationError>`。公共层负责分组、取消、清单封存和原子更新，各后端负责解释自己的产物。JS/TS 继续允许一组入口产生多个单元。

| 工具结果 | 唯一出口 | 必测反例 |
|---|---|---|
| 完整输入 | Semantic，带已验证产物 | 原始文件或摘要漂移，拒绝封存 |
| Java 有效模型且依赖失败证据通过校验 | SourceOnly，保留失败原因和可用源码 | 错轮次、错模块、过期回执不能降级 |
| 策略允许的缺 Maven、缺 POM、普通非零退出 | FilesOnly，附结构化原因与日志 | 只改日志语言或包装错误，不改变结果 |
| 超时、取消、信号终止、非法响应、校验失败 | 返回类型化错误，阻止发布 | 日志即使含有缺 POM 字样也不能吞掉错误 |

将 [maven_inputs.rs](../crates/application/src/maven_inputs.rs) 内的进程与日志、响应与轮次校验、模块与依赖组装分别放进 `maven/process`、`maven/protocol`、`maven/model`。用枚举保存原始 ExitStatus、错误来源和原因。只在 CLI 或日志出口格式化。任务私有准备继续只复用外部 Maven、Cargo 和 Go 清单，允许声明式 Python 与 JS/TS 静态准备。

### 2.2 一次绑定，删除扁平请求

```text
TaskRequest = 公共字段 + oneof 操作
公共字段    = 请求 ID、项目、期限、交付选项
操作        = Index | Compare | Query | ContinuePage | Doctor | Report | Gc | Recover
Index       = 模式、严格性、预期版本、工具链覆盖
Query       = 读取范围 + 查询种类及专属参数
ContinuePage= 游标 + 契约允许调整的页参数
维护模式    = Preview | Execute
```

1. 复用 [TaskCommand](../crates/model/src/commands.rs#L106) 和 [CompiledQuery](../crates/query/src/command.rs#L107)。GC、恢复携带维护模式，报告携带目标与可选基线。路由只分派命令，服务签名删除原始 Request。参数缺失与显式默认值用类型区分。
2. [配置解析](../crates/config/src/resolution.rs#L60) 只收配置覆盖项。[捕获](../crates/config/src/capture.rs#L366) 收捕获目的、范围和期限。由绑定结果确定工作区文本、文件或语义输入，删除从 pipeline 形状再次猜测用途的逻辑。
3. CLI 从操作定义生成帮助和合法参数集，daemon 独立校验不可信输入。直接查询和排队查询使用同一绑定入口。新请求只编译一次，批次各支、pipeline 各阶段分别一次。持久化规范命令与冻结页，续页不重新编译或捕获。
4. 同次切换 protobuf、显式映射、任务幂等摘要、catalog 中的任务与页、CLI 帮助和测试。删除旧 Request、平行字段复制和旧解码器。验证同 ID 同参数复用、改参数拒绝、非法组合在启动 worker 前拒绝。

同步收窄 [model 公共导出](../crates/model/src/lib.rs) 和 [contracts 映射](../crates/contracts/src/mapping.rs)。model 按身份、命令、图事实、读接口、发布结果显式导出。协议映射按任务、worker、图分别组织。领域模块禁止依赖 protobuf 生成类型。先用 Rust 可见性和现有架构检查限制依赖，避免把 19 个调用方一次性迁到新建的公共包。

### 2.3 按用例收窄存储权限

以 [ports.rs](../crates/application/src/ports.rs) 已有 TaskRepository、IndexRepository 和 CheckpointPort 为起点。优先传值或借用具体的窄句柄，确有替换需求再引入 trait。所有句柄共享同一 Store 的读者计数、锁、连接池和租约。

| 当前持有者 | 目标依赖 | 删除的访问 |
|---|---|---|
| OperationRouter | 已解析项目身份 | 为 project_path 持有整个 Store |
| ReportService | 写入报告、按项目读报告 | 字符串对象类别、home、任意对象写入 |
| MaintenanceService | 项目 GC、恢复 | 通用 Request 和无关图读写 |
| PagingService | 冻结页、暂存页和引用保护 | 任意项目和任务读写 |
| QueryService、批量、Compare | 固定 revision 的只读租约，对比另拿核验引用接口 | 直接构造存储上下文、从任务服务取库 |
| TaskService | 任务登记、事件、重放租约和恢复所需能力 | 向其他用例转交 Store，后台清理交给维护服务 |

先把实现放进应用层独立的存储适配模块，仅装配入口与适配器可见具体存储。索引现有 `IndexService<IndexAdapter>` 仍绑定具体实现，逐步让索引任务通过仓储关联类型传递候选和正文句柄。若提取独立装配 crate，由它用本地包装类型实现接口，防止 Rust 依赖成环。

[graph_candidate.rs](../crates/storage/src/graph_candidate.rs) 内分别组织候选暂存、来源与引用校验、增量替换、派生关系。Java WIRES 独立为事务内的派生步骤。事务所有权仍归存储，图、活动目录、输入与回执一起提交。禁止将事务切成跨服务多次提交。

### 2.4 索引按资源所有权拆分

```text
IndexPlan → UnitStagingPlan → DeliveryPlan
                                 ├─ Unchanged → 复核输入 → 返回原版本
                                 └─ Stream / Archive → 暂存 → 校验 → 事务提交
                                                         │          │
                                             提交前失败 ─┘          └─ 已提交回执
                                             保留旧图                 ↓
                                                         按实际结果 Ack → 报告
```

| 所有者 | 保留与迁移 | 必须证明 |
|---|---|---|
| [unit_plan](../crates/application/src/indexing/unit_plan.rs) | 已有计划与 UnitOutcome 继续决定路径及确认资格。把纯判断留在这里 | 全单元恢复、复用、移除、FilesOnly 均不向 worker 发 Ack。批次恢复后实际完成分析的单元仍需确认 |
| [execution](../crates/application/src/indexing/execution.rs#L77) | 只串联准备、交付、提交、善后。将批次暂存、检查点接收与确认移到 checkpoint 模块，将 index_fixture 移到独立 mock 入口 | 取消时先停止生产并等待写入完成。进程未退出前不释放输入。Java 工具链在检查点、提交和未变化分支分别复核 |
| [delivery](../crates/application/src/indexing/execution/delivery.rs) | 单路流与多单元归档复用来源、校验、结果收集。用具名交付结果替换三元组 | 错序、来源漂移、缺失终态或摘要错误都不能提交 |
| [reports](../crates/application/src/reports.rs#L127) | 接收发布结果或失败快照，统一构造摘要、校验版本和 4 MiB 上限。删除 finish_index 内的报告组装 | Ack 或报告失败独立披露，不能回滚已提交事实。失败报告区分未测量与真实零值 |
| [presentation](../crates/application/src/presentation.rs) | 按记录投影、文本、JSON、文件导出分开。复用已有 text 子模块，按最终输出字节计费 | 多字节、页边界、无覆盖导出、断连重放均有独立回归 |

### 2.5 公共协议与五个后端

用 [SourceLanguage::backend](../crates/model/src/analysis_identity.rs#L37) 定义六种来源语言到五个后端的映射，反向支持判断由它推导。保留 [BackendSpec](../crates/application/src/worker.rs#L18) 对生产者、可执行文件和增量能力的声明。将 [worker 启动](../crates/application/src/worker.rs#L264) 中各后端的命令行与 Discover 配置构造移到后端模块，公共启动代码只管理进程、期限和握手。固定后端枚举继续决定预算顺序。

先合并 Rust 和 Python 的首帧读取、协议版本检查、控制帧准入和错误封装。再让 Go、JS/TS 复用相同函数。Java 只复用同义部分，保留专属生命周期。沿用 Session、FrameReader、宿主 [Receiver](../crates/worker-runtime/src/delivery.rs) 和 graph-io，禁止再实现一套状态机。

| 后端 | 应拆出的代码 | 必须独立保留的语义 |
|---|---|---|
| Java | 先把 Recovery 内共享的结果类型和只读模型引用移出。Candidates 只查候选，Inference 做推断，Selection 做选择。嵌套表达式通过具名回调进入求解，删除只转发的方法 | 同一任务共享工作计数、递归保护和临时推断作用域。javac 选择、建模恢复和未知目标保持区别。G1 每进程只创建一次 isolate |
| Rust | [extract.rs](../lang-rust-adaptor/src/extract.rs#L250) 分出批次编解码与归属校验、来源和声明目录、HIR 绑定。让绑定借用目录 | 保留 crate/world 归属、直接依赖与失败查找。恢复后增量图仍须等价于全量图 |
| Python | [records.rs](../lang-python-adaptor/src/records.rs#L241) 的 emit_with_context 按声明、关系、诊断和覆盖拆出写行函数，继续共用已有 Endpoint 分类和位置缓存 | 保留 Pyrefly 独立 Cargo workspace、world 隔离、动态目标未知和预算累计 |
| Go | [engine.go](../lang-go-adaptor/internal/engine/engine.go#L61) 分开冻结输入校验与包类型检查。[projection.rs](../crates/go-worker/src/projection.rs#L34) 的 GOF1 读取和摘要验证独立于坐标和组图 | 离线选包只在显式准备运行。保留 MAIN/TEST、接口派发未知、取消和损坏事实拒绝 |
| JS/TS | [semantics.go](../lang-typescript-adaptor/overlay/engine/semantics.go#L420) 按声明、签名选择、实现判定和外部证据组织。Rust 侧保留 TSF1 校验、坐标与投影 | 选中声明与唯一实现分别验证。JS/TS 共用后端但来源语言独立，保留特殊换行及 Program 续跑 |

## 3. 命名随职责一起改

| 位置与现名 | 建议 | 规则 |
|---|---|---|
| Rust [PlannedUnit.language、language(name)](../crates/application/src/index_plan.rs#L6) | `backend: AnalysisBackend`、`backend_for_language(name)` | 源语言与分析后端分开。函数、变量用 snake_case，类型用 UpperCamelCase |
| Rust [worker::Language](../crates/application/src/worker.rs#L10)、[PreparedInput::language](../crates/application/src/analysis_unit.rs#L85) | `WorkerConfigRef`、`worker_config()` | 名字表达借用的后端启动配置。保留拥有临时目录的 PreparedInput |
| Rust [analyze(a, s, ...)](../crates/go-worker/src/main.rs#L199)、[id](../lang-python-adaptor/src/records.rs#L13) | `analyze(request, inputs, ...)`、`declaration_id` | 跨阶段变量写出含义。资源量加 `_bytes`、`_ms`，时间运算优先用 Duration |
| Java `chargeWork()`、`Result old` | `tryConsumeWorkUnit()`、`cachedResult` | 类名用 UpperCamelCase，方法与局部变量用 lowerCamelCase。区分纯判断与有副作用的尝试 |
| Go [g, e := inputs.Read(...)](../lang-go-adaptor/internal/engine/engine.go#L66) | `graphBytes, err := inputs.Read(...)` | 公开标识符大写开头，私有小写开头，保留 ID、URL、ctx、err 和短接收者 |
| Python [canonical_graph(self, revision)](../tests/graph_product_support.py#L18) | `read_graph_snapshot(home, revision, tables)` 与 `assert_graph_integrity(...)` | 自由函数显式传依赖，读取与断言分开。测试名描述触发条件和预期结果 |
| [覆盖脚本](../tests/coverage_support.py#L47) 用 go 表示 TS 适配器，golang 表示 Go 适配器 | 分开 `backend = typescript / go` 和 `tool = go` | 后端、实现语言、覆盖工具各自命名，避免按工具猜业务归属 |
| [worker.proto](../proto/codeana/v1/worker.proto#L26) 的 fact_ir、[model](../crates/model/src/lib.rs#L60) 的 VERSION、[daemon](../crates/daemon/src/main.rs#L111) 的 fact-ir-v1 | `graph_model_version`、`GRAPH_MODEL_VERSION`，删除历史能力名并按真实能力声明 | 同步 SDK 清单、所有 worker、生成器、脚本与检查器。分别命名图模型、编码、语义、逻辑 schema 和物理 schema |

只改能改善含义的名字。保留局部清晰的循环变量、标准 trait 方法和语言惯用缩写。生成的 protobuf、DDL 从源文件重新生成。Java 迁移来源清单按实际变更更新，固定参考提交不变。

## 4. 测试分层与去重

[产品清单](../tests/product_cases.txt) 有 275 个不同选择器，fast 123、smoke 16、full 143，跨组有 7 个重复归属。[必测场景](../tests/scenarios.toml) 有 85 条，69 个选择器与产品清单重合。前者管运行与隔离，后者管必须证明的行为。[product_plan.py](../tests/product_plan.py#L19) 已按上下文复用证据。以上是清单统计，不能据此推断实际重复运行次数或耗时。

| 层 | 主要验证 | 合并方式 |
|---|---|---|
| 单元 | 纯规则、参数组合、选择计划、类型判断、错误分类 | 同一行为的输入差异用表驱动。Rust 参数表、Java 参数化测试、Go 子测试、Python subTest |
| 契约 | protobuf 映射、会话迁移、GRA1 校验、读取接口 | 固定正反向样例。共享输入与预期，各实现独立执行。保留独立于生产编码器的错误字节样例 |
| 组件 | 临时 SQLite、输入提供方、单 worker 与真实编译器 fixture | 下沉列布局、语法变体、错误路径。每次使用独立状态，复用只读 fixture 构造器 |
| 产品 E2E | CLI → daemon → 真实 worker → 发布 → 查询，五后端混合及 Git 工作树 | 保留跨进程才会暴露的行为。通用操作提取到 support，后端特有断言留在用例里 |
| 故障与分发 | 强杀、取消、OOM、损坏、G1、SDK 混装、实际包 | 保留独立身份、环境和回执。Git worktree 固定单路，其余遵循现有隔离策略。性能单轮单独记录 |

**首批可直接合并的三处**

1. 在 graph_product_support 中共用读库、列选择、排序与调用现场投影。公共逻辑图加入 comments、comment_links 和调用目标外部证据。Rust 追加 rust_source_states、rust_analysis_dependencies。单独保留物理 schema、外键及原始字节断言。只对声明允许的 JSON 列做值比较，保留重复次数、NULL 和空字符串。每次重新索引前先读出对照快照。
2. [注释生命周期](../tests/comment_lifecycle_e2e.py#L13) 和 [归属测试](../tests/comment_ownership_e2e.py#L16) 直接借用 CommentSearch 的方法。抽出 Java 注释 fixture，另将 [Git 工具](../tests/git_worktree_e2e.py#L19) 和 [RustHarness](../tests/rust_language_e2e.py#L95) 移入各自 support。测试模块不再从其他 E2E 测试类借方法。
3. [graph_world_tests](../crates/storage/src/graph_world_tests.rs#L20) 与 [graph_test_support](../crates/storage/src/graph_test_support.rs#L65) 共用 UnitOwnership 构造器。显式传入不同 source、world、归属和初始 header，保留跨单元引用、零输出和删除的独立断言。

**删除用例前，逐条登记原选择器、触发条件、预期结果和替代测试。** 仅当输入语义、可观察结果、执行环境和故障边界相同才合并。不同 JDK、真实 ABI 与 mock、提交前与提交后崩溃分别留证。独立场景 ID 不能被一个循环中的首次失败遮住。

同步更新 scenarios.toml、product_cases.txt、[门禁选路和检查点路径](../tests/local_test_gate.py#L57)、[覆盖映射](../tests/coverage_support.py)、justfile 与打包拷贝清单。保留两份独立清单的交叉校验。对新增模块设置反例测试，确保路径移动后仍选中正确后端且可执行行进入覆盖分母。

门禁代码也按职责拆分。[LocalGate](../tests/local_test_gate.py#L320) 保留阶段顺序。把路径与后端选择提取为纯函数模块，把产物暂存和恢复收进同一上下文管理器，把各工具覆盖率采集与报告解析分开。继续复用现有 product_plan、gate_shards 和 gate_processes。用进程被杀、恢复重试和产物摘要漂移验证原路径文件不会被覆盖丢失。

## 5. 实施与退出条件

每一行可以拆成多个提交。同一协议的读写端在同一批完成切换。命名和测试随所属模块改动，不另做全仓机械替换。

| 顺序 | 交付 | 通过条件 |
|---|---|---|
| 01 | 测试基线与共享 fixture | 保留全部 275 个产品选择器和 85 条场景。针对重复行、丢注释、错 world、外部证据变化分别构造反例，比较器都能检出 |
| 02 | Maven 类型化失败与准备结果 | 先跑 Java fixture。缺工具、普通退出、合法依赖失败、超时、信号和伪造文案分别验证，日志措辞不影响结果 |
| 03 | 破坏性替换任务请求 | 先用 GC、恢复、报告验证命令独立性，再整体切换索引、对比、普通查询、批次与续页。服务不再接收扁平 Request，非法组合、幂等与冻结页测试通过 |
| 04 | 报告、维护、读图、分页、任务接口依次收窄 | 上述 7 个结构体的 Store 字段降至 0。禁止通过 getter、Deref 或通用上下文绕回。SQLite 提交、读者排空、保留与恢复测试通过 |
| 05 | 索引阶段与 worker 控制协议 | 同一输入下全量、支持的增量、复用和续跑逻辑图一致。断点强杀、重规划、失败保旧图、提交后确认失败均独立通过 |
| 06 | 五个后端逐个重构，最后联验 | Java 三个协作者对完整 recovery 的持有从 3 降至 0。其余后端各自通过语义、输入和产品测试，再跑五后端混合事务、实际分发包及必要的 SDK 拒绝测试 |

每批按[仓库验证入口](../docs/delivery.md#2-验证入口与顺序)先做定向回归，再跑 `just test-pr BASE EVIDENCE`。综合验收用 `just test-verify BASE EVIDENCE`。每轮用新证据目录，改动行覆盖沿用受管模块 90% 门槛，Go 按块内语句统计。分发改动另跑实际包，不用开发构建替代。架构与文档检查随移动同步更新。

**破坏性切换时**，停旧 daemon，成套更新 CLI、daemon、worker 和涉及的 SDK。只提升实际变更的协议或存储版本。持久化格式变化时使用空应用 home，重新准备输入、全量建库。旧游标、任务和检查点不迁移，无双读、双写、旧参数别名或自动回退。保留版本不匹配拒绝测试，旧目录不自动删除。
