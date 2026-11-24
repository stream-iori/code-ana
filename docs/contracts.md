# 公共契约：身份、图记录与协议

> 当前 worker 25：Discover 使用互斥配置并在解码前拒绝重复变体。此前 worker 24 的产品、Native 与分发回执不代表本次协议验收；当前进度见 [当前实现](current-state.md)。

本页定义现行契约。已执行的验收与产物见 [当前实现](current-state.md)。

## 1. 身份与版本

| 身份 | 规则 |
|---|---|
| project / checkout / index target | 用户级 daemon 内隔离；查询一次固定 revision |
| module / scope / world | 源码字节相同不等于语义相同；MAIN、TEST 和构建上下文不能混并 |
| 公开节点 ID / symbol / fact hash | 按原逻辑字段构造；查询投影仍用 Fact 形状，不保存完整 Fact JSON |
| node_pk / file_pk / external_pk / value_pk | 仅当前图库内部使用，不能进入公开身份或跨库复用 |
| 重复事实 | hash + ordinal 保留重复分布；相同位置或文本不能擅自丢掉出现次数 |
| profile / 输入 digest | 包含实际工具链、依赖顺序、adapter/模型/规则及语义配置；执行预算另记录 |
| replacement owners | 源文件/资源/producer 的替换范围包含删除和零输出，避免留下旧事实 |

### 现行版本

| 接口 | 版本 |
|---|---|
| daemon | 11 |
| worker | 25 |
| graph model | 7 |
| 图库物理 schema | 18 |
| 图库逻辑 schema | 37 |
| graph semantics | 29 |
| catalog | 5 |
| SDK manifest | 4 |
| 公开投影 | 4 |
| 索引报告 | 5 |
| Java analysis | 14 |
| Java C ABI | 4 |
| javac model | javac-model-v51 |
| compiler batch | 2 |
| TypeScript adapter | inputs7 |
| TypeScript C ABI | 1 |
| TypeScript analysis | 4 |
| TypeScript Inputs | 1 |
| TypeScript FrozenInputs | 2 |

Java adapter 身份为 `anatomist-4a903272-codeana-graph7-resource2-analysis`。protobuf 的 graph 枚举号 6 和 TaskRequest 字段号 20 保留为 reserved。

旧 SDK manifest 要求重建。公共字段为 `version/worker_protocol/fact_ir/adapter/graph_schema/graph_encoding/os/arch/files`，`backend` 为类型化对象：

| 身份 | 专属字段 |
|---|---|
| `backend.kind=java` | analysis_request、compiler_batch_protocol、java_model、target_java、compiler_bridges、runtime |
| `backend.runtime.kind=native` | abi、gc、build_mode；缺 GC 不默认 Serial/G1 |
| `backend.runtime.kind=jvm` | 不接受 Native 的 GC/ABI 字段 |
| `backend.kind=typescript` | 独立 abi/analysis_request、upstream_commit、typescript_commit、compiler_version、Go 与构建参数、标准库及 header/analysis proto/graph proto SHA；不接受 Java 字段 |

已知身份缺字段、未知变体/字段、重复 JSON 键均拒绝，包括 files/标准库及开放元数据中的键。SDK JSON 最多 1 MiB、65536 个值/键节点、128 层；Rust 在构造类型化 SDK 对象前用 serde 流式预检。额外 producer 元数据只放 `producer_metadata`，不选择执行后端。doctor 的 `java_sdk_state` 区分 missing/invalid/present_unverified，后者只验证元数据，不把未核实文件摘要写成 SDK 已就绪；错误另列 `java_sdk_error`。

manifest 仍沿用 `fact_ir` 键，daemon 仍声明历史能力标签 `fact-ir-v1`；这些名字不表示产品继续传输旧 Fact JSON。混装 bundle/worker/ABI 在分析前拒绝。

内部 Rust 状态、操作、端点和错误码使用枚举，protobuf 与 JSON 边界显式映射；这些类型不改变线上字段拼写。未知 producer 扩展透传，稳定语义字段类型错误明确拒绝。

C1 内部 javac 模型当前为 v51：每个源码请求附带从现有累计账户预付的 work/nodes/payload 上界，编译器录制器只能消费该范围；响应在声明帧之后交付类型化注释范围、正文、正文到原始源码的分段映射及文档声明语法身份。该内部模型的范围仍是 Java 原始 UTF-16 半开偏移，由 JavaCommentEvidence 在模型关闭前转为 GRA1/public comment 的 UTF-8 偏移。声明所有权来自主 javac 的同一 comment token；不按同名或最近声明推测。核心模型只保存自有记录，不保存编译器对象。注释通过 GRA1 交付给公开查询。

| 内部编码 | 兼容约束 |
|---|---|
| `FactAttributes` | 稳定语义字段有明确类型；`Field<T>` 区分缺失、null 和具体值；未知字段由 `OpaqueMetadata` 透传 |
| 冻结页与任务记录 | 新事件带投影版本 4 和类型化 `Record`；仅接受当前带标签记录；renderer 不输出内部标签 |
| `Record::Display` | 仅承载已呈现运维/历史数据，不提供语义端点访问 |
| 图身份与 profile | 公开 ID、hash/ordinal、输入摘要及 profile 编码保持；既有命名盐不表示现行协议版本 |
| `DomainError` | 错误码独立于上下文和文案；类型化 cause 保持读取/取消身份；外部 producer 代码显式保留，故障注入文本保持原拼写 |

## 2. GRA1 图记录

源码：[graph.proto](../proto/codeana/v1/graph.proto)、[archive.rs](../crates/graph-io/src/archive.rs) / [reader.rs](../crates/graph-io/src/reader.rs)、[AnatomistRows.java](../lang-java-adaptor/java-bridge/src/main/java/dev/codeana/adapter/AnatomistRows.java)。

```text
GRA1 | u32be(record_length) | protobuf Row | ... | EOF
                 SHA-256 覆盖魔数、每条长度与原始 protobuf 字节
```

| 部分 | 约束 |
|---|---|
| Row | 固定 Table 枚举与逻辑列顺序，列类型由行契约校验 |
| Cell | text / sint64 / bytes；unset 表示 SQL NULL，空 text 与 NULL 分开 |
| 编码 | text 为 UTF-8；metadata/attributes 保留原始 JSON 文本，不是整条实体 JSON |
| 单记录 / IPC 帧 | 非空，最多 8 MiB；行最多 34 列，解码前做 wire 准入 |
| 摘要 | 校验原归档字节和顺序，不对 JSON 重排或重新编码后求摘要 |
| 缺块 / 截断 / 错序 / 错摘要 | 任务失败，候选不发布 |

表族为 NODE、EDGE、DECLARATION、ANNOTATION、ANNOTATION_META、UNRESOLVED_CALL、FILE_CACHE、FILE_DEPENDENCY、SYMBOL_DEPENDENCY、DIAGNOSTIC、COVERAGE、PROVIDER、PROJECT_META、COMMENT、COMMENT_LINK。数据库物理布局可变，GRA1 逻辑列不携带紧凑库整数主键。

Rust 和 fixture producer 使用 `contracts::graph_rows` 中的具名行结构，通过 `GraphRow::into_row` 集中编码逻辑列。整数转换检查范围，`Option` 区分 NULL 与空字符串，metadata 保留原始文本。此构造边界不改变 GRA1 列顺序、字节编码、hash/ordinal、协议或数据库版本；Java producer 原始行不经这些结构重编码。

## 3. CLI-daemon 与 worker

| 边界 | 当前实现 |
|---|---|
| CLI-daemon | HTTP/2 + protobuf gRPC；本机 loopback、token 校验和用户 home 单实例锁 |
| 任务 | SubmitTask / WatchTask / GetTask / CancelTask；传输失败与执行/发布终态分开 |
| 幂等 | 任务运行期间和结束后 30 天内，同 request ID 和参数返回原任务，同 ID 改参数拒绝 |
| daemon-worker | 独立 FD 上的 u32be 长度前缀 protobuf Envelope；stdout/stderr 不承载协议 |
| 握手 | Hello 核对 worker/model/producer、签发实例 grant 与 deadline，回传首个用量水位；Discover 返回上下文或 BuildAdvice |
| 分析 | Analyze → Begin → 连续 Chunk(seq, rows) → End(chunks,count,checksum) |
| 重规划 | Replan / Failure 终止当前 attempt 的交付；不发布半图 |
| 确认 | daemon 成功提交后发送 PublishAck，worker 回 Acked；确认失败披露 warning、实例不复用，已发布 head 保留 |

Begin/Chunk 均为 provisional。worker 核对归档长度/EOF 或流式生成终态、SHA 与预算后才发 End；daemon 独立核对序号、行数、摘要、来源/类型/引用、coverage 和门禁后才能完成候选。结果大小、行数、scratch 预算见 [配置](configuration.md)。

持久 `FrameReader` 保存帧前缀/正文进度；异步读取被 select 中断不能丢半帧或重复收费。业务帧先为大正文缓冲预留，再以 wire 扫描核算解码记录、字符串及容器容量，全部准入后才交给 prost；发送端先预留编码缓冲再编码。启动握手上限 4 KiB；终态/确认/复用/取消使用独立、最多 16 KiB 的控制通道，缓冲放在堆上，额度耗尽仍能送出失败回执。Java FFI 期间只接受最多 1 KiB 的 Cancel，控制/回执探针成本在转交 seed 前预留，不能与 Java 同时修改同一本累计账。取消后的剩余业务帧流式丢弃，不再分配模型；已读半帧继续到正确边界后读取终态。固定控制通道是有界运行开销，不代表业务可免预算。

## 4. Native 完成通知与 G1

| 边界 | 不变量 |
|---|---|
| FFI 所有权 | 固定 OS 线程创建、调用、关闭 isolate；线程 handle 不跨线程；Tokio 通过有界队列请求操作 |
| 入口 | session_create / input_chunk / seal_input / analyze_start / set_completion_fd / poll_event / read_result_chunk / cancel / publish_ack / session_close，统一 `codeana_java_` 前缀 |
| 数据 | 固定宽度数值、长度明确的字节缓冲和 handle；不跨 ABI 传 Java 对象，无 JNI |
| 完成 FD | start 前注册非阻塞 Unix socket；库复制 CLOEXEC FD，finally 先发布终态，再写 `0x01` 并关闭 |
| 等待 | Rust 异步等可读通知，然后读取一次终态；不是周期 poll。EOF、异常字节或非终态拒绝 |
| Darwin ARM64 | fcntl 的可变参数由固定签名 C 包装适配 |
| 取消 / 致命失败 | 协作取消与等待退出共用 2 秒期限，超时 supervisor 回收所属进程组 |
| G1 | 每进程只能创建一次 isolate，teardown 后也不重建；健康任务复用，失败实例退出后新进程恢复 |
| 防护 | manifest 必须声明 G1/serial；进程级历史在二次 G1 创建前返回 `G1_ISOLATE_PROCESS_RESTART_REQUIRED` |

G1 的 heap 不是 RSS 上限。预算按同一时刻 host/原生库与 javac 子进程树计算；目标 Java 8 编译器仍是 JVM 子进程。显式 JVM 诊断后端无自动 fallback。

## 5. 存储与发布

| 对象 | 约束 |
|---|---|
| source_files | 所有图源路径共享；全局 NULL 与空路径分开，边路径独立于源节点 |
| external_targets | fqn/symbol/language/provider 四个 nullable 字段共同构成身份，不能只按名字合并 |
| metadata_values | 原 UTF-8 ≥256 bytes 且重复至少两次才共享；SHA 只是检索提示，完整字节相等才合并 |
| annotation_meta_* | 定义、来源、归属分离；首次位置、归属状态和上游无文件身份规则保持 |
| node_names FTS | external-content 指向 graph_nodes，以 node_pk 连接；逻辑 nodes 视图没有可用 rowid |
| 全量 | 私有候选保留唯一约束，暂停非唯一索引/FTS 触发器，导入后重建并校验 |
| 增量 | SQLite backup 兼容基线，替换归属，重映射暂存主键、保留未变身份/ordinal，重建派生结果并封存字典 |
| 持久化 | 完整性/FK/FTS 检查，发布连接 WAL/NORMAL、checkpoint/close、文件与目录同步，再 catalog CAS |
| 升级 | 旧 graph 格式返回 `GRAPH_SCHEMA_REBUILD_REQUIRED`；index --full 建新库后切 head，不改旧文件 |

公开查询只读逻辑投影；raw type/binding/syntax 图查询明确不支持。存储实现见 [存储模块](modules/storage.md)。

## 6. 输出、证据与历史

| 维度 | 含义 |
|---|---|
| execution | 执行成功、失败、超时或取消 |
| assessment / gate | 原质量与当前门禁是否允许发布，互不替代 |
| publication | 是否实际提交 revision；提交后断连/报告失败不能撤销 |
| report | 保存/导出/关闭/失败，与图发布分开 |
| evidence | 覆盖、枚举、工作/深度/输出限制；空结果不能掩盖缺口 |

CLI 默认 text：按文件/所属者共享上下文，声明使用规范签名，连续源码使用可变长度反引号围栏，不逐行加编号；末行 `end` 仅确认本次回执闭合。原文围栏关闭前恰有一个 framing LF，移除该 LF 后保留真实源码的结尾，包括无换行和 CRLF。

Java 成员表达为 `method greet(java.lang.String) -> java.lang.String [public] @范围`，文件与 owner 在共同 header；参数名单列，只有无法由规范签名还原的泛型参数类型才额外保留。不重复 name/display_name/signature/metadata。投影仅删除已知 DTO 的辅助字段，不递归删生产者扩展中的同名键。

显式 `--format json` 输出一个标准文档：`records`、`result`、`evidence`、`delivery`。JSON 用于测试和结构化导出；不根据 TTY 改格式。watch 使用 `events`，不会同时重复 `records`；事件逐条编码，暂存不超过当前输出预算，最终计入头部和终态预算后闭合。`after_seq` 是观察起点，`last_seq` 是可续接的已交付前缀，`observed_seq` 是已观察的流位置。因预算省略正文时，两者可以不同；重连用 `last_seq`。

watch 逐个检查连续序号，缺失、乱序、未知投影或缺少终态时不给闭合回执，不用 GetTask 终态代替正文。TaskStatus.operation 保存原业务操作，使运行中的 watch 也能选用正确公开投影。任务事件仅使用 Progress／Record／Result，持久终态不包含 protobuf。

| 数据 | 可读期限 | 应用 home 预算及超限行为 |
|---|---|---|
| 任务事件 | 终态后 24 小时，已接入的观察者可完成重放 | 任务区合计 512 MiB。新任务为终态预留空间，额度不足返回 `TASK_RETENTION_BUDGET`。回放结果超额时保存简短终态，报告 `TASK_REPLAY_BUDGET` 或保留原执行错误 |
| 任务回执、request ID 和提交记录 | 活跃期间及终态后 30 天 | 与事件共用任务区。24 小时后 status 返回 `expired` 和原终态，新的 watch 返回 `TASK_EVENTS_EXPIRED`。30 天后 status 返回 `TASK_NOT_FOUND`，request ID 可重新使用 |
| 冻结页 | 创建后 24 小时 | 1 GiB，含分页 SQLite 文件与元数据。无法冻结时返回 `PAGE_RETENTION_BUDGET` 且无 cursor |
| 索引报告 | 创建后 30 天 | 256 MiB，计入保存的报告正文。额度不足时报告写入失败，已提交图库仍可查询 |

预算按留存对象计量，图库、命名快照与相应源码按引用管理。过期时间在读取时检查，删除由后台分批执行。周期刷新成功确认未变时，每工作区只更新一条最近检查记录和累计次数。

语义证据、计算边界、执行、门禁、发布、报告与交付状态独立。分页不修改 `evidence.enumeration`；交付 strict 拒绝不覆盖分析门禁或已提交事实。stdout 放结果/必要观察事件，stderr 放未形成回执的参数/连接/断流错误，不重复打印终态错误。退出码 0 成功、1 错误、2 参数错误、3 strict 拒绝、124 超时、130 取消。

收尾或重启时仅能核实持久提交，保留 `publication=published`、`revision` 和 `manifest`。执行与交付记为 `failed`，质量、门禁与报告为 `unknown`。进程内收尾中断用 `POST_PUBLICATION_INTERRUPTED`，重启恢复用 `DAEMON_RESTARTED`，均退出 1。`No matches.` 仅在语义充分、计算及交付完整时成立。未完成枚举时省略结果总数。

数据入口支持 `--format text|json`、`--detail`、`--export NEWPATH`。导出预检先于任务受理；同目录临时文件 fsync 后原子不覆盖发布，stdout 仅返回导出回执。`report --format markdown` 必须显式导出；`java-inputs export --output` 是准备产物，`--export` 是 CLI 回执。后台与导出/查询 cursor 互斥。

`diff --section files|declarations|relations|impact` 和 `snapshot NAME --kind files|analysis` 分别选择比较投影和快照类型。daemon、task 和 recover 以 home 为范围。

`pipeline FILE` 读取最多 1 MiB 的 UTF-8 文件。每行一个阶段，忽略空行，最多 16 个阶段。阶段参数由对应查询的帮助列出。`--from entity|caller|callee|site|target|parent` 选取类型化端点。版本、作用域、trace 的 `--target` 和分页选项写在外层命令。CLI 在连接 daemon 前把语法和参数错误写入 stderr 并退出 2。能定位到阶段的错误带物理行号、操作和涉及的选项。文件读取失败写 stderr 并退出 1。

diff 的 DeliveryContext.comparison 冻结双方名称、快照类型、revision 或 manifest 身份，续页不读取同名快照的新值。impact 仅从变更关系涉及的声明/外部目标反向传播调用，保留 static_possible_impact / relation_change_roots_only；--depth 仅用于 impact，尚未实现的 world/module/scope 筛选拒绝。

TaskRequest 字段 51–54 保存格式、详情 presence 和显式参数。OutputRecord 携带投影版本和带枚举标签的 Record 编码，Terminal 的 Delivery 保留交付上下文。应用内持久终态采用 TaskResult，在协议边界映射 protobuf。

前台图库查询、文本查询、pipeline 和续页调用 `Query(TaskRequest)`。服务器按序返回 `QueryFrame` 中的类型化记录与一个终态。CLI 校验流闭合后交付。任务回放属于显式后台任务，前台查询的关联信息通过异步诊断记录。分页 cursor 在冻结页提交后返回。

工作区语义查询在绑定时选择最新已发布的活动图。裸 `--revision R` 指定期望的活动版本，`snapshot:NAME` 选择独立历史快照。守卫冲突返回 `REVISION_CHANGED`、退出码 1、空记录，以及 `result.revision_change` 中的 `expected` 和 `current`。首次发布前语义查询返回 `NO_INDEX`。已绑定图库的文本查询头显示一次 `revision`，JSON 用 `result.revision`，批次用顶层 `revision`。

工作区语义查询绑定的图已确认与工作区输入有差异时，文本头输出一次 `stale: Workspace changes confirmed. Change scope is unknown.`，普通 JSON 在 `delivery.context.stale` 输出 `true`，批次在顶层输出一次。该标记和版本一起绑定，空结果和绑定后的预算受限结果沿用所绑定的元数据。冻结页复用首屏元数据。历史快照和绑定前失败省略标记。字段省略表示目前没有已确认的过期信号。过期图上完整的空匹配显示 `No matches in the current index.`。

索引终态的 `publication=published` 表示新图已提交，`unchanged` 表示已验证输入等价并复用，`retained` 表示本次没有通过这两项确认。已发布或验证未变的终态带 `result.revision` 和 `result.manifest`。两者对应可读图库的身份和捕获清单摘要，文本回执各显示一次。收尾失败和启动恢复按持久提交事实保留已发布状态及其身份。

查询 cursor 保存投影/排序版本、原请求、项目、格式与详情以及冻结输出和保护引用；只凭 cursor 续页，可调整页大小/字节预算，不能重复 selector/筛选或切换格式。过期或不兼容页显式拒绝，不自动重新执行。普通查询默认每页 100 条、32 KiB。分页器按最终编码计入 header、完整记录、必要状态、cursor 和 end。

pipeline 固定一个 ReadContext。`pipeline --cursor CURSOR` 直接读取原请求冻结的结果，原规格文件可以删除。普通 source 验证当前源码 hash，显式历史 source 读捕获 blob。命名快照查询及 diff 使用 daemon 启动时的用户查询预算。兼容图历史查询无需 JDK，旧物理格式要求重建。

`calls` 和以调用关系结束的 pipeline 在 text 的每页内按连续的 caller 和来源文件分组。混合文件和缺少位置的关系逐条展示。现场 ID、UTF-16 坐标、次数和递归标记随完整关系交付。若单条关系超出字节预算，`RECORD_EXCEEDS_OUTPUT_BUDGET` 提示使用 `call-sites` 读取调用现场。JSON 逐条交付原有结构。

握手能力 `query-batch-v2` 对应只读 `QueryBatch` RPC。批次在同一项目与 world 内固定一次 revision，每个分支独占借用该 revision 的只读 SQLite 连接。protobuf 请求包含命名分支和可选调用点关联，回复内的 JSON 已按公开投影和总字节预算编码。正常生成分支回执时 CLI 退出 0，即使部分分支失败。根查询遇到 `REVISION_CHANGED` 或 `NO_INDEX` 时，回复的 `exit_code` 为 1，JSON 根级 `result` 记录错误，`branches` 和 `links` 为空。批次无 cursor 和持久任务事件。举例见 [查询模块](modules/query.md#agent-批量查询)。

新查询按业务字段稳定排序，不将整条记录序列化为 JSON 比较。跨记录族顺序为 Fact、Call、Trace、Dispatch、Source、Text、Project、Group、Display；同键保留原顺序与重复次数，可选字段 None 在 Some 之前。

| 记录族 | 排序键（从左到右） |
|---|---|
| Fact | world、公开 ID |
| Call | from、to、kind、depth、调用点列表 |
| Trace | from、to、节点列表、逐跳调用关系 |
| Dispatch | world、call_site、target、binding、candidate、algorithm |
| Source / Text | path、start、end / path、line |
| Group | module、package、target_package、relation |
| Project / Display | 保持输入顺序 |

流式 search-code 保持公开 ID 顺序，search-text 保持文件/行顺序。冻结页同时校验当前公开投影版本和 order_policy，按保存的顺序交付。旧投影 cursor 要求重新查询。

## 7. Maven 外部输入

导出 XML `maven-inputs-v2`、manifest schema 4；旧 schema 3 要求重新导出。三态 `resolved` / `source_only_requested` / `source_only_fallback` 与 `resolved_classpath` 一致，源码模式不允许外部 classpath。失败模式必须包含模块、实际 POM、坐标、原因、轮次及失败回执 SHA。schema 4 的 inputs SHA 在降级时指向本次已验证 metadata；失败回执另有独立 SHA。

worker 25 的 JavaConfig 与 analysis request/result 13 携带冻结的依赖状态及类型化失败信息，旧 bundle 在分析前拒绝。当前 C ABI 4、graph model 6、图库 schema 17、compiler batch 2。模块拓扑已捕获与外部 classpath 可用性分别表达；不以缺 jar 否定 reactor 源码上下文。

全局 coverage 使用 `*` 来源；模块级缺口同样影响 semantic evidence，不计作真实源码文件。SQL NULL 来源仍受现有图库 NOT NULL 约束拒绝。增量替换全局降级覆盖与诊断，不随任务次数重复累加；模式切换全量重建。报告新增可选 `analysis_mode/classpath_status`，当前报告必须提供其必需字段。

## 8. Rust 冻结输入与公共行

| 对象 | 契约 |
|---|---|
| `rust-inputs.json` | schema 2；输入策略摘要、辅助文件白名单、截断依赖；工具链版本、crate/依赖图、edition/target/cfg/env、controls/generated SHA256；所有源码路径限制在项目内 |
| `Discover.rust` | 冻结配置文件路径、长度、SHA256 和输出预算；worker 不重新读取项目配置，不执行 Cargo/build.rs/过程宏 |
| `Row.world` | Rust 必填且与捕获 source instance 匹配；Java 保持空值及原公开 ID；coverage/diagnostic 同样按 world 隔离 |
| `SOURCE_STATE` / `ANALYSIS_DEPENDENCY` | 保存 Rust 文件/接口摘要、声明名与文件/符号/查找/宏/impl 环境依赖，随 revision 原子发布 |
| 增量 | 新增、删除及零输出都有 owner replacement；同物理文件全部 world 一起替换，未变 owner 保留 |
| 混合发布 | Rust 和 Java 子任务分别封口；任一失败则不切 head，合并后只执行一次 candidate 校验和 CAS |

Rust 未绑定调用保留调用点，不伪造目标；只加载项目及一层直接依赖，截断、过滤和主动宏展开禁用均记录 coverage 缺口。strict 在 partial 时拒绝发布。Rust 原始 HIR/Salsa 数据不作为持久化契约。

## 9. 有界记录流与 Rust 增量存储

Rust 单语言由 blocking 记录生成器直接送入 IPC，daemon 复用 `analyze_into` 写私有候选。worker 和 daemon 队列各 4 批、8 MiB 解码数据预算，批次最多 64 行；Rust 生成器通常按 256 KiB 编码数据切批。预算覆盖已接收但尚未消费完的批次；单个合法超大行独占预算，仍受帧/结果上限约束。队列之外还允许一个有界待发送批次及编解码缓冲，因此队列预算不是进程 RSS 上限。

只有独立校验过的 End 才产生内部 `VerifiedEnd`；断流、错序、摘要错误或取消均不可封存候选。队列等待和终态发送可取消；worker 独立读半帧保留的控制流，写阻塞不阻止取消。混合 Java/Rust 使用已验证归档合并，全部成功后一次 CAS。

物理 schema 17 沿用 schema 9 引入的 Rust 路径/world/key 内部整数引用，依赖只存在类型化表中；状态 JSON 不再包含 dependencies。baseline 批量关联重建完整 SourceState，公开 ID、worker 25 和 graph model 6 保持。旧图必须全量重建。

## 10. 取消与提交的裁决

任务级 PublicationFence 只有一个所有者。Preparing 阶段取消赢得裁决则不能开始提交；Committing 阶段等待真实事务结果，再以 durable commit 生成终态。取消/超时不丢弃仍可能写存储的 future，也不提前释放项目/执行许可。取消发生在事务提交前的文件准备阶段时，旧 head 保留；提交开始后的取消只终止后处理，成功提交必须公开 published。

重复 request ID 在新任务准入前检查规范化参数摘要；重试可在通道饱和或 drain 时读取原任务。不同参数拒绝，新请求无名额时不登记任务。daemon/worker/ABI/GRA1 编码和 schema 版本保持。

## Python 输入与版本

worker 25 的 `Discover.python` 与 Java/Rust 描述符互斥，携带冻结配置文件的路径、SHA-256、长度及结果/事实/scratch 预算。PythonConfig 不改变 Java ABI 或请求版本。Python world 包含显式上下文和根身份顺序；公共位置是一基 UTF-16 列，偏移来自原始 UTF-8 字节。

Python 当前输入 schema 3，仅接受 3；新增根 module、模块元数据和上下文发布范围/缺口。独立导出器仍可用 --pyproject 读取可选静态配置，统一准备默认检查入口根；没有 pyproject 不构成前置条件。adapter v7-comments 与固定后端提交严格核对，旧 worker 拒绝；新 profile 不复用旧结果。诊断仍按实际反向依赖归因，辅助/后端来源和未知影响保留。公共准备清单 schema 3、报告 schema 5 独立版本化，不升级 worker/daemon/GRA1/图库协议。详见 [统一输入准备](modules/inputs.md)。

物理 schema 17 在保持 schema 9 紧凑表结构的基础上扩展 Python 声明约束，逻辑 schema 36。Python 只发布已绑定目标，不按同名函数跨 world/语言补边。未解析调用继承已验证 source 的 language/provider。缺模块即使被源码 ignore 也计入完整性；严格模式拒绝 partial。旧 revision 查询/增量必须先 `index --full`。详见 [Python worker](modules/python-worker.md)。

查询资源能力标签为 `query-resources-v1`，直接递归投影为 `call-recursion-v1`。Evidence 新增可选 resource_usage；正常输出省略。protobuf 采用新增字段号，daemon/worker/ABI 版本不变。账本快照按根操作写入，不把共享快照相加；冻结记录仅接受当前投影契约。

### 分析截止时间与 Python 累计回执（已接入）

daemon 默认以只记账模式建库，覆盖 Java、Rust、Python 和 JS/TS。`Hello`、`Discover`、`Analyze` 继续使用现有 `grant` 和回执。只记账模式采用现有协议支持的计数范围，显式设置累计上限时沿用原分配规则。报告 schema 5 的 `analysis_resources.mode` 取 `meter_only` 或 `enforced`，历史报告缺字段时按 `enforced` 读取。`coordinator.shared_host_usage` 记录只记账模式下共同的合并、写库和临时文件检查用量，汇总时计一次。深度、局部防护、回执校验和发布屏障继续生效。

新任务从受理开始使用一个单调截止时间。工作区刷新排队、等待退役图、捕获、Git 暂存、分析和发布共用这段时间。Hello、Discover 和 Analyze 的可选 `deadline_ms` 发送剩余时长，明确的 0 表示无截止时间，缺失拒绝。Rust/Python 的 AnalysisTaskMeter 保留 grant、用量和首个截止时间。`TIMEOUT`、`CANCELLED`、`ANALYSIS_RESOURCE_LIMIT` 保留各自的错误身份。PublicationFence 在提交准入前检查截止时间，已进入提交时按事务结果裁决。

Python 普通/组合/prepared 入口加入 analysis-resources-v1，End/Failure 回传累计用量；显式累计硬限额下，host 与同语言多实例使用各自分片。当前严格使用worker25/Java13；生产Hello/Discover/Analyze拒绝缺失或语言错误的grant，Java生产请求还要求累计seed和deadline。公共 IPC 帧已在分配/解码前准入；语言内部投影与 codec 仍按各自审计边界验收。

### Java 同账户累计回执（已接入）

Java worker 下发同一个 grant、当前累计 analysis_usage 和剩余 deadline_ms；Java AnalysisContext 从该水位继续累计，成功/失败结果均可返回 grant_id、usage、phase。Rust 先核对身份、阶段、额度和不倒退，再接续归档读取、编码及 IPC 消耗。该接续只允许无子作用域的 worker 根账户，不能重置失败或额度；回执本身不证明归档有效，成功 End 仍要求原始归档 EOF/SHA 校验通过。

Java 普通、Java/Rust、Java/Python 和 prepared 入口已接入；健康 worker 收到发布确认后结束旧账户，新任务重新签发。无法取得可信 Native/JVM 最终回执时，Failure 保留原错误、账户标 Unknown，不把未知消耗写成 0。真实 Native SIGSEGV fixture 已断言旧 head、Unknown、进程回收及恢复 SDK 后的新索引成功。

JDK SAX 先拒绝深度时，记录平台实际限制：固定工具链当前为 100，比任务默认 256 更小。通过 JAXP00010006 与已接受 SAX 深度识别这次拒绝，不提高 JDK 限额；资源异常继续使用 HardResourceLimit，超时/取消保持独立身份。实现身份为 anatomist-4a903272-codeana-graph4-resource2-analysis。

当前已切换worker25/Java13，旧握手/请求/结果与混装bundle拒绝；后续语义 JSON、签名投影、混合与分发的本机验证见 current-state 的对应轮次，正式跨平台与容量边界保持。


### Discover 与未变复用累计终态（已接入）

生产入口在小型 Hello 中签发静态实例grant、初始化账本并核对首个水位，再准入 Discover 业务帧；三种worker均拒绝缺失/语言错误的grant。Discover描述符和配置文件读取/解码预留计入同一个AnalysisTaskMeter，BuildContext.analysis_usage回传累计水位；该字段只用于传输，不进入领域BuildContext或语义profile。Analyze必须接续同一个grant、累计用量及截止时间。

完全未变输入通过 Reuse → Reused(analysis_usage) 结束分析账户，phase=reused，不发送发布 Ack。Java 在清除任务状态后才回复 Reused，可继续进入健康池；其他后端随后退出 worker。报告保留实际 Discover 消耗，不能把复用记成 0 或留下 Reserved。Java 健康 worker 也可在普通发布 Ack 后复用；已选中的warm worker rediscover失败直接保留错误，禁止另发grant重试。

进程丢失最终回执时，state=unknown、complete=false；usage若存在，只表示最后核实水位。当前真实Native崩溃场景保留Discover水位，不证明FFI最终消耗；Markdown同步提示不完整。所有发送的End/Failure/Replan/Reused必须携带回执和显式usage_known（protobuf optional bool，缺失拒绝）；FrameReader 在业务缓冲与 prost 解码前核算额度；取消排空不解码业务模型。


worker25的usage_known=true表示该回执时刻的累计用量已核实；false仅允许Failure携带最后核实水位，host登记Unknown，不能认证成功或重规划。已死亡/失联的进程没有最终消息时，仍保留之前水位并标Unknown。控制取消核对attempt，回执写入有短时限；回压导致无法送达时不阻塞退出，也不伪造完整终态。

Java13请求显式要求analysis_grant、analysis_usage的四项整数水位及deadline_ms；缺失时不创建默认生产账本。成功结果要求version13、usage_known=true及analysis_usage；预分配OOM/Stack/Fatal错误结果使用version13、usage_known=false，Rust保留原错误并给出Unknown回执。C ABI保持4。

### Java 签名与 JSON 传输准入

声明指纹/压缩视图/源签名投影显式接续任务上下文；局部work/depth拒绝保留根账本粘性失败。异常类型擦除不再无界递归。ASM内部存储在创建ClassWriter前依据完整detached模型保守预留；不声称逐条衡量ASM内部CPU/RSS。

两套Java JSON facade均使用Jackson：领域JSON保持既有数值规则；Native/JVM传输JSON保留Long/BigInteger/BigDecimal和canonical UTF-8规则，拒绝重复键/无效UTF-8，读值节点上限1000000、数值文本1024、控制输入64MiB、深度256。Rust在FFI前通过serde结构访问为将解码的值节点计费，并预留16个之后写入seed的节点；不先创建JSON树。Java先完成结果编码预留，再快照analysis_usage，避免回执漏记编码消耗。失败回执使用独立有界控制输出。未知codec若不能提供显式budget转换，生产序列化拒绝，不能回退到无账本转换。

SOFA与Spring一样使用JDK SAX与XmlResourceBudget；SOFA保留更小的16MiB输入上限、JDK更严格的深度拒绝，超限不合并当前文件的局部事实。

### 扩展与内部 DTO 的构造前检查

JavaModelExtension生产调用显式接收任务AnalysisContext，未实现带账本入口的旧回调拒绝执行。Lombok模型/生成成员/类型索引/配置层/调用证据继续使用该上下文；扩展元数据在不可变复制前做有界迭代检查，局部64层/100000值限制耗尽保留HardResourceLimit，不能转成可发布的扩展失败。方法ID保留canonical嵌套名，通过活动类型表访问避免每个参数复制完整类型图。

Rust/Python配置与Rust/Java基线JSON由serde流式预检值节点/深度后再解码类型化DTO；临时字符串与容器容量提前预留。配置和请求投影复制也走公共admit_owned_copy/clone_with_budget，不因重试另建账本。取消/截止时间与额度耗尽保持各自错误身份。

JVM/Native合并JAR必须逐类匹配本次reactor编译结果；父构建强制重建薄JAR，防止重复shade沿用旧依赖类。此检查先于Native Image或JVM bundle清单生成，产物SHA不代替源码到类的核对。

注释事实与关联使用 CommentFact/CommentLink、UTF-8 正文映射和 CommentReader 端口；Java 公共链路及生命周期已验证，Rust/Python 提取由 C3 接入。详细规则见 todo/comment-code-indexing.md。


## 源码注释契约（C1 已交付，版本以本页开头为准）

C1 的版本与原验收按历史记录解释；当前版本以本页开头及 current-state 为准。注释模型的规则如下，本轮 CLI 展示重构不改变其图协议或已有 SDK 身份。

GRA1 新增 COMMENT=17、COMMENT_LINK=18；保留 reserved 6。两类行必须给出捕获源码的显式 world；注释 ID 由 producer、language、module、scope、world、相对路径、source hash、原始 UTF-8 起止偏移及 kind 的 JSON 数组摘要产生。正文映射、来源范围和声明引用在同一捕获文件/world 内校验；存储不推断语言归属。公开坐标为一基 UTF-16，字节区间为 UTF-8 半开区间，内部整数主键不输出。

TaskRequest 字段 48 为 search_in；49/50 及名称 context_before/context_after 保留 reserved。CLI 要求 comment-search-v2；删除 --context-before/--context-after 和 [query.comments]，旧参数／配置明确报错。CommentMatch 仅包含 comment、hits、links，不附带源码窗口；links 只接受 documents/enclosing_callable 和 language_rule。源文件仍按捕获 hash 验证，以计算原始命中范围。

注释查询冻结页采用本页开头列出的公开投影版本。旧投影游标要求重新查询。prepared 清单的 config_sha256 精确匹配原始配置字节，旧例外清单需要重新 index --prepare。artifact、来源和语义 profile 校验保持。

JavaConfig 必填 target_java（8/17/25），附带 actual_java_version 与 toolchain_aliases；analysis 14 请求必填目标，缺失或非法值拒绝。SDK manifest 4 在 Java 后端身份中登记 target_java=[8,17,25]、compiler_bridges 映射及每个文件摘要；缺桥、错误摘要和混装 SDK 拒绝。javac-model-v51、compiler batch 2、C ABI 4 保持；Native 构建 JDK 25 与目标 JDK 分开。新语义与旧图库不原地迁移，index --full 建成后切 head。

prepared 输入清单当前为 schema 3。单元配置 artifact 仅接受 discovery/languages/modules，不包含根 schema/kind、扫描、资源或报告策略；任务公共策略从项目 TOML 一次归一，由原生单元共享。schema 1/2 明确拒绝并要求 index --prepare，不提供旧配置视图转换。完整性仍以根配置原始 SHA 和各 artifact 原始字节校验。

worker 25 的 BuildContext 使用必需 unit、source_languages、modules/worlds、semantic_digest、producer 和图能力；后端由 details oneof 的 Java/Rust/Python/TypeScript 变体确定。Java 的目标版本/classpath/JDK/桥、Rust toolchain/adapter、Python 目标/adapter/后端提交与 TS 编译器/提交均进入各自类型化详情，不能由开放元数据选择后端。Discover 必须显式给出 unit 和发布源码语言，实例须匹配 grant；daemon 在启动和池复用时核对实例、后端、语言、worlds 及摘要。旧通用 source_version/classpath、缺失/重复详情和重复 unit 在 wire 解码前拒绝；用量回执不进入领域上下文。上下文摘要包括稳定实例/语言/模块/world/后端详情，排除源码正文和 IPC 用量；规范化 SDK 定位等完整 profile 稳定性继续由公共捕获阶段处理。

报告 schema 5 的 contexts 数组保存每个已发现实例的上下文；失败在未发现上下文时为显式空数组。移除单一 context 和伪 multi 后端，schema 3/4 不转换、不补默认值。全局准备状态仍覆盖 FilesOnly 单元；有上下文不等于语义结果已经发布。

GRA1 的 Descriptor/OutputLimits 为 contracts::graph_delivery 纯契约；文件 IO、归档校验、行队列及生产/接收摘要统一由 graph-io 承担。Java 只解自己的 JSON envelope，再调用公共 read_descriptor；原始归档 SHA 不以重编码替代。IPC 行流独立使用同一 Verifier/Encoder 的规范编码摘要，只有完整匹配 chunks/count/SHA 才能生成不可在调用方构造的 VerifiedEnd；daemon 还须核实终态用量后才能投递证明。删除 contracts 的 graph_archive/stream/worker_rows 和 Java 专属 delivery 模块，无旧路径 re-export。

IPC 读写进度和 FrameReader 位于 worker-runtime::ipc；contracts::frame_admission 只保留 wire 规则和分配前准入。三语言使用公共 Session，daemon 使用 delivery::Receiver 核对冻结身份与结果阶段。Java 内部请求/回执位于 java-worker::engine_request，不属于公共契约。FFI 账本使用唯一 EngineAccountingLease：HostOwned → EngineOwned → HostOwned/Unknown，交接期间所有 Context 克隆禁止扣账，缺失/非法回执不得恢复计费或提供成功证明。详见 [运行设施](modules/worker-runtime.md)。

R3 的语义 profile 使用核实后的上下文 semantic_digest，Java toolchain.home 作为来源保留而不进入该摘要。Java 依赖摘要保留顺序/内容身份，排除 export receipt；prepared generation、日志和 artifact 定位不进入语义摘要。原始配置/catalog/artifact 完整性校验保持严格。scope=PREPARATION 标识无语义归属的准备完整性文件；只有 profile 完全相等且 module/language 为空、world=files、非辅助来源时，复用比较才忽略其定位/回执变化。其他来源仍比较完整 SourceUnit。当前 DTO/协议字段与版本未改变，旧 profile 因摘要变化走现有全量策略。

捕获阶段的文件系统观察由 config 的 CaptureReader 持有：显式根、逐级 NOFOLLOW、同文件身份读取去重、排序目录/缺失查找和封存复核。不可变 observations 只属于主机任务，不加入语义 profile、worker wire 或图库 schema。根配置、prepared 清单/artifact、Java/Rust/Python 原生清单与控制验证通过 InputReader 接入同一读取器；捕获阶段命中缓存，不再重复读取活文件。外部 Maven 身份只校验 SHA，仍不可升级为内容输入。公共 InputCaptureReader 可接收按单元隔离的 DeclaredLink，核对精确目标、允许根、循环与跳数，并在封存前复核；链接和同路径内容分别保留观察。既有三语言原生清单尚不传入映射，仍拒绝源链接；TS/pnpm 产品接入由 T3 验证。取消由应用任务 token 的只读回调传入；config 不依赖应用层或编译器。

普通/prepared 捕获使用主机内 FrozenUnitView，按 AnalysisUnitId 保存独立 manifest、必要 blob 引用和 ObservationSet。路径操作在配置解析和捕获时均记录实例归属；观察正文共享不可变存储，视图仅通过索引迭代自己的观察。Java 依赖不再因固定 scope 筛选而从 prepared 视图丢失。相同物理根不构成自动合并条件；模块/world/路径及角色仍严格验证。此对象不进入 worker wire、语义 profile 或图库 schema，协议版本保持；执行计划/策略归一仍由 R4 完成。

同一捕获路径有多个实例归属时，Java 既有未填写 world 的行按其显式 module/scope 选择来源，不取路径上的第一个 world。显式非空 world 仍必须精确匹配；无归属、错 module/scope 仍拒绝。仅调整私有候选的来源校验，不修改公开 ID、GRA1 列或物理 schema。

主机 CaptureScope 显式区分 Task 与 Unit，单元上下文仅保留对应后端的输入/语言/模块并共享 TaskConfig；不加入 wire 或 profile 的文件系统观察。普通和 prepared 捕获共用单元构造入口。各现行路径的 RunningUnit 拥有输入守卫、捕获视图和会话状态，替代按数组位置配对；未启动/错后端/外部 manifest 拒绝，启动前核对实例 grant。所有普通/prepared 单元按后端、稳定实例 ID 排序，经公共执行器调度；Java/Rust 增量策略只决定自身单元的更新与基线。

revision 的主机元数据新增 `unit_ownership.version=2`：稳定实例、后端、Ready/FilesOnly、发布语言、模块/world/scope、producer、独立语义 profile/输入摘要、完整发布来源与完整输入及其辅助角色。范围从冻结输入取得，包含零输出单元/来源；辅助输入参与输入摘要，但不能取得发布归属。同一 world/path 的发布来源不能归两个单元。storage 在创建私有候选前校验清单，随 revision.json、catalog 和同一次 CAS 持久化；不改变公开 ID、GRA1 列、图库物理 schema 或 worker 协议。旧 revision 缺清单或只有 v1 仍可读取原事实，语义增量返回 `UNIT_OWNERSHIP_REBUILD_REQUIRED`，必须 `index --full` 建立新清单后切 head。

PlannedUnit 保留 Ready/FilesOnly/Removed；Removed 取自旧清单，不从当前行或 producer 推导。所有单元先静态分片，FilesOnly/Removed 由主机将未发出的 grant 封为可信零用量；份额不借出、不再领取。普通单元也使用显式后端实例 ID。没有 Ready 单元时不启动兜底 Java；禁用全部语言可在已有基线上清除旧归属，首次语义索引仍要求显式语言。普通/prepared 共用逐单元 Full/Delta/Reuse/Removed/FilesOnly 执行及一次候选/CAS；TypeScript 启动由同一执行器驱动。


主机 LaunchSpec 必须携带任务 InputLease。Process 在启动协议前取得文件/spool/scratch 所有权，回收失败或任务 future/runtime 退出时由独立回收登记继续保有。停止确认包含所属进程组全部非僵尸成员退出及 leader 回收，不能仅以发送 SIGKILL 当作完成。有效 Acked 允许健康进程解除任务租约；错误 ACK 不解除。此为主机生命周期实现，不改变 worker 25 / Java ABI 4 或图 schema。现行三语言的 LaunchSpec 装配和 Java rediscover 已集中到 WorkerService 工厂，只能由公共单元 owner 调用；三语言任意单元合并由公共执行器驱动；TypeScript 执行也通过该工厂。

主机按任务固定一次 baseline 并持有 GC 元数据租约；显式全量迁移无需打开旧图。Receiver 绑定单元冻结 manifest 和 v2 的历史输入：替换 owner 的 kind、producer、world/path 必须匹配，图行的 source、world、module/scope 和语言必须落在当前单元范围内。越界返回 `ANALYSIS_UNIT_SCOPE`，接收状态粘性失败，不能获得 VerifiedEnd；原始传输 SHA 先按原行验证；主机随后只将唯一绑定的隐式 world 显式化，投影另算 SHA，只有原始 End 校验成功且投影计数一致才给出投影的 VerifiedEnd。旧 v1 缺少完整历史输入，必须全量重建，不能推测缺失的辅助来源。

主机内部暂存输入区分 Analysis 与 Reused。后者仅在 worker 交付有效 Reused 回执后请求，不能带新行；存储再检查全局及逐单元语义身份、来源与角色。它保留基线的全局诊断/coverage/字典；普通空 delta 不取得这种保留权限。外部 Begin/End 和 CLI 的既有索引模式编码保持。

候选及单元基线 SQL 接续原 host 账户：VM/I/O、连接/cache/排序工作区及派生集合须准入；单元基线计入自身后端，共享合并计入固定首个 host。工作区按同时存活对象预付，已计入 payload 的容量可在同一 scope 内复用，关闭不退还用量或重发 grant。磁盘检查接收匿名/已 unlink 文件及待增长字节，在 xWrite/xTruncate/shmMap 前拒绝超限；首次失败在嵌套映射、后续取消及清理中保持原身份。`host_scratch_bytes` 由宿主执行，不新增 worker/Java ABI 字段，也不改变 graph schema 或公开 ID。

原生 Java/Rust/Python 描述符在普通和 prepared 捕获中统一登记为 PREPARATION；实际构建控制文件仍为 CONTROL。完整性 SHA 校验保持，规范化语义 profile 决定复用。显式原生视图与等价 prepared 输入不因描述符角色不同而重做全量。


TypeScript 私有引擎协议由 `proto/codeana/typescript/v1/analysis.proto` 同源生成 Go/Rust 绑定，C ABI 使用 `codeana_ts_`。Prepare 返回清单描述符，Analyze 返回 TSF1 事实描述符。Rust 在解码前核对结构和资源，验证事实文件原始长度、条数、EOF 与 SHA，再用冻结源码计算坐标并组装公共图行。主机仅凭可信的累计回执归还账户；回执缺失或无效时保留 seed 并标记 Unknown。

TypeScript 私有输入视图必须显式携带 case_sensitive；Directory 的 listing_complete 区分存在观察和完整枚举。analysis proto SHA 不匹配时拒绝装载并要求重建 SDK。Prepare 的 protobuf inventory 只交付身份和观察，不代替 Rust 公共 capture 的内容封存。

TypeScript 准备结果在 worker 内经 inventory wire 准入和显式映射进入 `model::typescript::Inputs`，config 不依赖引擎 protobuf。原生清单与私有 analysis 各自版本化；清单要求显式大小写/目录完整性，内容和上下文分开校验。库、header、标准库及 proto SHA 进入语义身份，SDK 安装位置和准备 generation 不进入身份。CLI prepare provider 与产品 worker 复用公共 capture。

公共 capture 的 Entry 观察保存路径的实际 file/directory/other/缺失类型，封存时复核；Directory 仍专门表示完整枚举。TypeScript 原生上下文分别形成冻结单元，输入正文与发布角色分开，过滤仅影响发布。CLI TS prepare provider 和产品执行使用同一捕获端口。

prepared schema 3 的每个单元必须给出 `backend` 与非空、去重的 `source_languages`，不再使用单一 language 字段。JS/TS 一个 compiler context 共用 TypeScript 后端及预算，禁用标签不能发布。准备摘要 schema 2、索引报告 schema 5 使用同一单元形状；旧格式明确拒绝，重新 prepare/full 后才发布新 revision。


普通与 prepared 索引均使用 TypeScript 的现行 SDK。有序 project references 与封存 compiler 配置核对，引用源码/声明产物为辅助输入，不能由消费者发布；缺声明产物保留失败查找与 unknown，不进行源码重定向。

多份 prepared TypeScript 配置可引用完全相同的脚本 module 策略，公共配置只登记一次；每份 compiler context 的稳定 unit/world、原生输入及冻结视图仍独立。相同 module ID 的不同策略、跨后端重复仍拒绝。普通单元按 ID 选择其封存 context，多 context 时不允许仅按后端猜选。捕获后的资源分配使用当前共享任务策略，不从封存 context 的旧副本恢复预算。该主机内修正不改变 wire/SDK/图库版本。

JS/TS 旧式配置可给出多个位置的语义等价原生清单，或由一个位置提供共享清单；先规范化内容，再判上下文冲突。已声明的每份清单仍以原字节捕获认证，清单位置和排版不进入编译器语义身份。普通计划直接使用冻结视图的单元 ID，不再用后端名代替实例；scratch 使用内部短序号目录名。

inputs4 在 Darwin 准备阶段通过只读 FD 保存文件与链接实际拼写，以同一编译器 canonical 规则核对；不同物理条目不能占用同一 canonical 路径。Rust 捕获验证目录条目的精确拼写并封存观察，同字节大小写改名也需重新准备。该策略独立升级 adapter，C ABI / 内部分析 / 输入清单仍为 1。非 Darwin 的不区分大小写路径捕获明确 unsupported，不能从本机验证推定支持。

TypeScript FrozenInputs schema 2 独立于语义 Inputs schema 1：一个已封存单元、完整内容对象引用及实际发布选择。spool 位置不进入语义身份，SDK/实例在读取前核对，缺失内容不从来源路径补读。过滤源在 Go VFS 中降为辅助并清空发布 owner；控制文件保持控制角色。调用方须保留 capture 租约直到 worker 停止；publication_root 明确项目公开路径根；TS ABI 1 / analysis 4。

CLI TypeScript prepare 在原生发现后按文件匹配显式 module/source_roots 和当前 MAIN/TEST scope；最长路径前缀决定 owner，同深度多模块返回 TYPESCRIPT_MODULE_OWNER_CONFLICT。未覆盖文件保留辅助角色并清空 module/scope/world。模块语言选择共享后端，不把 JS/TS Program 拆成两个执行实例；world 仍由 context/module/scope 生成。此为主机清单归一，不改变 SDK、ABI 或 wire。

TypeScript inputs5 允许带 references 的空根 solution。CLI 按编译器返回的配置路径逐上下文准备，最多 256 个上下文，菱形引用只准备一次、循环引用拒绝；solution 自身作为零发布单元保留配置/观察。仅当选择的入口为空根 solution 时展开引用闭包，普通消费者仍只发布自身来源；外部引用源码需单独项目配置，当前跨项目只消费显式依赖声明。schema 3 的 prepared 输入清单允许同一 TS 入口覆盖多个独立单元，其他后端仍要求一份归属；缺配置失败后不切换活动清单。旧 inputs4 SDK 必须重建，TS ABI 1 / analysis 4 / 输入清单 1。公开语义与普通/prepared 产品已接入公共执行器。

跨入口的同 ID TS 上下文须经完整 semantic_digest、发布标签和模式核对才合并，入口/root 归属合并后去重；每份原配置和清单仍认证。不同上下文冲突及全局超过 256 个单元，在切换活动 catalog 前失败。


JS/TS 公开声明 vocabulary 位于 model::typescript::semantics：21 种声明及 public/protected/private/module/namespace/local；新增种类和可见性只放宽 JS/TS 的 SQL 分支。class/interface/enum 保留对应 type_kind，type_alias 等不假装 Java type。每个声明有独立 ID 与来源；合并组、值/类型/namespace 标记、实现状态和 UTF-8 字节区间进入 metadata。重复调用保留原始位置与 ordinal。

TypeScript Analyze 现在只走 semanticGraph：先声明表，再 CONTAINS、引用/导入导出和静态 CALLS。参数/接口签名与实现、辅助外部目标、unknown 分开，selected_declaration 保留重载依据；隐式构造器不补源码实现。两种语言静态查询由显式 LanguagePolicy 选择，CHA/runtime implementations 拒绝，跨标签绑定不裁掉。成员、JSX、注释与诊断按各能力的实际证据生成质量；不支持构造显式 partial。生产 worker 使用公共会话、预算交接、图交付与一次 CAS。

TypeScript 私有 analysis 4 的 Analyze 必须给出规范绝对 publication_root；它是整个 capture 项目根，与 compiler context.root 分开。公开 source 路径相对此根；FrozenInputs 2 同时封存该约定。BuildContext.adapter 为适配器名称加完整 CompilerIdentity 摘要，主机逐字段核对冻结身份；单元 ID 安全字符上限 128 字节。旧 analysis/FrozenInputs 不补默认值。
