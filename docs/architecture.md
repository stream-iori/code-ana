# 总体架构

> 当前 worker 25：Discover 使用互斥配置并在解码前拒绝重复变体。此前 worker 24 的产品、Native 与分发回执不代表本次协议验收；当前进度见 [当前实现](current-state.md)。

版本见 [公共契约](contracts.md#现行版本)，本机能力与验收见 [当前实现](current-state.md)。

```text
短生命周期 CLI → loopback gRPC → 用户级常驻 Rust daemon
                       ├─ 短查 / pipeline / 批量 → 固定 revision → 借用只读连接 → 直接回包
                       └─ 捕获输入 → IndexPlan → 独立语言 worker
                                               ├─ Java → GraalVM / javac
                                               ├─ Rust → rust-analyzer
                                               ├─ Python → Pyrefly
                                               └─ JS/TS → typescript-go
                                      ↓ GRA1 行流或封口归档
                                私有候选 → 校验 / 同步落盘 → catalog CAS
                                                              ↓
                                                     新 head → immutable facts.db
```

daemon 以用户应用 home 为实例边界。同一 home 的 CLI 命令共享一个 generation，跨命令保留调度器、任务状态、只读图库连接池和满足复用条件的 Java worker。项目、checkout 和 index target 在进程内隔离。默认空闲 600 秒后退出，设置 `daemon.idle_timeout_seconds = 0` 可关闭空闲退出。空闲退出与新工作登记共用准入判定。见 [运行时生命周期](modules/runtime.md#2-生命周期)和[配置](configuration.md)。

Java 的 C ABI、isolate 和目标 javac 子进程见 [Java worker](modules/java-worker.md)。

## 活跃索引与历史对照

```text
manual / timer --> worktree capture --> candidate --> active head
                                                      |
                                               retired reader lease

explicit Git ref --> named snapshot A --+
                                        +--> semantic diff
explicit Git ref --> named snapshot B --+
```

每个规范化工作区有一个活跃入口。捕获策略随版本保存。普通查询在绑定时选择已发布版本，刷新确认输入变化时报告 `stale`。同一工作区的主动索引和定时刷新按写任务串行，候选构建期间查询可继续读已发布图。命名历史图通过快照引用保留，工作区定时刷新只更新活跃入口。旧图在读者释放后通过持久删除队列回收。冻结页及报告有独立的有效期和容量预算。见 [设计原则](principles.md#已发布证据版本与新鲜度)。

## 1. 模块与真实目录

| 目录 | 职责 | 边界 |
|---|---|---|
| crates/model | 公共身份、查询实体、诊断和版本常量 | 不依赖 SQL/进程；查询 Fact 形状不是持久化格式 |
| crates/contracts、proto/codeana/v1 | gRPC、worker、GRA1 与 Java 控制契约 | .proto、ABI、compiler 协议分别版本化 |
| crates/graph-io | GRA1 文件读写、原字节校验、有界行队列、公共 Encoder/Verifier 与 VerifiedEnd；主机 Record 来源和逐份原归档读取 | 依赖 model/contracts；不解释语言 envelope、SDK 或进程，storage 可依赖；主机来源不进入 worker wire |
| crates/input-io | 只读、FD 锚定、有界的文件系统大小写探测 | 不依赖 model/config/worker、SDK 或编译器 |
| crates/worker-runtime | IPC 帧进度、会话状态、终态回执、FFI owner/通知和累计账本交接 | 依赖 model/contracts/graph-io；不依赖 application/storage、SDK 或编译器 |
| crates/config | resolution 解析校验、discovery 输入发现、capture 源码捕获、execution 执行预算 | TaskConfig 共享公共策略；UnitInput 保存类型化后端输入，worker 不重新读配置 |
| crates/application | 调度、监督、索引、版本和运维编排 | 不解析 AST；不自动执行目标构建 |
| crates/storage | catalog、blob、候选/发布、紧凑图与只读投影 | SQL/整数引用封装在存储层 |
| crates/derived-cache | 有界派生缓存、校验、锁、配额和任务副本 | storage 与 Java worker 共用，不依赖图库 |
| crates/comment-search | 注释分词、关键词 AND 复核与正文到源码位置映射 | 固定词典；只依赖 model，不依赖 storage/query；Java、Rust、Python、JS/TS 生产链路已接入 |
| crates/query | selector、pipeline、有界遍历及显式语言派发策略 | 只消费已发布图，不启动分析器补结果 |
| crates/cli、crates/daemon | CLI / gRPC 装配 | 本机用户级服务，按项目/checkout/target 隔离 |
| lang-rust-adaptor / crates/rust-worker | rust-analyzer HIR 与独立 Rust 语言 worker | schema 2 冻结输入；项目与一层直接依赖，过滤后加载；不主动展开宏或执行构建/过程宏 |
| lang-python-adaptor/worker | 独立 Python worker 与 Pyrefly | 使用冻结源码和包解析配置，独立 Cargo workspace |
| crates/typescript-worker / lang-typescript-adaptor | 独立 JS/TS worker 与固定 typescript-go 共享库 | Go 交付封存语义事实，Rust 核对来源、计算坐标和组图 |
| crates/java-worker | 独立 Rust host、FFI 线程和异步控制 | 一进程一次 G1 isolate 创建 |
| crates/mock-worker | 固定 fixture 回放与协议故障注入 | 显式独立 mock home，无任意源码分析能力 |
| lang-java-adaptor/analysis-core | 独立 Java 模型/提取器/扩展契约 | javac 唯一后端，编译器对象不进入模型 |
| lang-java-adaptor/framework-lombok、framework-spring、framework-sofa | 编译期框架实现与配置资源 | 分别依赖 core；SOFA 保留对 Spring 的依赖，由 java-bridge 统一装配 |
| lang-java-adaptor/java-bridge | 捕获输入、编译器桥、行输出和 Maven metadata 桥 | Java 8 编译器桥独立构建 |
| lang-java-adaptor/native-bridge、jvm-runner | Native C 入口 / 显式 JVM 执行入口 | Java 25 构建环境与目标 Java 8／17／25 分开 |
| tests、scripts | fixture、故障/产品回归、构建/打包 | 开发可显式编译 fixture，不授予产品自动构建权限 |

Rust 接入 DTO 经显式映射进入 `TaskCommand`，索引和查询分别使用 `IndexCommand` / `QueryRequest`。查询消费按能力拆分的读接口并输出 `Record`；未知语言 metadata 仅透传。索引阶段持有 worker/candidate，任务与发布接入窄端口，提交后的报告/确认不改变发布事实。编码与历史兼容见 [公共契约](contracts.md)。

`Engine` 只装配 `TaskService`、`TaskExecution` 和公开入口。状态按服务归属：

| 服务 | 所有权与依赖 |
|---|---|
| TaskService | 任务注册/事件、队列、调度、watcher、取消、截止时间、空闲退出；不持有查询/索引 Engine |
| TaskExecution | 只组合单次操作；把 TaskContext 交给索引，把索引动作交给历史快照 |
| IndexTask / IndexService | 本任务预算、捕获源码、发布屏障与窄索引端口；没有全局任务表或原始 Store |
| WorkerService | 四后端公共启动工厂、配置、内存上限和健康 Java 池；由 RunningUnit 持有启动结果，不依赖任务注册表或图库 |
| HistoryService | 历史快照、diff、冻结页及源码引用；分析快照接收显式索引动作 |
| ReportService | 报告构造/持久化/读取；接收任务资源快照，不查全局任务表 |
| QueryService / DoctorService | 固定 revision 查询路由与就绪投影；不访问任务调度或索引内部状态 |
| MaintenanceService | 显式 GC 与恢复。后台退役、留存清理和孤儿 blob 扫描由 daemon 生命周期调度 |

`TaskContext` 只保存本任务的分析账户、取消/发布控制和绑定任务 ID 的事件入口；不会携带 watcher、队列或其他任务。`IndexRepository` / `IndexBaselineReader` 提供公共基线与候选生命周期；Rust 来源/依赖基线独立为 `RustBaselineReader`。SQLite、候选持久化与 CAS 仍在存储适配器。服务没有通过 `Deref<Engine>` 或整机上下文访问无关状态。


| Rust 数据边界 | 约定 |
|---|---|
| 身份与状态 | 身份 newtype 保留字符串编码；操作、方向、端点、算法、分析世界、任务状态、错误码、分析模式和阶段记录族使用枚举 |
| 请求与协议 | `Request` 用于接入、配置捕获及持久化；领域/protobuf 逐字段映射，不经通用 JSON 中转 |
| 业务结果 | 稳定实体字段使用 struct / enum；索引、缓存、分组及按名称组织的集合使用 Map |
| JSON | 限于传输/持久化编解码、公共展示、原始协议验证和不解释的 producer 扩展；核心业务不得通过 `wire_map` / `Record::wire` 按键读取字段 |

`Fact.id`、所属 world和 expected revision 使用各自身份 newtype。封闭选项通过 `TryFrom` / `FromStr` 拒绝非法值；producer 状态使用 `FactStatus::Other(String)` 保留未来扩展。Rust 声明种类、可见性、关系、解析状态和分析模式使用封闭枚举。Rust/fixture 通过具名行结构构造 GRA1，Java 原始 protobuf 行继续按原契约验证和交付。

配置解析校验、语言输入发现、源码捕获和执行预算分别由 config 内部模块负责，公开 TOML 与入口保持。一次捕获先创建 CaptureReader，再通过 InputReader 解析根配置/prepared/原生清单，后续内容捕获共用其缓存和封存检查；独立诊断使用 LiveInputs，公共端口不解释语言语义。Java bundle/工具链/上下文准备、Maven 发现与输出、Rust HIR 采集分别按阶段拆分。IndexPlan 从冻结输入规划资源参与后端及稳定分析单元；indexing/execution 负责跨语言调度，语言输入模块不启动其他语言。未变基线复用，单个 Full/Delta 单元走记录流，其余走归档合并；各策略通过同一质量门禁、PublicationFence 和发布入口提交。普通/prepared 捕获在 config 内逐实例登记 FrozenUnitView；语言准备只接收该实例的 manifest/blob/观察索引。不同上下文可共享物理根和只读内容，但不共享未声明的控制或依赖；PlannedUnit 保留 Ready/FilesOnly/Removed 和静态预算；revision 持久化 unit_ownership v2，按稳定实例记录完整输入、声明 scope、发布范围、零输出来源及语义身份。旧元数据缺清单或仅有 v1 时增量要求 index --full；清单随同一次 CAS 发布，已有公开 ID/图 schema 不变。启动经过公共 LaunchSpec/supervisor；普通/prepared 已共用逐单元 Full/Delta/Reuse/Removed/FilesOnly 执行及候选合并；Java/Rust 的失效策略保留在自身基线准备，Python 保守全量只影响自身单元。候选/基线 SQL 预算已接入原账本；既有三语言 R5 本机组合及实际包门禁已通过；TS 已接入同一执行器。

语言模型原始 wire arena 继续有界验证；类型图通过节点句柄及 `SingleEdge` / `ManyEdge` 遍历，不展开循环。

`lang-adaptor/` 已删除。Rust 适配器位于 `lang-rust-adaptor`，独立 host 位于 `crates/rust-worker`；能力和限制见 [Rust worker](modules/rust-worker.md)。

## 2. 输入与分析

显式 `index --prepare` 在 CLI 本地通过类型化 provider 准备 Java/Rust/Python/JS/TS 输入，保留各原生工作区回执并原子更新公共清单。Maven/Cargo 准备由显式 CLI 命令执行。Git 分析快照与周期刷新可在 daemon 的任务目录静态准备声明式 Python、JS/TS 输入。捕获阶段验证公共清单及各配置视图，分析单元各持上下文，全部验证后一次 CAS。上下文不可得的入口只保留文件/文本及不可用 coverage；新模式保守全量或相同输入复用。见 [统一输入准备](modules/inputs.md)。

| 阶段 | 实现 |
|---|---|
| 配置 | 用户服务/工具链 + 项目公共策略 + 语言/module/world + 显式 CLI 覆盖；校验后冻结 |
| 捕获 | Git commit 或工作区清单，复制并校验源码/资源/依赖；工作区捕获不是 OS 全目录原子快照 |
| 发现 | plain 显式根；Maven 从外部 inputs_manifest 读取有效模块/依赖。缺有效模型返回 BuildAdvice；依赖失败可使用带证据的源码模式 |
| 分析 | 物理模块 × MAIN/TEST；语义输入可以多于 publication sources；目标 JDK javac parse/analyze |
| 增量 | adapter 决定声明契约/绑定/失败查找/资源依赖失效；Rust 固定基线、检查替换范围 |
| 输出 | 封存 GRA1；worker 流式校验并发送行，daemon 同时写私有候选，End 前不可发布 |

模型分文件读取、上下文释放。声明/类型和元注解缓存有界，不保留 Tree/Element/TypeMirror。资源分析复用快照与查询索引。无需建立完整 Fact JSON、CAF1 或 worker 去重数据库。

NoCode 签名缓存已经接入：公共 derived-cache crate 管理持久目录、锁、内容校验和共享配额/LRU；任务复制经过 SHA 校验的条目，PublishAck 后提交。Java 决定语言签名 key、可复用性和在途 pin。缺失/损坏/不完整签名有界回退捕获源码；NoCode 不含可执行方法体，不证明目标项目已编译。

## 3. 存储与查询

```text
full: 新 private candidate
                 ├─ staging → 逻辑列 / hash / ordinal / 调用点 / WIRES
                 ├─ 整数引用与路径 / 外部目标 / metadata 字典
                 └─ 索引 + FTS + 完整性校验

delta: SQLite backup(兼容 baseline) → 替换归属 → 同样封存校验
                                   │
                    持久化不可变 revision → catalog CAS
                                   │
                     老读者保留旧 revision；新查询固定新 head
```

物理 schema 18，通过 `nodes`、`edges`、`call_sites` 等视图还原逻辑 schema 37。内部整数主键不进入公共输出，FTS 使用真实 `graph_nodes.node_pk`。旧 schema 查询/增量要求 `index --full`，新库成功发布后才切换入口；不原地修改旧库。

graph/catalog 分别版本化。源码 blobs、分页结果、snapshot/diff/report 等仍由 Rust 生命周期和引用保护管理。

`query-batch` 在开始时固定一次 revision，分支共享其元数据和 GC 引用。每个查询或分支独占借用一个只读连接，首次物理打开时校验 schema 和 revision，后续命中直接借用。连接池按 home 隔离、按 revision 匹配，各 revision 共享总容量。发布切换 head 后，已固定旧 revision 的读者可继续读取。空闲连接不阻止 GC。见 [只读图库连接](modules/storage.md#只读图库连接)和[查询耗时诊断](modules/operations.md#查询耗时诊断)。

## 4. 执行与故障

| 边界 | 不变量 |
|---|---|
| 并发 | 每项目一项分析、同目标写入串行；查询使用独立只读上下文；全局有界 worker 与队列 |
| G1 | 健康 worker 多任务复用同一 isolate；teardown 后不能进程内重建，故障恢复启动新进程 |
| 完成通知 | FFI 固定 OS 线程；Tokio 通过非阻塞 socket 异步等待终态，不周期 poll |
| 取消 | 控制帧保存半帧进度；协作取消超时后回收证明归属的 worker 进程组 |
| 预算 | heap、同一时刻进程树 RSS、解码估算、结果/暂存磁盘分别受限 |
| 发布 | 长度/EOF/SHA/End、引用、coverage、门禁和完整性检查通过，先同步对象再提交 catalog |
| 发布后失败 | 断连、ack、报告或清理失败不能撤销已提交 revision |
| 查询 | pipeline/续页固定版本，缺口随阶段传播；历史兼容库读取不依赖当前 JDK |
| source | 普通入口校验当前文件 hash；显式历史入口读捕获 blob，不回退活文件 |

本产品不自动运行 Maven/Gradle/Cargo 编译、注解处理器或业务代码。独立 `codeana-cli java-inputs export` 是用户显式调用的外部准备命令，会启动 Maven 并可能下载依赖；索引只读取已导出的 metadata。

## 5. 验证边界

本机已验证 Java 8／17 fixture、故障和紧凑存储。Java 25 的本机回执见当前实现。Linux、完整语义来源与容量稳定性仍待验证。

现行 [契约](contracts.md)、[模块](README.md)、[验证入口](delivery.md) 与 [当前实现](current-state.md) 分别说明协议、行为、验证要求和已执行证据。

Maven 外部准备借鉴 Anatomist `e8a940557c9365084cdd5318ed2be3d147697113` 的依赖失败回执；仅迁入行为，不改整体上游基线。有效模型与依赖可用性分离，源码降级仍走同一 javac / GRA1 / candidate / CAS 链路。索引不启动 Maven，超时不降级。详见 [配置](configuration.md#maven-依赖失败与源码模式)。

恰好一个单元执行 Full/Delta 时使用有界 GraphStream，记录生成、异步 IPC 和 SQLite 可重叠。其余情况使用封口归档合并路径。队列按批数和估算字节限流，控制读取与数据发送分离；内部 VerifiedEnd 前不允许发布。CPU/文件/SQLite 工作保持在受限 blocking 工作中，不使用无界任务或额外无锁队列。存储和诊断细节见公共契约及 Rust worker 模块。

## 任务与发布职责（2026-10-16）

Engine 只装配任务生命周期和业务服务。TaskRunner 管捕获、执行、join 与终态；Scheduler 管分析/只读/维护三个有界通道及项目许可；PublicationCoordinator 管 blocking 发布的完成等待。存储通过任务共享 PublicationFence 裁决取消与提交，catalog 仍是发布事实的依据。取消后不分离存储线程，任务结束时不存在可继续切换 head 的后台工作。

## Python 进程边界

Python 通过独立 Rust worker 嵌入固定 Pyrefly，构建位于独立 Cargo workspace，以隔离 Unicode 依赖版本。输入先捕获再在私有目录恢复，禁止目标解释器/主机环境补全。Python 单语言复用有界候选行流；多语言逐个验证输出后合并，只有一次 CAS。Java isolate 生命周期保持。详见 [Python worker](modules/python-worker.md)。

adapter v2 可在导出阶段显式读取 pyproject 静态元数据；没有该文件的项目继续使用显式输入。配置本身进入 CONTROL 冻结。诊断来源和影响在持有 Pyrefly 事务时按实际反向依赖取得，随后仅交付自有类型；文件级缺口与未知上下文影响分开，辅助及后端诊断均保留。

查询执行策略由应用层在根操作开始读取，`ResourceBudget` 随读上下文显式传递，存储在字段复制前计费。预算与语义指纹分离；pipeline、diff、文本派生缓存不另领额度。Jackson Core 负责 JSON 编解码，JDK SAX 负责 XML 解析，业务层只维护显式 codec、XML 语义、预算和硬失败传播。

### 分析计费与截止时间的执行边界

Java/Rust/Python worker 共用 model::AnalysisTaskMeter 管理进程内任务账本，worker 仅适配协议。父任务将一个截止时间贯穿排队、host、worker 和发布准入；worker 重试不能重置账本或续期。Python 的 frozen/context、AST/type/QName 提取和输出预留复用 AnalysisContext；默认建库按任务和实例记录用量，共用的合并和写库计入任务宿主用量。显式累计硬限额模式下，prepared 多实例沿语言池静态拆分。

Java主要入口已接入共享任务上下文、局部作用域和累计FFI回执；三语言在Discover前签发grant，BuildContext回传核实水位，未变复用通过Reuse/Reused结束账户。当前严格 worker 25 / Java analysis 14，必填回执及已知/未知水位共用host策略；帧/codec与内部DTO继续实行分配前准入，worker 25 混合/分发门禁按本轮产物验收；正式跨平台和容量/性能范围另列。实际验证范围见当前实现文档，不以单语言回执替代全计划验收。

Java 在 Rust worker 的同一账户上顺序执行：请求携带已经消耗的水位，Java显式上下文穿过捕获、javac模型解码、模型/语法索引、扩展事实集合、语义JSON入口、XML及归档，返回累计回执后由Rust继续处理输出。失败前已接受的消耗保留，崩溃或无可信回执时标Unknown。javac内核自身运算仍由进程树内存、原编译器超时和supervisor截止时间约束，不把自有模型遍历计费冒充其内部每一步的精确计数。

### 分析 IPC 准入

公共 contracts 层统一接管三种 worker 与 host 的业务帧分配/解码准入；adaptor 只传任务账本。小型 Hello 初始化显式 grant 与截止时间，健康 Java worker 每个新任务重新握手；后续 Discover/Analyze 接续同一累计账户。独立有界控制通道保证超限后的取消和失败回执可达，缓冲使用堆内存避免放大异步调用栈。取消排空保留半帧进度并直接丢弃业务字节。Java FFI 转交累计 seed 前预留请求与控制通道开销，FFI 期间 Rust 不并发扣同一个根账户。

Java的两个JSON facade共用Jackson流边界，传输与领域各自保留数值/格式契约。Rust通过serde结构访问为Java将解码的JSON值节点预留，Java在封账前为结果编码预留；不先分配中间JSON树，也不在最终回执生成后继续扣账。签名投影/ASM/声明压缩与JSON/SOFA都接续同一个任务账本；第三方内部存储使用保守预留及进程资源约束，不声称精确计量CPU/RSS。

Lombok与扩展不可变元数据复制前沿用同一账户；内部DTO通过contracts的serde结构准入后再复制/解码。根池按语言及稳定实例ID静态拆分，host保留1/4；失败、取消、超时都不能切换head。Java合并JAR先逐类核对reactor产物，避免重复shade引入旧依赖。本机fixture验收及正式边界见当前实现。

公共 scratch 预算位于 application::resources，缓存目录清单、按账户复用遍历栈，并逐次检查实际文件大小；Java 调用方保留 JAVA_SCRATCH_BUDGET 错误身份。普通/prepared Python 输入共用 python_inputs，保留各入口原有预算错误。三语言注释领域模型、归一化、CommentReader、GRA1 交付、持久化、配置及公开查询已接通；Java 主 javac token 和 v51 脱离模型提供语言侧关联。编译器内部类型只出现在 Java 8 worker 源集，不进入 Java 25 核心模型或 Native ABI。

## 架构依赖门禁

`just check-architecture` 检查 Cargo 传递依赖、Engine/索引/服务状态访问、语言单元编排、Java 编译器源集、Lombok 模块与 Maven 依赖方向，以及生产扩展预算入口。`just test-rust` 自动执行该门禁；违规反例验证检查能拒绝边界回归。行为验收继续验证公开查询、发布和预算；静态检查不代替产品回归。

CLI 交互边界：命令输入契约由应用层组合查询能力字段；OperationRouter 组合查询、历史、维护、就绪与报告服务。类型化 Record/TaskResult 先持久化，再由 presentation/output 编码和计量，CLI 使用有界观察编码及原子不覆盖导出。投影/编码与原发布事务分离；交付失败或 strict 拒绝不能重判分析门禁与提交事实。

公共上下文由 unit、source_languages、modules/worlds、semantic_digest、producer/图能力及类型化后端详情组成；Discover 同时携带稳定实例和显式源码语言，启动和 Java 池重绑定均校验。报告 schema 5 逐实例保存 contexts，JSON/Markdown 共同展示后端与发布语言，删除伪 multi 上下文。普通和 prepared 索引均走公共单元执行器。

公共图交付已迁入 graph-io：各分析后端共用按解码占用计量的队列和同一个行编码器，daemon 共用接收 verifier；contracts 只保留图 DTO 和 wire 准入。归档输入以任务根 FD 为锚逐级 openat，拒绝中间/末端 symlink、父级逃逸和非普通文件，校验失败不删除原文件。worker-runtime 承担 IPC 进度、公共请求状态与 daemon 结果状态、公共终态及 FFI owner/通知/账本交接；Java EngineRequest/EngineAnalysisReceipt 已迁入 Java worker，无旧路径兼容导出。运行设施的实际验证范围见当前实现。

候选及单元基线 SQL 连接由 storage 内任务 scope 管理，使用私有 VFS 和原 host 账户；共享合并使用固定顺序首个 host。应用只提供取消检查及带额外字节的磁盘准入回调。架构门禁递归拒绝候选通过新文件或连接别名绕过 scope；catalog、不可变读者、查询 spool 和文本搜索保留各自边界。详细计量及限制见 [存储](modules/storage.md#任务内-sql-与基线准入)。


TypeScript 后端在 `crates/typescript-worker` 装载独立 Go SDK，Go runtime 只存在于该 worker 进程。共享 Owner 约束 Rust 控制入口，Go 自行管理 goroutine/取消/句柄，library 固定到进程退出；Java 通知保持单 token，Go 的关闭式通知额外要求 EOF。普通 Cargo 构建不调用 Go。CLI 准备入口、公共 capture 和普通/prepared 索引共享同一个 TypeScript worker。

## JS/TS 位置与质量

Go 适配器输出 TSF1 语义事实，Rust 计算坐标与覆盖率、组装图行，再通过公共 graph-io/storage/query。五类能力质量按 Program、诊断和未解析事实单独判定。Rust 统一的位置正反转换、注释校验和高亮按源语言选择换行策略；Java/Rust/Python 与 JS/TS 的 Unicode 分隔符规则独立，位置缓存含策略。任务故障和实际分发的验证记录见当前实现。
