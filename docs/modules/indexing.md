# 索引编排与增量

| 阶段 | 判断依据 |
|---|---|
| 捕获与发现 | `IndexPlan` 固定基线和可用性，`UnitStagingPlan` 读取输入、归属、提交证明与后端能力 |
| 交付 | `DeliveryPlan` 选择未变化、单路流或归档。完整检查点命中跳过分析。取消先停止生产，再等待全部写入退出 |
| 发布 | `CheckpointPort` 隔离持久化。存储事务内复核基线，严格模式要求语义和枚举证据都完整。提交后仅向 `UnitOutcome::Analyzed` 对应的 worker 发送 Ack |

`IndexPlan::ready_units()` 一次选出就绪单元，保留原有顺序。进程准入和逐个启动使用这份清单。移除和仅文件单元保留在发布计划中，不启动进程。显式 mock 占用一个名额。

用户配置 `[limits].max_parallel_units` 默认 1。设为 2 后，归档交付每次最多启动两个需要分析的单元。遇到查询压力时，下一批按单路启动。工作进程仍独立，配额沿用原策略。任一单元失败会取消同批任务，等待两边写入结束后返回首个错误。归档按计划顺序交给同一个候选事务，提交成功后再确认。跨项目的 `max_workers` 和单元内编译设置独立生效。

Java 准备阶段按规范化 JDK 路径复用本任务内的文件摘要。大运行库与其他文件最多两路读取，输入顺序固定。源码按 world 分组后还原清单次序，保留 Maven 作用域、XML 和 Lombok 输入规则。

Java 在保存新单元检查点前、候选提交前或未变化返回前复核工具链。每个校验阶段均在阻塞线程重读文件。未变化和发布阶段对完全相同的路径及摘要集合各复核一次。检查点逐单元复核。诊断事件 `toolchain_verified` 记录单元、阶段和读取字节数。`unit_reused` 记录完成的复用或退出握手，`unit_acknowledged` 记录确认成功的单元和版本。

普通配置和公共输入清单共用逐单元执行器。CLI 可显式 prepare，daemon 冻结每个单元的输入、选择 Full/Delta/Reuse，并统一处理 Removed/FilesOnly；有效降级进入 partial，strict 拒绝。普通索引只有一个 Full/Delta 单元时使用记录流，即使同时有复用单元。续跑只有一个 Ready 单元且支持批次恢复时使用记录流，多个 Ready 单元走归档。两条路径按需读取各单元的语义配置和增量基线；失败不发布半图。详见 [统一输入准备](inputs.md)。

> 对齐 2026-10-15。现行版本与支持范围见 [当前实现](../current-state.md)；以下验收表是需保持的行为约束，未完成能力单独注明。

当前 Discover 响应可为 BuildContext 或结构化 BuildAdvice。Java 支持 plain 显式根，以及有外部 inputs_manifest 的 Maven auto 模块展开；无 metadata 的 auto 明确拒绝。mock 只按已知 fixture 输入 hash 回放。FILES 和工作区文本搜索不进入语言发现。

**daemon 决定任务与发布；adapter 决定语言依赖如何失效。增量正确性以同输入全量结果为对照。**

索引固定基线并按归属暂存变更，在活动库中用一个事务应用。adapter 计算语言失效范围，Rust 核对引用、交付与提交。

索引核心接收 `IndexCommand`。IndexPlan 固定基线和单元身份，`indexing/unit_plan.rs` 依据冻结输入和上次发布的归属选择更新方式。执行器准备 RunningUnit、验证交付、暂存记录，在同一个图库事务应用变更并验证质量。TaskContext 管理事件、截止时间和发布屏障。PublishedIndex 交给报告服务。

Java、Rust 保留各自的增量基线与失效闭包；Python 输入变化只使自己的单元 Full。Java bundle/捕获输入/工具链、Rust frozen inputs、Python 描述符均由对应 RunningUnit 持有。临时目录、会话与候选的生命周期覆盖最终消费者，失败清理等待进程回收。

普通、混合、prepared 入口先生成内部 IndexPlan：参与语言包含删除/零输出模块，普通/prepared 实例均按后端、稳定 ID 排序并保留原实例身份。计划自身的单元数组在分配前接续任务账本，不提前复制实例 ID。公共执行器按准备单元、生成候选、提交与收尾顺序调用阶段函数。最外层持有 RunningUnits 和暂存目录，任一阶段退出都等待清理。Rust/Python 输入模块只构造自身描述符。单个 Full/Delta 单元走流式，其余走归档路径、Java 健康 worker 复用及 Python 保守全量策略保持。

所有路径使用 `publish_candidate` 统一提交。暂存完成后补齐图和诊断引用的正文，安装后进入图库事务。strict 在事务内验证覆盖，失败则回滚。整图复用跳过正文安装，未引用归档由 GC 回收。发布确认在 SQLite 持久提交后执行，确认失败记录 warning。

空闲 worker 用 `waitid(WNOWAIT)` 观察退出，保留 PID 至进程组清理；协议错误先留出有界诊断宽限，再结束进程组并回收，取消沿用两秒协作期限后统一清理。回收后停止监控且不再向旧 PGID 发信号。Darwin 对仅有 zombie leader 的进程组可能返回 EPERM；只在非回收探针确认自有 leader 已退出时继续 wait，活进程权限错误仍报告清理失败。

## 主动索引与定时刷新

`index resume` 适用于同一 checkout 中至少两个待执行的 Ready 分析单元，或一个声明至少两个可恢复批次的分析单元。首次运行可先执行 `index prepare` 生成输入清单。修改入口或 `[scan]` 后重新准备。再次运行同一续跑命令会重新捕获输入并执行 Discover，只对当前未封存的单元执行 Analyze。`unit_checkpoint_saved` 和 `unit_checkpoint_hit` 分别记录写入与复用。

Java 在已有的模块 × `MAIN/TEST` 调度点封存脱离进程的 javac 结果。命中批次恢复声明、诊断及提取所需模型，跳过该次 javac 调用。Spring/SOFA 仍在所有声明可用后统一运行。`batch_checkpoint_saved` 和 `batch_checkpoint_hit` 记录批次进度。完整单元依旧交付 GRA1，并由公共发布路径提交。

| 后端 | 单元内批次 | 恢复时重建 |
|---|---|---|
| Python | 独立 Pyrefly world 的行、诊断和 coverage | 冻结输入与 import 环境，命中 world 跳过求解和投影 |
| Rust | crate/world 内的源码归属，保存注释、绑定、实现关系和查找 | 完整 HIR 和声明目录，命中源码跳过提取 |
| JS/TS | Program 内的发布文件，保存按类型分段的 TSF1 | 完整 Program 和声明目录，命中文件跳过绑定，最后统一输出全局诊断和 TSF1 |

Rust 和 JS/TS 按相对路径确定批次，每批至多 64 个源码归属或文件。单批且有多个成员时均分。

daemon 被强制终止后，可用 `codeana-daemon --home HOME` 在原 home 启动服务，再从同一 checkout 提交 `codeana-cli --home HOME index resume`。提交后的恢复以活动图库中的提交记录为准。任务终态落盘后清理检查点，原任务回执可用 `task watch` 读取。

单元的完整 GRA1、结果头与校验摘要共同落盘到应用 home 的 `index-checkpoints`。恢复核对冻结输入、单元来源、分析身份和基线，重新校验归档后走同一个发布事务。参数或输入变化返回 `INDEX_CHECKPOINT_MISMATCH`。普通 `index build --full` 重建成功后清理同一目标和 checkout 的旧检查点。活跃检查点受租约保护，home 留存上限为 2 GiB，超过 24 小时的非活动检查点由维护路径清理。

前台 `index` 等本次任务终态。收到 `published` 或 `unchanged` 时，用回执的 `revision` 和 `manifest` 确认本次处理的图。显式后台索引通过现有任务终态获取同一回执。若定时任务已经捕获输入，排队的主动任务在取得同一工作区的刷新许可后重新捕获。

定时刷新只面向已有活动索引的工作区，失败时保留已发布版本。捕获阶段发现变化后按当时的版本登记 `stale`，提交新图或验证相同输入后更新元数据。主动索引和定时刷新共用提交点与恢复逻辑。输入捕获完成后的编辑由后续查询的文件核对或下一轮索引处理。见 [设计原则](../principles.md#已发布证据版本与新鲜度)。

## 1. 端口与状态

| 端口 | 输入 | 输出 |
|---|---|---|
| ConfigResolver | project root、用户配置 generation、项目 TOML、显式 CLI overrides | 经校验的配置请求与字段来源；发现实际环境后冻结 EffectiveConfig |
| InputCapture | project、Git/WORKTREE、扫描策略、已有构建产物 | 冻结输入清单与私有路径 |
| Adapter.discover | 捕获的项目文件、配置 | BuildContext、world、所需依赖和资源 |
| BuildAdviceService | adapter 披露的缺失产物与构建上下文 | 给 Agent/人类的执行建议；不启动目标项目编译、不自动重新索引 |
| BaselineReader.export | revision/profile、所需范围 | 足够本轮分析的 BaselineFacts |
| Adapter.analyze | 输入、基线、计划、任务期限 | 完整 full/delta，或 ReplanNeeded |
| CandidateValidator | 输入身份、结果、基线 | 完整性、引用、coverage 与门禁结论 |
| IndexRepository.install_blobs | 捕获副本和取消检查 | 已同步内容的摘要与 pin |
| Publisher.commit | 已验证的暂存数据、内容安装证明、expected revision | committed revision 或 conflict |

```text
PREPARING -> CAPTURING -> PLANNING -> ANALYZING -> RECEIVING
                            ^            |           |
                            +-- REPLAN --+           v
                                               VALIDATING
                                                    |
                                               COMMITTING
                                                    |
                                               PUBLISHED

提交前任意失败/取消 -> 不发布；释放构建引用，候选等待清理
提交后报告/清理失败 -> revision 保留；后处理状态独立
```

## 2. 输入冻结

| 输入 | 捕获要求 |
|---|---|
| 源码、XML、配置、生成源码 | 清单列出包含/排除规则、相对路径、字节 hash、scope/world；分析读取捕获副本 |
| EffectiveConfig | 多语言/module/world 有效值、字段来源、配置版本及语义/捕获摘要；不以整个 TOML hash 代替语义指纹 |
| 依赖 JAR / metadata | 内容摘要与可用状态；分析用不可变副本或已验证的不可变内容对象 |
| JDK / Rust toolchain | 版本、位置身份和实际分析所需产物指纹；执行期间不可变约束可验证 |
| BuildContext | 从已有输入解析模块图、源码根、classpath/crate graph、target/features/cfg；缺信息返回 BuildAdvice，不代执行编译 |
| adapter / plugins | producer、版本、规则、启停和配置进入 profile |

Git commit 可提供树身份；WORKTREE 捕获声明为一次文件清单与字节的冻结集合，不声称 OS 全目录原子快照。捕获期间发现清单/字节变化则重试或失败；严格时点一致的需求另用只读 checkout。捕获后编辑工作区不影响本次分析。

discover 可提出补充输入需求，但必须先由 daemon 捕获并最终封存 manifest 再分析；分析中发现新输入则重新规划，不能悄悄读活工作区。Agent/人类外部编译产生的文件在新请求中先核验并封存再分析；产品不启动目标项目构建。

PREPARING 固定项目配置字节及用户配置 generation。发现构建图后，PLANNING 冻结 EffectiveConfig 和各语言分析请求。各 worker 取得自身分析配置、world 和任务期限。见 [配置](../configuration.md)。

发现阶段无法取得完整 classpath/生成产物时，返回 BuildAdvice；能分析的部分按覆盖与门禁处理。产品不运行 Maven/Gradle/Cargo 编译、构建脚本或过程宏。外部准备后必须新建任务，重新核验源码、产物和工具链身份；不能将上次未完成分析就地改成已发布结果。

### javac 分析范围与发布范围

编译计划按物理模块 × MAIN/TEST 建立依赖图；SOURCE 标签不改写 Maven 依赖方向。MAIN 不读 TEST，TEST 可读本模块 MAIN，GENERATED 按冻结构建上下文归属。不支持的混合目标版本/JPMS 图及依赖环明确拒绝。发现排除工具缓存和私有分析目录，避免把副本当模块。

```text
封存的语义输入（可大于改动集合）
    -> javac 上下文 -> 独立 Java 模型 -> 提取 publication sources
    -> 资源/producer 分析 -> 完整 replacement owners -> delta
```

小 delta 不保证小编译上下文。未变事实是项目逻辑视图的一部分，但 BaselineFacts 本身不能作为 javac 的类型输入；当前以完整源码或验证后的 NoCode 模块签名提供类型输入；不完整签名有界回退捕获源码。必需输入被排除/缺失时明确披露或重规划，不偷偷读取活工作区。

可选签名缓存须保留源码身份、SOURCE 注解和独立声明目录；NoCode 只供索引，不可执行、不证明构建成功。键包含源码、依赖内容及顺序、目标 JDK、编译器桥/模型版本、Lombok 规则/配置。缺签名、冲突或完整性不成立时有界退回封存源码；最终仍须通过 full/delta 等价验收。

## 3. 失效与传播

```text
比较 input manifest / profile
          |
    变更、新增、删除、环境变化
          |
    adapter 计算初始 owner 集
          |
    分析受影响文件并比较声明契约
          |
    成功绑定依赖 + 失败查找桶 + 类型/导入/资源依赖
          |
    扩大受影响集，直到固定点或预算上限
          |
    (baseline - 被替换 owners) + 新事实
          |
    重新绑定与框架资源分析 -> 冻结 delta
```

| 变化 | 处理要求 |
|---|---|
| 方法体修改 | 重算当前 owner 的调用、引用、局部来源；声明契约不变可减少消费者重算 |
| 新增/删除/修改公开声明 | 传播到成功绑定消费者及可能受影响的未解析名称查找 |
| 导入、模块、classpath 顺序 | 可能改变同名解析；不能只比较已绑定 symbol |
| 父类型/接口/Bean 声明变化 | 更新层级、派发依据、Bean 与资源依赖闭包 |
| 删除资源或关闭 producer | 显式替换为空，清除旧关系、依赖、诊断和 coverage |
| 解析/扩展失败 | 丢弃本轮部分输出，清旧 owner；写不完整 coverage，由门禁决定是否发布 |
| toolchain/adapter/规则变化 | 根据能力声明决定失效范围；无法证明局部安全就全量 |
| 仅一种语言的语义配置变化 | 按模块/world 失效；有证明的其他语言事实可复用，新的项目 revision 仍统一原子发布 |
| 语言禁用、模块/world 删除 | 活动库事务清除相应 owners 并更新 coverage |
| 仅报告、输出、GC 配置变化 | 更新相应策略，不单独触发语义事实重建 |

daemon 不自行实现 Java 名称求解或 Rust 宏失效。adapter 负责解释依赖种类并返回闭包；daemon 检查它声明的输入、范围和基线是否自洽。

## 4. 基线不足和发布竞争

| 情况 | 做法 |
|---|---|
| 新 worker，无任务内模型 | 从固定 revision 导出声明/符号/Bean、依赖/查找摘要及必要未变逻辑记录；不导出已移除的 raw type/binding/syntax 表 |
| 不知道最小基线 | 使用已实现的基线摘要与必要逻辑记录，缩减范围须先验证全量/增量等价 |
| 分析发现额外需求 | 返回 ReplanNeeded；当前 attempt 不交付可发布 delta；扩范围重跑 |
| 反复扩展或 delta 太大 | 按执行路径的重规划边界改跑全量；任务失败时保留旧版 |
| 基线不兼容 / 无输入证据 | profile 不符合复用条件时全量重建。物理格式不兼容时在空 home 重建 |
| 发布时 active revision 已变 | CAS 冲突；重新取得基线重新分析，不自动把旧 delta 套到新版 |
| worker 会话结果未提交 | 不可作为下一次基线；丢弃或保持隔离直到 PublishAck |

## 5. 发布前校验和验收

| 校验 | 失败处理 |
|---|---|
| begin/end、段计数和摘要完整 | 接收失败，旧版本不变 |
| 输入、profile、baseline 与请求一致 | 拒绝身份漂移 |
| 每条事实有合法 owner；替换范围覆盖新事实 | 拒绝遗漏与越界替换 |
| 合并后引用可解释，重复身份无冲突 | 合法 unresolved 保留，不静默删除悬挂事实 |
| diagnostics/coverage 包含失败和零事实 owner | 缺披露拒绝；已披露缺口按健康策略评估 |
| 同输入 full/delta 规范化一致 | 验收失败；不以行数近似代替内容比较 |

规范化比较保留重复调用、诊断总数、coverage 和 provenance 的语义内容，只排除 task ID、耗时、数据库行号等非语义字段。测试必须覆盖删除、重命名、未解析转已解析、插件停用、资源依赖、OOM、中断和发布冲突。

## 当前交付与存储边界

Java 封存 GRA1/protobuf 行。Begin/Chunk 只写私有暂存，EOF、SHA 与 End 全部成立才可开始图库提交。Rust 解析引用、hash、序号与调用点，写入[现行图库](../contracts.md#现行版本)。

增量沿用基线的整数主键和稳定公开序号，直接合并到活动图库。全量索引在同一文件的事务中替换事实。旧物理格式使用空 home 建库。

Maven manifest schema 5 按模块与作用域记录完整、部分、不可用或主动关闭的依赖状态。自动源码降级仍通过候选完整性检查；模块级 coverage 参与严格门禁，失败保留旧 head。模式改变使 Java 语义身份变化并全量重建，恢复后补齐关系、再次失效时清旧绑定；无变更不自动运行 Maven。详见 [配置](../configuration.md#maven-依赖失败与源码模式)。

## Python 与混合语言

Python 只读取显式清单并验证全部来源哈希。相同单元 profile/语义输入可复用，变化后该单元全量重算，不强制其他语言 Full。所有执行单元的 End/归档通过校验后才允许发布；Python 不写 Rust 增量元数据。源码和预算见 [Python worker](python-worker.md)。

公共执行器将明确的逐单元意图通过 StageInput::Units 交给混合暂存。Reuse 先取得可信 Reused 回执，不交付新行；Java 可继续健康池，其他后端封存账户后退出。存储核对单元身份、profile、语义输入及绑定发布身份，保留该单元的观察和字典归属。准备 generation 与根配置展示字节只按既有例外比较；项目汇总 profile 改变不自动使所有单元 Full。所有单元完整替换时更新同一活动库。

worker 终态由所属 RunningUnit 处理。执行单元提交后分别 Ack，Reuse 单元不重复确认；只有账户和 scratch 已解除、进程健康的 Java 单元可入池。任何确认失败都保留已发布 revision，并继续处理其余单元。

普通与 prepared 索引均按后端和稳定 ID 启动 Ready 单元。每个 RunningUnit 持有会话、输入守卫、manifest 和冻结单元视图。最后一个持有者释放共享临时目录。

PlannedUnit 明确 Ready/FilesOnly/Removed。FilesOnly 和从基线归属清单发现的 Removed 均保留静态后端/实例份额，主机封存零 worker 用量，不能重领或借给 Ready；进程内存只按 Ready 数量分片。普通单元和 prepared 一样使用稳定实例 ID。全部单元禁用/删除时发布空语义及当前 FILES，不启动 Java 兜底；无基线且未启用语言仍报 NO_ENABLED_LANGUAGE。

每个新 revision 持久化 unit_ownership v2。Ready 记录发布语言、模块/world/scope、语义/输入身份、完整输入及各自辅助角色和完整非辅助发布来源，包括零输出；FilesOnly 没有语义发布来源。辅助依赖不取得发布 world。清单与图经同一图库事务提交；删除依据取自旧清单。缺清单或仅有 v1 的旧基线需要 index build --full，失败保留当前图。公共执行器处理任意单元 Full/Delta/Reuse 及 Removed/FilesOnly。真实五模式 fixture 与 Full 对照一致。

计划记录实际参与的后端和各单元策略。Removed、FilesOnly 由主机处理，无需启动 worker。

Java 输入准备统一经 prepare_java_unit 进入受限 blocking 工作，使用 daemon 冻结的用户配置及 home；单语言、混合、prepared 共享入口。prepared 输入工厂按已规划语言委派现有 Java/Rust/Python 准备器，保留各语言 scratch 与 Python 入口校验策略。

运行结束和失败清理增加显式异步回收：普通/混合/prepared 执行的输入 guard 保留在 fallible 执行体之外，结束后等待所属 worker 进程退出，再释放输入。Hello/Discover 启动校验失败、Java warm rediscover 失败、Rust 基线准备失败也等待回收；已确认且符合条件的 Java worker 继续进入健康池。清理 warning 独立于原执行错误和已提交 revision。

`IndexTask` 持有本任务状态、IndexService、WorkerService 和 ReportService。健康 Java 池与 60 秒回收由 WorkerService 拥有。提交后等待 worker 确认、报告与任务终态，提交后继续交付任务与报告。

普通、混合及 prepared 的语言输入均使用 config 的单元视图，Analyze/Discover 共用同一单元 manifest。worker 请求绑定逐单元 semantic_profile，候选绑定项目汇总 profile；交付策略 6 纳入两者身份，旧策略先重分析。Java 的增量 descriptor.files 只列可发布源码/资源，避免把控制文件和只读依赖误报成删除 owner；绑定节点、上下文及失效查询仍来自全部声明输入。


## worker 输入租约与回收

所有现行启动入口使用 LaunchSpec 携带冻结入口和 InputLease；Java/Rust 的 prepared scratch、Python 共享 scratch 改为共享拥有，租约同时固定捕获内容的 spool。进程在 Hello/Discover 前取得租约，初始化失败、执行 future 被丢弃也不会先删除输入。

application/supervisor 的 Process 统一保有 child 与租约。显式关闭和 Drop 都先终止所属进程组；独立回收线程保有待回收 child，按有界 OS 快照确认组内无非僵尸成员后才 try_wait 回收 leader、释放租约。leader 未回收前不复用其数值 PGID。任务 runtime 关闭不销毁回收登记。显式停止最多等待两秒；失败/超时独立报告并保留输入，后台继续回收。未确认记录达到 1024 时拒绝新增启动；该阈值不是业务预算的可借额度。

核实 Acked 的 attempt/revision 或 Reused 的 attempt/baseline 后，解除健康 worker 的任务租约。错误回执保留输入，直到 supervisor 确认进程退出。见 [索引连接与批量写入](storage.md#索引连接与批量写入)。

捕获后固定当前 revision。规划和分析需要查询基线时借用只读连接，暂存完成后释放。写入前关闭本项目的图查询准入，排空读者并重查基线。

每个 worker 的 Receiver 在 Begin 时核对 replacement producer 与当前/历史完整输入的精确 world/path，在 Chunk 时核对当前实例冻结来源、模块/scope 和允许语言，失败后不能生成 VerifiedEnd。历史辅助输入只授权删除旧 owner，不授权发布新语义。fixture 允许其显式测试语言标签，仍须遵守来源/world 范围。公共字典和 metadata 的单元归属由图库保存，混合暂存进一步检查发布范围；读辅助输入不能借用发布权限。

Java 的未变判定比较该单元历史 inputs，避免将全项目 FILES 与单元视图直接比较。增量基线的文件、节点、上下文和类型关系仅取该单元声明输入（含辅助绑定）；变更闭包按 path/world 计算，反向依赖只回到该单元输入，交给 Java 的删除 owner 清单进一步只保留该单元可发布源码/资源；显式 fixture 使用独立测试输入。Python 的汇总 coverage 模块还包括冻结输入描述符中的原生上下文模块，与具体源文件的模块归属分别校验。

进入 staging 的每行携带主机确认的来源。多单元结果逐份读取原归档，每次打开一份文件并核对 count、SHA 和 EOF。任务租约保留文件直至消费完成。交付策略进入项目和单元 profile，单元 profile 也包含注释规则身份。存储用 BuildContext 模块复核 coverage。

启动路径为 RunningUnit → WorkerService::launch → LaunchSpec/supervisor。WorkerService 负责 Java 池身份和基线匹配。mock 需要显式 Fixture 输入。验证发布确认或复用回执后，健康 worker 可归池，单元随即进入 Released。

`unit_update` 记录规划意图。`unit_result` 记录已验证的 Full、Delta、Reuse、Removed 或 FilesOnly。NeedFull 触发的重新规划分别记录计划和实际结果。

单元基线通过 `IndexRepository::with_baseline` 限定读连接生命周期。SQL 操作检查任务状态，暂存验证成功后进入图库事务。


TypeScript 单元只用 Full / Reuse：输入、观察、依赖、工具链、规则或 profile 任一变化保守全量；完全相等则认证复用。Removed/FilesOnly、禁用标签、空输出及多单元合并仍由唯一公共执行器处理，不写入 Rust SOURCE_STATE/ANALYSIS_DEPENDENCY。原始归档验证失败、任一单元失败或 strict partial 均不切 head；带 revision 守卫的源码读取与注释证据使用归档正文，续页读取冻结结果。

Java、Python 和 JS/TS 单元直接借用冻结捕获的清单。Rust 单元可以选择子集，准备时按路径和 world 建立索引，再逐条核对完整 SourceUnit，包括内容哈希和模块归属。
