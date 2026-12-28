# 总体架构

应用层负责执行顺序。模型维护严格质量、可见性和单元合并规则。查询模块拥有不可变的编译结果。索引按[实际单元结果](modules/indexing.md)确认发布，任务层按[持久化回执](modules/runtime.md)通知观察者。

> Worker 使用带期限的任务协议。Java、Go 和 TypeScript 需要成套的本地 SDK。对应验证见 [当前实现](current-state.md)。

版本见 [公共契约](contracts.md#现行版本)，本机能力与验收见 [当前实现](current-state.md)。

```text
短生命周期 CLI → loopback gRPC → 用户级常驻 Rust daemon
                       ├─ 短查 / pipeline / 批量 → 固定 revision → 借用只读连接 → 直接回包
                       └─ 捕获输入 → IndexPlan → 独立语言 worker
                                               ├─ Java → GraalVM / javac
                                               ├─ Rust → rust-analyzer
                                               ├─ Go → C ABI → go/parser + go/types
                                               ├─ Python → Pyrefly
                                               └─ JS/TS → typescript-go
                                      ↓ GRA1 行流或封口归档
                                私有暂存 → 项目图读者排空
                                                    ↓
                                      facts.db 事务提交图、活动目录、清单与回执
```

daemon 以用户应用 home 为实例边界。同一 home 的 CLI 命令共享一个 generation，跨命令保留调度器、任务状态、只读图库连接池和满足复用条件的 Java worker。项目、checkout 和 index target 在进程内隔离。默认空闲 600 秒后退出，设置 `daemon.idle_timeout_seconds = 0` 可关闭空闲退出。空闲退出与新工作登记共用准入判定。见 [运行时生命周期](modules/runtime.md#2-生命周期)和[配置](configuration.md)。

Java 的 C ABI、isolate 和目标 javac 子进程见 [Java worker](modules/java-worker.md)。

## 活动索引与分支对比

```text
手动 / 定时 → 冻结输入与分析 → 排空图读者 → 同一 facts.db 提交
两个 Git SHA → 比较文件与声明 → 读取已对齐的活动 revision
                                       └─ 显式核验 → 私有冻结输入 → worker 行证据
```

同一应用 home 内，每个 Git 项目有一份活动图。手动索引和定时刷新按项目串行。活动目录输入变化时标记旧图 `stale`。提交时暂停本项目图读取。若从另一目录执行 `index activate`，全量提交同时登记新的活动目录。Git 对比可从项目内任一 worktree 读取已核对端点的活动图。见 [版本与源码](modules/versioning.md)。

## 运行保障与业务分工

| 决策 | 责任归属 |
|---|---|
| 选择执行单元、增量与发布 | [索引编排](modules/indexing.md) |
| 全局进程配额、会话资源和终态恢复 | [运行时](modules/runtime.md#任务所有权与调度隔离) |
| 原子提交、图库恢复、冻结正文安装 | [存储](modules/storage.md#图库恢复与正文保护) |
| 故障操作建议 | 应用展示层，CLI 和 JSON 使用同一份建议 |

`just check-architecture` 检查以上依赖边界。进程回收时机、提交裁决和资源隔离由单元及产品测试核对。

## 1. 模块与真实目录

| 目录 | 职责 | 边界 |
|---|---|---|
| crates/model | 公共身份、查询实体、诊断和版本常量 | 不依赖 SQL/进程；查询 Fact 形状不是持久化格式 |
| crates/contracts、proto/codeana/v1 | gRPC、worker、GRA1 与 Java 控制契约 | .proto、ABI、compiler 协议分别版本化 |
| crates/graph-io | GRA1 文件读写、原字节校验、有界行队列、公共 Encoder/Verifier 与 VerifiedEnd；主机 Record 来源和逐份原归档读取 | 依赖 model/contracts；不解释语言 envelope、SDK 或进程，storage 可依赖；主机来源不进入 worker wire |
| crates/input-io | 只读、FD 锚定、有界的文件系统大小写探测 | 不依赖 model/config/worker、SDK 或编译器 |
| crates/worker-runtime | IPC 帧、会话状态、终态和 FFI owner/通知 | 依赖 model/contracts/graph-io |
| crates/config | resolution 解析校验、discovery 输入发现、capture 源码捕获、execution 执行预算 | TaskConfig 共享公共策略；UnitInput 保存类型化后端输入，worker 不重新读配置 |
| crates/application | 调度、监督、索引、版本和运维编排 | 不解析 AST；不自动执行目标构建 |
| crates/syntax | 按作用域、种类和名称比较规范化声明 | 仅处理完整的声明集合。解析器留在语言适配器，全部工作区禁止 tree-sitter |
| crates/storage | catalog、blob、候选/发布、紧凑图与只读投影 | SQL/整数引用封装在存储层 |
| crates/derived-cache | 有界派生缓存、校验、锁、配额和任务副本 | storage 与 Java worker 共用，不依赖图库 |
| crates/comment-search | 注释分词、关键词 AND 复核与正文到源码位置映射 | 固定词典；只依赖 model，不依赖 storage/query；Java、Rust、Python、JS/TS 生产链路已接入 |
| crates/query | selector、pipeline、有界遍历及显式语言派发策略 | 只消费已发布图，不启动分析器补结果 |
| crates/cli、crates/daemon | CLI / gRPC 装配 | 本机用户级服务，按项目/checkout/target 隔离 |
| lang-rust-adaptor / crates/rust-worker | rust-analyzer HIR 与独立 Rust 语言 worker | schema 2 冻结输入；项目与一层直接依赖，过滤后加载；不主动展开宏或执行构建/过程宏 |
| lang-python-adaptor/worker | 独立 Python worker 与 Pyrefly | 使用冻结源码和包解析配置，独立 Cargo workspace |
| crates/go-worker / lang-go-adaptor | [Go worker](modules/go-worker.md) 转换坐标、组图与校验，Go 负责类型检查 | 只有显式准备阶段可以运行 go list |
| crates/typescript-worker / lang-typescript-adaptor | 独立 JS/TS worker 与固定 typescript-go 共享库 | Go 交付封存语义事实，Rust 核对来源、计算坐标和组图 |
| crates/java-worker | 独立 Rust host、FFI 线程和异步控制 | 一进程一次 G1 isolate 创建 |
| crates/mock-worker | 固定 fixture 回放与协议故障注入 | 显式独立 mock home，无任意源码分析能力 |
| lang-java-adaptor/analysis-core | 独立 Java 模型/提取器/扩展契约 | javac 唯一后端，编译器对象不进入模型 |
| lang-java-adaptor/framework-lombok、framework-spring、framework-sofa | 编译期框架实现与配置资源 | 分别依赖 core；SOFA 保留对 Spring 的依赖，由 java-bridge 统一装配 |
| lang-java-adaptor/java-bridge | 捕获输入、编译器桥、行输出和 Maven metadata 桥 | Java 8 编译器桥独立构建 |
| lang-java-adaptor/native-bridge、jvm-runner | Native C 入口 / 显式 JVM 执行入口 | Java 25 构建环境与目标 Java 8／17／25 分开 |
| tests、scripts | fixture、故障/产品回归、构建/打包 | 开发可显式编译 fixture，不授予产品自动构建权限 |

Rust 将 `TaskInput` 绑定为 `TaskCommand`。索引使用 `IndexCommand`，查询由 `OperationArgs` 编译为 `CompiledQuery`，续页直接读取冻结结果。报告、维护和诊断各自接收目标、执行模式或构建覆盖项。查询消费按能力拆分的读接口并输出 `Record`；未知语言 metadata 仅透传。索引阶段持有 worker/candidate，任务与发布接入窄端口，提交后的报告/确认不改变发布事实。编码契约见 [公共契约](contracts.md)。

后台调度与执行使用同一个 `TaskCommand`。前台查询单独编排准入、期限与交付，查询服务负责读取已固定的 revision。索引流程通过 `IndexWorktree` 读取活动提交证明和更新过期标记。worker 启动和索引规划共用 [后端能力声明](../crates/application/src/worker/backend.rs)，由它确定可执行文件、生产者、增量和复用策略。Java 可在握手后复用，其他进程随任务退出。JS 和 TS 共用一个后端，发现协议只接受本次选中的非空无重复语言子集。检查点能力仍按当前 worker 的 Discover 回执判断。

`Engine` 只装配 `TaskService`、`TaskExecution` 和公开入口。状态按服务归属：

| 服务 | 所有权与依赖 |
|---|---|
| TaskService | 任务注册/事件、队列、调度、watcher、取消、截止时间、空闲退出；不持有查询/索引 Engine |
| TaskExecution | 只组合单次操作；把 TaskContext 交给索引 |
| IndexTask / IndexService | 本任务预算、捕获源码、发布屏障与窄索引端口；没有全局任务表或原始 Store |
| WorkerService | 五个后端共用启动工厂、配置与内存上限。WorkerService 维护健康 Java 池，RunningUnit 持有启动结果。两者均不依赖任务注册表或图库 |
| PagingService | 冻结查询及源码页，续页复用保存的记录和证据 |
| ReportService | 报告构造/持久化/读取；接收任务资源快照，不查全局任务表 |
| QueryService / DoctorService | 固定 revision 查询路由与就绪投影；不访问任务调度或索引内部状态 |
| MaintenanceService | 显式 GC 与恢复。后台清理过期结果、任务暂存和孤儿正文 |

`TaskContext` 只保存本任务的分析账户、取消/发布控制和绑定任务 ID 的事件入口；不会携带 watcher、队列或其他任务。`IndexRepository` / `IndexBaselineReader` 提供公共基线与暂存和提交生命周期；Rust 来源/依赖基线独立为 `RustBaselineReader`。SQLite 暂存和原地事务由存储适配器负责。服务没有通过 `Deref<Engine>` 或整机上下文访问无关状态。


| Rust 数据边界 | 约定 |
|---|---|
| 身份与状态 | 身份 newtype 保留字符串编码；操作、方向、端点、算法、分析世界、任务状态、错误码、分析模式和阶段记录族使用枚举 |
| 请求与协议 | `TaskInput` 用于接入和持久化，单份 `OperationArgs` 保存操作参数。配置只读 `CaptureOptions`，包括用途、构建覆盖项和时限。protobuf 使用显式映射 |
| 业务结果 | 稳定实体字段使用 struct / enum；索引、缓存、分组及按名称组织的集合使用 Map |
| JSON | 限于传输/持久化编解码、公共展示、原始协议验证和不解释的 producer 扩展；核心业务不得通过 `wire_map` / `Record::wire` 按键读取字段 |

`Fact.id`、所属 world和 expected revision 使用各自身份 newtype。封闭选项通过 `TryFrom` / `FromStr` 拒绝非法值；producer 状态使用 `FactStatus::Other(String)` 保留未来扩展。Rust 声明种类、可见性、关系、解析状态和分析模式使用封闭枚举。Rust/fixture 通过具名行结构构造 GRA1，Java 原始 protobuf 行继续按原契约验证和交付。

`config` 用同一个 CaptureReader 解析配置、准备清单和原生输入。后续捕获共享目录观察和只读内容，并为各单元生成独立的 FrozenUnitView。单元视图限定控制文件、依赖和发布范围。独立诊断使用 LiveInputs。

IndexPlan 从冻结输入规划 Ready、FilesOnly 和 Removed 单元。普通和 prepared 索引用同一个执行器调度 Full、Delta、Reuse、Removed 和 FilesOnly。单个 Full/Delta 单元走记录流，多个单元走归档合并。Java 和 Rust 各自决定失效范围；Python 的保守全量只影响本单元。LaunchSpec 和 supervisor 管理 worker 及其输入目录。

所有策略经同一暂存校验、PublicationFence 和图库事务。图库记录 `unit_ownership` v2，涵盖各分析单元的输入、scope、发布范围、语义身份与零输出来源。

语言模型原始 wire arena 继续有界验证；类型图通过节点句柄及 `SingleEdge` / `ManyEdge` 遍历，不展开循环。

`lang-adaptor/` 已删除。Rust 适配器位于 `lang-rust-adaptor`，独立 host 位于 `crates/rust-worker`；能力和限制见 [Rust worker](modules/rust-worker.md)。

## 2. 输入与分析

显式 `index build --prepare` 在 CLI 本地准备 Java、Rust、Python、JS/TS 和 Go 输入，保留各原生工作区回执并原子更新公共清单。只有显式准备可以调用 Maven、Cargo 或离线 `go list`。周期刷新可在 daemon 的任务目录静态准备声明式 Python、JS/TS 输入。捕获阶段验证公共清单及各配置视图，分析单元各持上下文，通过校验后一次提交。允许降级的入口在上下文不可得时只保留文件、文本及不可用 coverage。见 [统一输入准备](modules/inputs.md) 和 [Go 输入](modules/go-worker.md)。

| 阶段 | 实现 |
|---|---|
| 配置 | 用户服务/工具链 + 项目公共策略 + 语言/module/world + 显式 CLI 覆盖；校验后冻结 |
| 捕获 | 当前 worktree 清单，复制并校验源码、资源和依赖；工作区捕获不是 OS 全目录原子快照 |
| 发现 | plain 显式根；Maven 从外部 inputs_manifest 读取有效模块/依赖。缺有效模型返回 BuildAdvice；依赖失败可使用带证据的源码模式 |
| 分析 | 物理模块 × MAIN/TEST；语义输入可以多于 publication sources；目标 JDK javac parse/analyze |
| 增量 | adapter 决定声明契约/绑定/失败查找/资源依赖失效；Rust 固定基线、检查替换范围 |
| 输出 | 封存 GRA1；worker 流式校验并发送行，daemon 同时写私有候选，End 前不可发布 |

模型分文件读取、上下文释放。声明/类型和元注解缓存有界，不保留 Tree/Element/TypeMirror。资源分析复用快照与查询索引。无需建立完整 Fact JSON、CAF1 或 worker 去重数据库。

NoCode 签名缓存已经接入：公共 derived-cache crate 管理持久目录、锁、内容校验和共享配额/LRU；任务复制经过 SHA 校验的条目，PublishAck 后提交。Java 决定语言签名 key、可复用性和在途 pin。缺失/损坏/不完整签名有界回退捕获源码；NoCode 不含可执行方法体，不证明目标项目已编译。

## 3. 存储与查询

| 阶段 | 存储行为 |
|---|---|
| 分析和暂存 | 暂存新行及引用解析所需的基线投影，保留未变的节点身份和事实序号 |
| 原地事务 | 替换受影响归属，按差集更新派生关系和依赖，校验引用、FTS 与完整性 |
| 提交点 | `facts.db` 提交新 revision、输入、归档引用与任务回执。catalog 保存任务路由、过期观测和留存对象 |
| 重启 | SQLite 先恢复回滚日志，再用图库回执修复未完成任务 |

物理 schema 24 通过逻辑 schema 39 视图提供查询。内部整数主键留在存储层。旧 home 从空目录建库。详见 [存储](modules/storage.md)。

批次和 pipeline 在开始时固定同一 revision。落盘期间提交方排空项目的图读者，淘汰该版本的空闲读连接。新图查询返回 `INDEX_UPDATING`。其他项目查询、默认 `search text`、Git 对比的文件部分和独立冻结页继续服务。

## 4. 执行与故障

| 边界 | 不变量 |
|---|---|
| 并发 | 每项目一项分析、同目标写入串行；查询使用独立只读上下文；全局有界 worker 与队列 |
| G1 | 健康 worker 多任务复用同一 isolate；teardown 后不能进程内重建，故障恢复启动新进程 |
| 完成通知 | FFI 固定 OS 线程；Tokio 通过非阻塞 socket 异步等待终态，不周期 poll |
| 取消 | 控制帧保存半帧进度；协作取消超时后回收证明归属的 worker 进程组 |
| 预算 | heap、同一时刻进程树 RSS、解码估算、结果/暂存磁盘分别受限 |
| 发布 | 长度、EOF、SHA、End、引用、coverage、门禁和完整性检查通过，正文先安装，图和回执在一个 SQLite 事务提交 |
| 发布后失败 | 断连、ack、报告或清理失败不能撤销已提交 revision |
| 查询 | pipeline 固定版本，冻结页复用原记录和缺口 |
| source | 普通入口验证当前文件，显式守卫当前 revision 时可读归档正文 |

本产品不自动运行 Maven/Gradle/Cargo 编译、注解处理器或业务代码。独立 `codeana-export-java-inputs` 是用户显式调用的外部准备命令，会启动 Maven 并可能下载依赖；索引只读取已导出的 metadata。

## 5. 验证边界

本机已验证 Java 8／17 fixture、故障和紧凑存储。Java 25 的本机回执见当前实现。Linux、完整语义来源与容量稳定性仍待验证。

现行 [契约](contracts.md)、[模块](README.md)、[验证入口](delivery.md) 与 [当前实现](current-state.md) 分别说明协议、行为、验证要求和已执行证据。

Maven 外部准备借鉴 Anatomist `e8a940557c9365084cdd5318ed2be3d147697113` 的依赖失败回执；仅迁入行为，不改整体上游基线。有效模型与依赖可用性分离，源码降级仍走同一 javac / GRA1 / 暂存 / SQLite 提交流程。索引不启动 Maven，超时不降级。详见 [配置](configuration.md#maven-依赖失败与源码模式)。

恰好一个单元执行 Full/Delta 时使用有界 GraphStream，记录生成、异步 IPC 和 SQLite 可重叠。其余情况使用封口归档合并路径。队列按批数和估算字节限流，控制读取与数据发送分离；内部 VerifiedEnd 前不允许发布。CPU/文件/SQLite 工作保持在受限 blocking 工作中，不使用无界任务或额外无锁队列。存储和诊断细节见公共契约及 Rust worker 模块。

## 任务与发布职责（2026-10-16）

Engine 只装配任务生命周期和业务服务。TaskRunner 管捕获、执行、join 与终态；Scheduler 管分析/只读/维护三个有界通道及项目许可；PublicationCoordinator 管 blocking 发布的完成等待。存储通过任务共享 PublicationFence 裁决取消与提交，从活动图库同一事务写入的回执确认提交。任务结束前等待存储线程退出。

## Python 进程边界

Python 通过独立 Rust worker 嵌入固定 Pyrefly，构建位于独立 Cargo workspace，以隔离 Unicode 依赖版本。输入先捕获再在私有目录恢复，禁止目标解释器/主机环境补全。Python 单语言复用有界候选行流；多语言逐个验证输出后合并到同一个图库事务。Java isolate 生命周期保持。详见 [Python worker](modules/python-worker.md)。

adapter v2 可在导出阶段显式读取 pyproject 静态元数据；没有该文件的项目继续使用显式输入。配置本身进入 CONTROL 冻结。诊断来源和影响在持有 Pyrefly 事务时按实际反向依赖取得，随后仅交付自有类型；文件级缺口与未知上下文影响分开，辅助及后端诊断均保留。

查询执行策略由应用层在根操作开始读取，`ResourceBudget` 随读上下文显式传递，存储在字段复制前计费。预算与语义指纹分离；pipeline 和文本派生缓存使用同一额度。Jackson Core 负责 JSON 编解码，JDK SAX 负责 XML 解析，业务层只维护显式 codec、XML 语义、预算和硬失败传播。

### 索引执行边界

```text
工作区 → 单次目录枚举与冻结内容 → 语言 worker → 有界图行流
                     ↓                            ↓
                 内容存储 ← 发布门禁 ← 标准 SQLite 私有候选
```

宿主冻结输入并控制期限、进程回收与发布。worker 负责语言分析和归档校验；daemon 负责验证图交付与索引事务。正常索引过程无需在 IPC、SQLite 或 supervisor 上记录累计额度。

## 架构依赖门禁

`just check-architecture` 检查 Cargo 传递依赖、Engine/索引/服务状态访问、语言单元编排、Java 编译器源集、Lombok 模块与 Maven 依赖方向，以及生产扩展预算入口。`just test-rust` 自动执行该门禁；违规反例验证检查能拒绝边界回归。行为验收继续验证公开查询、发布和预算；静态检查不代替产品回归。

CLI 交互边界：命令输入契约由应用层组合查询能力字段；OperationRouter 组合查询、维护、就绪与报告服务。类型化 Record/TaskResult 先持久化，再由 presentation/output 编码和计量，CLI 使用有界观察编码及原子不覆盖导出。投影/编码与原发布事务分离；交付失败或 strict 拒绝不能重判分析门禁与提交事实。

公共上下文包含单元、源码语言、模块/world、语义摘要、producer、图能力和类型化后端详情。Discover 在启动和 Java 池重绑定时校验实例及源码语言。索引报告逐实例保存 contexts，并记录正文归档统计。JSON 和 Markdown 展示后端及发布语言。普通和 prepared 索引共用单元执行器。

各分析后端共用 graph-io 的解码有界队列、行编码器和接收校验器。contracts 定义图 DTO 和 wire 准入。归档输入以任务根 FD 为锚逐级 openat，校验路径、文件类型和摘要。worker-runtime 负责 IPC、请求和结果状态机、失败以及 FFI owner 和完成通知。Java worker 定义 EngineRequest 及原生结果描述符。

storage 的任务作用域管理候选库和单元基线连接，使用 SQLite 标准 VFS。SQL progress handler 检查取消及期限。暂存和更新连接由该作用域持有。见 [存储](modules/storage.md#索引连接与批量写入)。


TypeScript 后端在 `crates/typescript-worker` 装载独立 Go SDK，Go runtime 只存在于该 worker 进程。共享 Owner 约束 Rust 控制入口，Go 自行管理 goroutine/取消/句柄，library 固定到进程退出；Java 通知保持单 token，Go 的关闭式通知额外要求 EOF。普通 Cargo 构建不调用 Go。CLI 准备入口、公共 capture 和普通/prepared 索引共享同一个 TypeScript worker。

## JS/TS 位置与质量

Go 适配器输出 TSF1 语义事实，Rust 计算坐标与覆盖率、组装图行，再通过公共 graph-io/storage/query。五类能力质量按 Program、诊断和未解析事实单独判定。Rust 统一的位置正反转换、注释校验和高亮按源语言选择换行策略；Java/Rust/Python 与 JS/TS 的 Unicode 分隔符规则独立，位置缓存含策略。任务故障和实际分发的验证记录见当前实现。

## 调用点与执行区域

```text
语言前端  ──声明和范围──▶  GRA1  ──来源检查──▶  SQLite
                             │                  │
            CONTAINS ────────┘                  ├─ structure   词法树
            声明类型 / DECLARES ────────────────┼─ dispatch    声明所属类型
            caller ──▶ site ──▶ targets ────────┴─ calls       直接调用
```

前端在解析时确定最近的执行区域，公共层负责核验、索引和查询。每次嵌套只产生一份调用证据。源码查询沿 caller 读取冻结范围，类型派发使用成员关系。详见[公共字段](contracts.md#直接调用归属)。

## 查询交付

命令契约在 CLI 与 daemon 校验输入。单查、文件与内联流水线共享查询编译器，批次先展开共享参数。GraphAccess 在固定版本读取语义或有序身份流。公开声明与调用现场投影在应用层生成，短引用仅用于文本导航。分页按最终编码字节计量，冻结页保存投影选择和引用宽度。任务回放与导出继续使用公开投影版本，详见[查询交付规则](modules/query.md#cli-投影-14)。
