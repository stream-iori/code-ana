# Java 适配器与 worker

调用事实先选择 javac 或建模恢复目标，再按生成来源和输入完整性判定可信度。阻断和预算不足保留未解析现场。边元数据只在输出时序列化。

默认 Native/G1，通过 javac 分析目标 Java 8／17／25。版本见 [公共契约](../contracts.md#现行版本)，验收见 [当前实现](../current-state.md)。

```text
daemon ── worker IPC ──► Rust Java worker（独立进程）
                                      │ C ABI / FFI
                                      ▼
                               GraalVM Java 25 / G1
                                 ├─ 独立 Java 模型 / 框架 / 失效
                                 ├─ GRA1 protobuf Row 归档
                                 └─ compiler batch ──► Java 8／17／25 javac 子进程
```

显式 JVM 后端供开发/诊断，使用同一模型和行交付；无自动 fallback。目标 Java 8／17／25 的桥字节码与 Java 25 共享库分开构建，禁止 JNI、JavaParser/SymbolSolver、注解处理器和业务字节码生成。

C1 当前已接通内部注释模型：主 javac 扫描器记录原始 comment token，按编译器的声明归属表建立 documents，空 Javadoc 也通过 token 身份关联；不按名称或最近声明猜测。原始范围、去标记正文、UTF-16 body_map 和声明语法身份经 v52 帧进入 JavaUnit。核心模型不依赖 javac 类型；最近 callable、lambda/初始化块隔离及声明关联在语言侧完成。只产生 documents/enclosing_callable，依据为 language_rule；不计算相邻语句关系。文件末尾行注释仅对主扫描器最后 token/comment 之后的尾段补充同一 javac 词法扫描，不向主 AST 插入哨兵。

词法扫描先标记可能的注释区域，遇到 Unicode 转义使用整文件范围。没有注释候选时跳过录制器。NoCode 依赖视图省略正文，普通扩展及 Lombok overlay 保留原注释。源码 hash 随注释变化，声明契约忽略普通注释。

JavaCommentEvidence 在模型关闭前将位置与正文映射冻结为原始 UTF-8 范围，交付独立 GRA1 注释/关联行；图库保存注释行并提供公开查询。此前 v51 G1 开发 Native SDK 与 JVM SDK 的 C1/C2 回执按其原产物解释；当前 SDK schema 6 的重建和实际验证见 current-state，不继承旧 SDK 的通过状态。

FFI 整数状态在边界解码为 `RunState`。Java engine request、bundle manifest、baseline 和 graph descriptor 使用明确 DTO；JVM 重定位只修改已知路径字段，外部输入保持原路径。Maven export 直接构造 `JavaInputs`，计时使用 `PhaseTiming`。sealed descriptor 的诊断副本读取当前 `graph_archive` / GRA1 并复制为 `graph.rows`。

Rust `WorkerSession` 持有连接、引擎和运行中的任务。公共 `Session` 处理控制帧，Discover、Analyze、Ack 和 Reuse 各有入口。Analyze 调用原生引擎并校验归档交付，Ack／Reuse 清理本轮状态后再接受下一任务。

调用恢复中的类型比较直接读取源码模型和可选的二进制仓库。它与本次推断共享工作预算，按需请求多态表达式匹配和所属类型的变量绑定。

## 1. 输入与模型

| 路径 | javac v52 的行为 |
|---|---|
| compare 声明 | 目标 JDK 8、17、25 使用各自编译桥。内存源码只调用 `JavacTask.parse()`，禁用处理器，不加载项目 classpath 或 NoCode 签名 |
| 缺类型恢复 | 核对符号表和源码重载候选，冲突保留未决。无关的显式静态导入不影响唯一类型判断。Lombok 链式推断保留 INFERRED 等级 |
| TEST | 同物理模块中按包与顶层声明遮蔽 MAIN，保留同文件其他声明。MAIN 不读 TEST |
| 查询证据 | javac 求值的 static final 标量附带 `constant_type`、`constant_value`。匿名类保留原构造调用，父构造器委托单独附证。未绑定时标明 `bindingResolved=false`、`evidenceComplete=false` |


| 对象 | 边界 |
|---|---|
| 捕获输入 | daemon 冻结源码/资源/依赖、模块/scope、工具链和有效配置；worker 不读活工作区或重新加载 TOML |
| 编译计划 | 物理模块 × MAIN/TEST；MAIN 不读 TEST，TEST 可读本模块 MAIN；标签只改变发布 module 身份 |
| semantic inputs | 可以大于 publication sources；读取依赖源码不能越界发布 |
| javac 模型 | parse/analyze 后独立模型保存声明、类型、绑定、语法和诊断；Tree/Element/TypeMirror 不外泄 |
| 编码归档 | 分文件模型与共享类型字典，校验单帧形状和长度，按上下文释放 |
| 绑定与来源 | 确认绑定、局部证据完整和 javac/model/source 恢复来源分开；possible 不冒充 confirmed |
| 坐标 | 基于同一捕获字节/hash，将 Java UTF-16 映射到公共 UTF-8 位置；生成节点不伪造源码范围 |
| 主版本 | 目标 Java 8、17、25；拒绝混合版本和不支持的模块图 |

Lombok `mode=model` 只补声明 overlay，不执行处理器或合成可运行方法体。Spring/SOFA 消费独立模型和冻结事实视图；静态装配关系是 possible。SOFA 静态 XML 可独立于 Spring，关闭 Spring 不会自动开启它。

## 2. 增量与缓存

```text
捕获输入 + 固定 baseline
 → 比较声明契约 / 绑定 / 失败查找 / 资源依赖
 → 受影响源码提取与 producer 输出
 → baseline - replacement owners + 新事实
 → 资源视图 / 依赖传播稳定
 → 封存 GRA1 → 完整校验与 End → daemon 发布 → PublishAck
```

删除文件、资源或停用 producer 必须清旧归属，包括零输出文件。baseline 是逻辑事实，不等于 javac 类型输入；只有验证过的 NoCode 签名能替代相应依赖源码。

| 缓存 / 复用 | 当前实现 |
|---|---|
| NoCode | 文件/模块签名与独立声明目录；校验无 Code 属性、内容 SHA、版本/依赖/规则身份 |
| 持久管理 | Rust 存储持有目录、锁、256 MiB 共享配额/LRU；任务校验并复制，PublishAck 后提交 |
| 回退 | 缺失/损坏/不完整或声明/外部引用变化时，回退捕获源码；缓存写失败不丢已完成源码结果 |
| 在途 | pin/任务副本不能被淘汰冒充释放；缓存不是目标项目构建产物 |
| 元注解 | AnnotationMetaCache 上下文内复用直接父定义，最多 1,024 项 / 1 MiB；不缓存 AST/截断闭包 |
| javac 进程 | 一个任务内复用，编译上下文逐次释放；跨任务复用健康 host/isolate |
| 并行 | 配置允许 1–8，默认 2。某个槽位结果被接收并完成模型提取后，依赖它的就绪上下文可立刻取得空闲槽位。 |

javac 槽位只执行编译交换。调度线程持有签名目录、声明租约和模型提取职责，验证成功后才释放后继上下文。签名冲突在原槽位用完整源码重试一次。取消或失败时先回收编译进程，再释放仍在使用的输入。资源解析按源码身份遍历声明和类型关系。诊断按槽位记录就绪等待、编译交换和模型提取耗时。

模型回调先交付依赖，再交付后继。独立上下文按槽位完成情况交付，消费者用模块和 scope 标识模型。Classpath 证据按分析计划的任务顺序输出。

Maven `selected=false` 模块只保留输入/依赖身份，不作为独立分析根；所选 MAIN/TEST 按依赖读取必要 MAIN 源码，无关未选模块不能因缺 classpath 阻断任务。索引读取外部 inputs_manifest，不启动 Maven；独立导出命令的外部准备见 [配置](../configuration.md)。

## 3. 行交付与内存

| 边界 | 当前行为 |
|---|---|
| 产物 | GRA1 + typed protobuf Row，analysis request/result 15 |
| worker | 流式读取/校验原归档，直接交付有界 rows；不运行 Fact JSON 转换或事实去重数据库 |
| 发布 | Begin/Chunk 为暂存。完整长度、EOF、SHA 和行数通过校验后发 End，daemon 再校验并发布 |
| 编码 | 固定逻辑列与 NULL/text/int64/bytes，metadata JSON 保留原始文本；减少重复投影/编码与拷贝 |
| RSS | Rust host/原生库同进程计一次，加同时刻所有 javac 子进程；-Xmx 不是 RSS 上限 |
| heap | native 默认 256 MiB，8–2048 MiB 且按 MiB 对齐；javac 默认 128 MiB，8–512 MiB |
| 解码与归档 | 子进程逐帧交付独立模型。Rust 流式校验 GRA1 文件及发送的行 |

## 4. G1 与异步完成通知

```text
worker 进程 A：create isolate（仅一次） → task 1 → task 2 → ...
                   健康结束：复用 isolate
                   取消/致命失败：关闭引擎并退出进程
supervisor：启动 worker 进程 B → 创建新的 isolate
```

本机 Oracle GraalVM G1 共享库不能在同进程创建第二个 isolate，首次 teardown 后也不行。Rust 根据已校验 schema 6 manifest 的 backend.runtime.gc 记录进程级历史；二次创建在进入 Graal 前返回 `G1_ISOLATE_PROCESS_RESTART_REQUIRED`。Serial 可显式构建，生命周期测试按 manifest 区分：G1 的独立 ABI 用例使用独立进程，同 isolate 多任务与线程 attach/detach 仍验证。

isolate 由固定 OS 线程拥有，Tokio 通过有界命令队列操作。任务 start 前注册非阻塞 Unix socket，库复制 CLOEXEC FD；finally 先发布终态，再写 `0x01` 并关闭。Rust 异步等待通知，再读取一次终态。控制帧持久 FrameReader 保存半帧进度，取消优先；取消与退出共用 2 秒期限，超时回收所属进程组。异常/无终态/通知损坏实例不复用。

## 5. 构建、安装与验证

| 入口 | 含义 |
|---|---|
| ./scripts/build-java-native.sh --build-only | 完整 Maven/Java 8／17／25 桥/native 构建，默认 G1；manifest 标记开发构建，不签正式验收 |
| ./scripts/build-java-native.sh | 要求有效 CODEANA_JVM_ACCEPTANCE_RECEIPT 与源码/证据 SHA；不能拿旧版本回执放行 |
| python3 scripts/install-java-native.py | 验证 bundle/worker SHA 与协议，拒绝活跃进程替换；归档旧 SDK，原子安装到 target/lib/java |
| just test-java-native | 构建、安装、manifest、生命周期、当前 GRA1 图回归、真实崩溃 |
| just test-java-native-product EVIDENCE | 当前图门禁，回执 group=graph；不签正式迁移/容量验收 |
| just test-java-release | 开发构建 + release + 包/图/错误 JDK/自带 fixture；保留原路径并恢复开发字节 |

执行文件沿用原 Cargo 路径。`tests/java_release.py --bin-root "$PWD/target/debug" --stage-release` 先检查无活跃进程，归档并原子安装 release 字节，运行后恢复；包与执行路径 SDK/二进制必须逐字节一致。

最新正确性、单轮 iopengw 和未完成验收见 [当前实现](../current-state.md)。过期 raw transport 测试及入口已删除，完整来源覆盖与正式放行仍需新的当前版本证据。

Maven 源码模式通过 worker 的 [Java 分析请求](../contracts.md#现行版本)传入。`CapturedProject` 将外部依赖模式与已捕获的完整模块拓扑分开。必要的未选中模块只为依赖提供 MAIN 签名和源码。主动源码模式使用独立状态。外部依赖解析失败时，参与的上下文带有 `CLASSPATH_UNAVAILABLE`，质量证据跨增量和复用保留。

## 任务内协作与类型边界（2026-10-16）

Java 桥在 JSON 入口构造 AnalysisRequest、ContextOptions、BaselineDescriptor 和 AnalysisResult；紧凑 source/classpath 索引保留按需共享描述，不展开复制所有上下文。AnalysisSession 保留现有入口及资源所有权，按准备、Java 提取、资源提取和封存阶段执行。coverage 只从 diagnostics 汇总，旧空 coverage/context 调用已删除。

JavacRunConfiguration 在分析前冻结运行配置。JavacWorkerPool 持有编译器 lane 和执行器，JavacModelConsumer 解码、校验并消费模型。调用恢复按类型运算、候选、推导和选择拆为任务内协作类。Lombok 的 Builder、声明规则和生成成员共享同一个 Overlay。

既有类名、源码入口、Rust 执行路径和 SDK 路径保留；新增内部类由 Maven 默认源码收集和 Native reachable closure 打包。来源清单为提取类记录 extracted_from，不改写原始上游 commit/SHA。

## JSON / XML 资源边界

Spring XML 在同一冻结资源视图中先建立 Bean 名称与工厂签名目录，再逐文件提取事实。完整 XML 树随文件处理结束释放。扩展的隔离结果和原有诊断语义继续适用。

宿主 JSON 使用 Jackson Core 2.21.5 流式解析/生成；保留显式 `JsonCodec`，不使用自动反射对象映射。输出活动路径防环，跨分支共享对象合法；输出展开上限 256，读取默认深度 512，拒绝非有限数字。canonical 在输出当前对象时排序键，避免递归复制完整排序树。

Spring XML 继续使用 JDK SAX；每文件解析与提取共享 `XmlResourceBudget`，深度 256、每阶段节点 100,000、累计载荷 64 MiB。文本按 UTF-8 字节计费，路径在拼接前保留其组成部分与有界后缀额度；平台更严格的限制继续生效。提取使用显式栈，保留原顺序和路径身份。资源异常穿透扩展、JSON 元数据及签名缓存恢复边界，普通坏 XML 仍按原行为恢复。Native 显式注册 Xerces XMLMessages 资源包；缺包属于致命基础设施失败，不得转成部分语义事实。候选发布仍由完整 worker End、校验和 PublicationFence 控制。

开发构建可显式设置 `CODEANA_BUILD_JAVA_HOME` 与 `CODEANA_JAVA8_HOME`；不设置时仍使用 `.sdkmanrc` 和固定 Java 8 路径，没有自动回退。替代工具链、Serial 和 `--build-only` 均不代表固定 G1 工具链正式验收。

## 执行期限与冻结文件

产品会话使用分析期限及取消检查。Native/JVM 返回 GRA1 描述符或错误，编译器结果按帧验证长度、类型、终态与摘要。源文件从 daemon 的私有只读输入目录建立链接，普通诊断请求仍验证外部源摘要。声明指纹复用类型子图摘要，循环按路径编码。目标编译器堆、并行数和批次超时见 [配置](../configuration.md#java-执行参数)。

javac 收集归因诊断，供模型在错误处保留未解析证据。大量前置错误后的歧义调用也按该调用自身的诊断判定。

## Java 17 工具链与编译桥

构建脚本通过 SDKMAN 候选目录匹配 Java 17，核验 `release` 和可执行的
`bin/java`、`bin/javac`，解析真实路径并合并指向同一安装的别名。
默认忽略 `current`；多个不同安装要求显式设置 `CODEANA_JAVA17_HOME`
（支持 SDKMAN 别名或绝对路径），缺失或错版本直接失败。
Java 8 保留原固定安装默认值，也通过同一选择器验证。

共享 worker 源码分别由匹配的 JDK 构建。JDK 8、17、25 的内嵌桥为 `javac-worker.jar`、`javac-worker17.jar`、`javac-worker25.jar`，字节码分别为 52、61、69。合并包检查桥资源摘要和字节码版本。
GraalVM 构建 JDK 25 保持独立。产品请求冻结 target_java=8/17/25、实际版本、别名、规范化路径及内容摘要，Java 17 和 25 额外覆盖 modules、ct.sym 与全部 jmods。下游按冻结目标选择对应桥。SDK manifest 登记版本到桥文件的映射及文件摘要。doctor 披露工具链选择及失败原因，索引报告的 contexts[].details.toolchain 记录实际版本、路径、别名、桥和工具链摘要。

worker 复用和语义缓存身份包含目标、工具链和桥身份；变化要求重新分析。普通 source 校验当前文件，显式 revision 读历史 blob；Java 的含末字符坐标转换为半开 UTF-8 范围后交付完整声明。验证范围见 current-state。

IPC、请求状态、FFI owner 和完成通知由 [worker-runtime](worker-runtime.md) 提供。Java actor 负责 Native/G1 生命周期及具体 ABI 调用，`engine_request` 定义内部请求和结果描述符。成功描述符通过状态、路径、行数及摘要校验后才交付 GRA1。

Java 插件必须实现 detachedAnalyzers。候选类型推断在作用域内同时保存预期类型和临时结果缓存，离开作用域时恢复外层状态。Lombok Builder 先验证目标、选项和参数，再生成成员并登记到所属类型。

## 大模块与故障回执

编译器桥把当前阶段、文件名和上一完成文件写入任务临时目录。外层同时保留任务、重试轮次、模块、作用域、JDK、退出状态和脱敏 stderr。展示最多 5,000 条诊断，记录总数和省略数。绑定与健康判断读取完整诊断。

超过 8 MiB 的结果按文件记录偏移、长度及 SHA-256。首次完整验证后按需重读，重读继续消耗解码预算。声明、类型和注释身份在消费期间保留。源码、语法树、绑定和注释关联共享 64 MiB、32 文件的估算缓存上限。检查点包含完整结果，重放从归档重新构造分段。

调度按文件数、体积及编译和解码预算限制并发。JDK 8 优先使用已有签名。生成签名失败时，仅对已确认单一顶层声明且包路径吻合的冻结上游源码开放按名查询。当前模块、特殊布局和额外顶层类型继续显式编译。

## 直接调用归属

字段、初始化块及 Lambda 沿 javac 的执行区域记录。原模型末列为闭区间，GRA1 写入端统一转为右开边界，查询端不再补一。两条 Maven 入口均以字节流交给 XML 解析器识别 BOM 和编码声明，覆盖 UTF-8、GBK、UTF-16。
