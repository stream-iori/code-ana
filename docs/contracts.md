# 公共契约：身份、图记录与协议

> 当前 worker 31 使用带期限的任务协议。Java analysis 21、Go analysis 3 和 TypeScript analysis 8 需要成套的本地 SDK。对应验证见 [当前实现](current-state.md)。

本页定义现行契约。已执行的验收与产物见 [当前实现](current-state.md)。

公开投影 14 的普通 JSON 声明、调用现场主坐标为 `[起始行, 起始列, 结束行, 结束列]`。详细属性、源码正文和注释保留具名坐标。真实签名缺失时省略 signature。详细视图去除重复的关系表字段，额外诊断用 --debug。任务请求 query_view 传递普通、计数、身份和诊断模式。旧任务回放、旧 cursor 不跨版本使用。参见[查询交付规则](modules/query.md#cli-投影-14)。

## 1. 身份与版本

| 身份 | 规则 |
|---|---|
| project / checkout / index target | index target 按 Git common dir 与项目子路径计算；事务登记活动 checkout；查询固定 revision |
| module / scope / world | 源码字节相同不等于语义相同；MAIN、TEST 和构建上下文不能混并 |
| 公开节点 ID / symbol / fact hash | 按原逻辑字段构造；查询投影仍用 Fact 形状，不保存完整 Fact JSON |
| node_pk / file_pk / external_pk / value_pk | 仅当前图库内部使用，不能进入公开身份或跨库复用 |
| 重复事实 | hash + ordinal 保留重复分布；相同位置或文本不能擅自丢掉出现次数 |
| profile / 输入 digest | 包含实际工具链、依赖顺序、adapter/模型/规则及语义配置 |
| replacement owners | 源文件/资源/producer 的替换范围包含删除和零输出，避免留下旧事实 |

### 直接调用归属

| 记录 | 公开字段 | 约束 |
|---|---|---|
| 声明 | `lexical_parent`、`declaring_owner` | 前者用于结构，后者指直接声明该成员的类型。缺失或歧义时不猜测 |
| 调用点 / 绑定 | `caller` / `call_site` | 每个调用点只归一个直接执行区域。绑定指向调用点 |
| 关系 / 注解 | `source_id` / `subject` | 分别指关系源、被标注实体。资源归属仍使用 `owner` |
| 源码 | `name_range`、`declaration_range`、`region_range`、`site_range` | 一基 UTF-16 行列，左闭右开。仅交付有证据的范围。源码读取默认选声明或调用表达式 |

调用点身份按 provider、语言、模块、scope、相对路径、稳定单元 ID、world、caller、起止行列、ordinal、producer 顺序，对各字段的 UTF-8 字节加 8 字节大端长度后计算 SHA-256。内部整数键、候选目标和插入顺序不参与。单元、world、文件必须与 caller 的实际来源一致。

### 现行版本

| 接口 | 版本 |
|---|---|
| daemon | 23 |
| worker | 31 |
| graph model | 8 |
| 图库物理 schema | 24 |
| 图库逻辑 schema | 39 |
| graph semantics | 33 |
| catalog | 13 |
| SDK manifest | 6 |
| 公开投影 | 14 |
| 索引报告 | 7 |
| Java analysis | 21 |
| Java C ABI | 4 |
| javac model | javac-model-v52 |
| compiler batch | 4 |
| Go C ABI | 1 |
| Go analysis | 3 |
| Go Inputs | 1 |
| Go FrozenInputs | 1 |
| TypeScript adapter | inputs9 |
| TypeScript C ABI | 1 |
| TypeScript analysis | 8 |
| TypeScript Inputs | 1 |
| TypeScript FrozenInputs | 2 |

Java adapter 身份为 `anatomist-4a903272-codeana-graph8-analysis21`。protobuf 的 graph 枚举号 6 和 Delivery 字段号 11、13 保留为 reserved。

catalog 13 使用空应用 home 重建。任务登记只保留操作、项目路径及规范化请求的摘要用于查询和幂等，不保存整份请求。daemon 23 在管理回执中返回 `graph_issues`。任务状态 `recovery_pending` 表示发布结果待核实，保留原请求 ID、事件和检查点，`result` 和 `finished` 仍为空。保留旧 home，回退时使用旧版 CLI 和 daemon 与该 home 配对。图库事务保存 revision、活动 checkout、Git 输入证明、完整输入 manifest、正文归档范围及任务回执。公开投影保留稳定符号 ID、正文来源、阶段证据、类型化比较记录和核验引用。索引报告 7 记录归档统计。GRA1 沿用逻辑 schema 39。

旧 SDK manifest 要求重建。公共字段为 `version/worker_protocol/graph_model_version/adapter/graph_schema/graph_encoding/os/arch/files`，`backend` 为类型化对象：

| 身份 | 专属字段 |
|---|---|
| `backend.kind=java` | analysis_request、compiler_batch_protocol、java_model、target_java、compiler_bridges、runtime |
| `backend.runtime.kind=native` | abi、gc、build_mode；缺 GC 不默认 Serial/G1 |
| `backend.runtime.kind=jvm` | 不接受 Native 的 GC/ABI 字段 |
| `backend.kind=go` | abi、analysis_request、go_version、analysis_proto_sha256。GOF1 私有事实经独立 Rust worker 校验，公共交付沿用 GRA1。 |
| `backend.kind=typescript` | 独立 abi/analysis_request、upstream_commit、typescript_commit、compiler_version、Go 与构建参数、标准库及 header/analysis proto/graph proto SHA；不接受 Java 字段 |

已知身份缺字段、未知变体/字段、重复 JSON 键均拒绝，包括 files/标准库及开放元数据中的键。SDK JSON 最多 1 MiB、65536 个值/键节点、128 层；Rust 在构造类型化 SDK 对象前用 serde 流式预检。额外 producer 元数据只放 `producer_metadata`，不选择执行后端。doctor 的 `java_sdk_state` 区分 missing/invalid/present_unverified，后者只验证元数据，不把未核实文件摘要写成 SDK 已就绪；错误另列 `java_sdk_error`。

声明提取通过 `Hello.extract_declarations` 协商。请求 `ExtractDeclarations` 只在同一 attempt 的 Hello 后接受。每批 1–128 份源码，ID 唯一。每份结果回传 ID、解析器、版本、错误原因或声明列表，最后一份标记 `last`。未知、重复、缺失 ID 或无效范围使整批证据不可用。声明包含作用域、种类、名称、规范化声明头及其摘要、一基起始行、UTF-8 字节半开范围。该操作不发布图。

公开投影 14 的 `declarations` 保留 `state`、`changes`，增加可选 `before_parser`、`after_parser`、`reason`、`endpoint` 和 `component`。分组和失败处理见[版本对比](modules/versioning.md#对比两个提交)。

SDK 使用 `graph_model_version` 记录模型版本。混装 bundle/worker/ABI 在分析前拒绝。

内部 Rust 状态、操作、端点和错误码使用枚举，protobuf 与 JSON 边界显式映射；这些类型不改变线上字段拼写。未知 producer 扩展透传，稳定语义字段类型错误明确拒绝。

C1 内部 javac 模型当前为 v52：每个源码请求附带从现有累计账户预付的 work/nodes/payload 上界，编译器录制器只能消费该范围；响应在声明帧之后交付类型化注释范围、正文、正文到原始源码的分段映射及文档声明语法身份。该内部模型的范围仍是 Java 原始 UTF-16 半开偏移，由 JavaCommentEvidence 在模型关闭前转为 GRA1/public comment 的 UTF-8 偏移。声明所有权来自主 javac 的同一 comment token；不按同名或最近声明推测。核心模型只保存自有记录，不保存编译器对象。注释通过 GRA1 交付给公开查询。

| 内部编码 | 兼容约束 |
|---|---|
| `FactAttributes` | 稳定语义字段有明确类型；`Field<T>` 区分缺失、null 和具体值；未知字段由 `OpaqueMetadata` 透传 |
| 冻结页与任务记录 | 新事件携带当前公开投影版本和类型化 `Record`，renderer 隐藏内部标签 |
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
| 取消 | task-v3 的 CancelTaskReply 含 task_id、disposition。SIGNAL_SENT 只确认信号已发出，NOT_ACTIVE 附带持久 TaskStatus。未知任务报 TASK_NOT_FOUND。 |
| 幂等 | 任务运行期间和结束后 30 天内，同 request ID 和参数返回原任务，同 ID 改参数拒绝 |
| daemon-worker | 独立 FD 上的 u32be 长度前缀 protobuf Envelope；stdout/stderr 不承载协议 |
| 握手 | Hello 核对 worker/model/producer。Discover 显式传入单元、语言及剩余时间，并返回上下文或 BuildAdvice |
| 批次续跑 | `batch-checkpoints-v1` 表示后端支持批次归档。全量 Analyze 可附带当前任务的 `checkpoint_spool`。worker 交付封存批次，daemon 校验并持久化完成记录后确认。 |
| 分析 | Analyze → Begin → 连续 Chunk(seq, rows) → End(chunks,count,checksum) |
| 重规划 | Replan / Failure 终止当前 attempt 的交付；不发布半图 |
| 确认 | daemon 成功提交后发送 PublishAck，worker 回 Acked；确认失败披露 warning、实例不复用，已发布 head 保留 |

Begin/Chunk 是候选数据。worker 校验归档长度、条数、EOF 和 SHA 后发送 End。daemon 独立核对序号、行数、摘要、来源、引用和 coverage。

`FrameReader` 保存前缀和正文进度。启动握手上限 4 KiB，终态、Ack 与 Reuse 控制帧上限 16 KiB，Java FFI 执行期间的 Cancel 上限 1 KiB。业务帧沿用 8 MiB 长度和重复字段检查。取消时流式丢弃后续业务帧，直到读到终态或由 supervisor 回收。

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

G1 的 heap 不是 RSS 上限。目标 Java 8 编译器仍是 JVM 子进程。显式 JVM 诊断后端无自动 fallback。

## 5. 存储与发布

| 对象 | 约束 |
|---|---|
| source_files | 所有图源路径共享；全局 NULL 与空路径分开，边路径独立于源节点 |
| external_targets | fqn/symbol/language/provider 四个 nullable 字段共同构成身份，不能只按名字合并 |
| metadata_values | 原 UTF-8 ≥256 bytes 且重复至少两次才共享；SHA 只是检索提示，完整字节相等才合并 |
| annotation_meta_* | 定义、来源、归属分离；首次位置、归属状态和上游无文件身份规则保持 |
| node_names FTS | external-content 指向 graph_nodes，以 node_pk 连接；逻辑 nodes 视图没有可用 rowid |
| 全量 | 在活动库事务内替换事实，批量导入时暂停非唯一索引和 FTS 触发器，再重建校验 |
| 增量 | 按受影响归属替换，保留未变身份和序号，派生结果按差集更新 |
| 持久化 | 正文对象先安装并同步。图、元数据及提交回执经完整性、外键、FTS 和质量校验后一起提交 |
| 升级 | 旧 catalog 或图库物理格式需要空 home 重建 |

公开查询只读逻辑投影；raw type/binding/syntax 图查询明确不支持。存储实现见 [存储模块](modules/storage.md)。

## 6. 输出、证据与续页

日常操作和 Agent 调查默认使用精简文本。测试和显式脚本可以在叶子命令后追加 `--json`。参数错误、连接失败和流中断可能没有业务回执，此时检查退出码和 stderr。

| 命令 | 行为 |
|---|---|
| `index prepare` | 只准备输入，不提交索引 |
| `index build [--prepare] [--full]` | 默认按需更新，按选项先准备或强制全量 |
| `index resume` / `index activate [--prepare]` | 续跑全量检查点，或完整重建并切换活动目录 |
| `search code` / `search text` / `search comments` | 分别查声明、工作区文本、注释 |
| `relations type` / `relations callable` / `relations runtime` | 类型、可调用声明、运行时实现候选 |
| `query pipeline FILE` / `query batch PLAN.json` | 依赖阶段或独立分支 |
| `report show ID` / `report compare BASE ID` | 查看或比较报告 |
| `storage gc` / `storage recover` | 默认预览，显式 `--apply` 写入 |

页容量为 `--limit`，编码字节上限为 `--max-bytes`，执行期限为 `--timeout` 秒。流水线文件的阶段名和批量计划的 operation 仍使用领域操作标识，例如 `search-code` 与 `call-sites`。

| 投影 14 字段 | 含义 |
|---|---|
| `version`、`operation` | 投影版本与操作标识 |
| `status` | execution、exit_code、assessment、gate、publication、report |
| `context` | revision、producer、可选 manifest、revision_change、stale 及任务或批次上下文 |
| `data` | 普通响应为 records，任务观察为 events，批次为 partial、branches、links |
| `evidence`、`delivery` | 证据完整性与分页交付，续页使用 delivery.cursor |
| `error` | 成功时为 null，失败时为 code 和 message |

批次每个分支独立携带回执及 name，可能附带 next 和 delivery_limit。默认批次退出码 0 也要检查 data.partial。

| 维度 | 含义 |
|---|---|
| execution | 执行成功、失败、超时或取消 |
| assessment / gate | 原质量与当前门禁是否允许发布，互不替代 |
| publication | 是否实际提交 revision；提交后断连/报告失败不能撤销 |
| report | 保存/导出/关闭/失败，与图发布分开 |
| evidence | 覆盖、枚举、工作/深度/输出限制；空结果不能掩盖缺口 |

CLI 默认 text：按文件/所属者共享上下文，声明使用规范签名，连续源码使用可变长度反引号围栏，不逐行加编号；末行 `end` 仅确认本次回执闭合。原文围栏关闭前恰有一个 framing LF，移除该 LF 后保留真实源码的结尾，包括无换行和 CRLF。

Java 成员表达为 `method greet(java.lang.String) -> java.lang.String [public] @范围`，文件与 owner 在共同 header；参数名单列，只有无法由规范签名还原的泛型参数类型才额外保留。不重复 name/display_name/signature/metadata。投影仅删除已知 DTO 的辅助字段，不递归删生产者扩展中的同名键。

watch 按序交付事件，字节预算包含头部、终态和闭合标记。`after_seq` 是观察起点，`last_seq` 是可续接的已交付前缀，`observed_seq` 是已观察的流位置。因预算省略正文时，两者可以不同。重连用 `last_seq`。

watch 逐个检查连续序号，缺失、乱序、未知投影或缺少终态时不给闭合回执，不用 GetTask 终态代替正文。TaskStatus.operation 保存原业务操作，使运行中的 watch 也能选用正确公开投影。任务事件仅使用 Progress／Record／Result，持久终态不包含 protobuf。

| 数据 | 可读期限 | 应用 home 预算及超限行为 |
|---|---|---|
| 任务事件 | 终态后 24 小时，已接入的观察者可完成重放 | 任务区合计 512 MiB。新任务为终态预留空间，额度不足返回 `TASK_RETENTION_BUDGET`。回放结果超额时保存简短终态，报告 `TASK_REPLAY_BUDGET` 或保留原执行错误 |
| 任务回执、request ID 和提交记录 | 活跃期间及终态后 30 天 | 与事件共用任务区。24 小时后 status 返回 `expired` 和原终态，新的 watch 返回 `TASK_EVENTS_EXPIRED`。30 天后 status 返回 `TASK_NOT_FOUND`，request ID 可重新使用 |
| 冻结页 | 创建后 24 小时 | 1 GiB，含按序号寻址的块文件与元数据。无法冻结时返回 `PAGE_RETENTION_BUDGET` 且无 cursor |
| 比较核验引用 | 创建后 24 小时 | 与冻结页共用 1 GiB。额度不足保留候选锚点，输出 `verify-ref: unavailable` |
| 索引报告 | 创建后 30 天 | 256 MiB，计入保存的报告正文。额度不足时报告写入失败，已提交图库仍可查询 |

预算按留存对象计量。活动图库引用归档正文。过期时间在读取时检查，删除由后台分批执行。周期刷新确认未变时，每项目只更新一条最近检查摘要和累计次数。

语义证据、计算边界、执行、门禁、发布、报告与交付状态独立。分页不修改 `evidence.enumeration`；交付 strict 拒绝不覆盖分析门禁或已提交事实。单纯的质量拒绝使用 `QUALITY_GATE_REJECTED`，默认文本报告门禁和证据原因。计算受限时保留 `COMPUTATION_LIMIT`。stdout 放结果/必要观察事件，stderr 放未形成回执的参数/连接/断流错误，不重复打印终态错误。退出码 0 成功、1 错误、2 参数错误、3 strict 拒绝、124 超时、130 取消。

收尾或重启时仅能核实持久提交，保留 `publication=published`、`revision` 和 `manifest`。执行与交付记为 `failed`，质量、门禁与报告为 `unknown`。进程内收尾中断用 `POST_PUBLICATION_INTERRUPTED`，重启恢复用 `DAEMON_RESTARTED`，均退出 1。`No matches.` 仅在语义充分、计算及交付完整时成立。未完成枚举时省略结果总数。

数据入口用 `--detail` 展开详情，用 `--export NEWPATH` 导出。仅在测试和显式自动化脚本中使用 `--json`，该选项只列在长帮助。导出预检先于任务受理。同目录临时文件 fsync 后原子不覆盖发布，stdout 仅返回导出回执。`report show ID --markdown` 必须显式导出。`codeana-export-java-inputs --output` 是准备产物，`--export` 是 CLI 回执。后台与导出和查询 cursor 互斥。

`compare` 使用前台 Query RPC。Git-only 无需 daemon。续页按项目、两个固定 SHA、扫描位置和首屏图版本继续，cursor 继承投影。默认精简文本，`--detail` 展开类型化证据。比较回执可携带 `verify-ref`，用 `compare --verify-ref REF` 打开本 home、同一项目和相同活动图上的核验请求。图无法固定时继续交付 Git 记录。`--path` 匹配任一侧的精确变更路径，可用 `--revision` 校验活动图。定向核验、证据缺口和补查见 [版本与源码](modules/versioning.md)。daemon、task 与 recover 以 home 为范围。

`query pipeline FILE` 读取最多 1 MiB 的 UTF-8 文件。每行一个阶段，忽略空行，最多 16 个阶段。阶段参数由对应查询的帮助列出。后续消费阶段用 `--from entity|caller|callee|site|target|parent` 选取前一阶段支持的端点。search-code、search-comments、overview 和 search-text 只可作首阶段。版本、作用域和分页选项写在外层命令。trace 的 `--target` 以及正文操作的 `--source-mode` 写在对应阶段。CLI 在创建 home、准备输入或连接 daemon 前完成本地语法和参数校验。参数错误写入 stderr 并退出 2。能定位到阶段的错误带物理行号、操作和涉及的选项。文件读取失败写 stderr 并退出 1。


`index` 的输入范围由项目配置和已准备的清单决定。CLI 和 daemon 均拒绝显式传入的 `--scope`、`--module`、`--world`。查询使用区分大小写的 scope。读取批次计划和手工核验请求时，文件 I/O 失败退出 1，格式或参数错误退出 2。

`TaskRequest` 将请求标识、项目、交付和预算放在公共字段，`oneof command` 选择索引、报告、比较、维护或具体查询。工作区文件行范围放在 `ReadCommand.worktree_source`。CLI 通过 `worktree-source-range-v1` 核对 daemon 能力。OutputRecord 携带投影版本和带枚举标签的 Record 编码，Terminal 的 Delivery 保留交付上下文。应用内持久终态采用 TaskResult，在协议边界映射 protobuf。

前台图库查询、文本查询、pipeline、独立批次和续页调用 `Query(QueryInput)`。其 oneof 选取单查询请求或批次计划；CLI 先校验参数，再按相同的模型映射到 protobuf。服务器按序返回最终回执的 `QueryChunk` 和一个带原始总字节数的 `QueryEnd`。块按原始字节寻址，每块至多 256 KiB，超过或等于 1 KiB 且 zstd 压缩更小时使用压缩编码。前台解码总量至多 64 MiB。CLI 校验块偏移、解码长度、终态版本、总长度、原始字节预算及 gRPC 正常闭合，再写 stdout 或原子导出。任务回放属于显式后台任务，前台查询的关联信息通过异步诊断记录。分页 cursor 在冻结页提交后返回。

工作区语义查询固定绑定时已提交的活动图。`--revision R` 校验当前版本。守卫冲突返回 `REVISION_CHANGED`、退出码 1、空记录及期望和当前版本。首次提交前返回 `NO_INDEX`。写入和排空期间 `INDEX_UPDATING` 返回退出码 1 和空记录，可以重试。查询和批次在文本头报告 revision。

工作区语义查询绑定的图已确认与工作区输入有差异时，文本头输出一次 `stale: Workspace changes confirmed. Change scope is unknown.`。该标记和版本一起绑定，空结果和绑定后的预算受限结果沿用所绑定的元数据。冻结页复用首屏元数据。绑定前失败省略标记。字段省略表示目前没有已确认的过期信号。完整的空匹配按实际读取来源指向图库、工作区捕获或归档。关系查询区分索引内确认为零与证据不足时返回零条。

索引终态的 `publication=published` 表示新图已提交，`unchanged` 表示已验证输入等价并复用，`retained` 表示本次没有通过这两项确认。已发布或验证未变的终态带 `result.revision` 和 `result.manifest`。两者对应可读图库的身份和捕获清单摘要，文本回执各显示一次。收尾失败和启动恢复按持久提交事实保留已发布状态及其身份。

查询 cursor 保存投影/排序版本、原请求、项目、格式与详情以及冻结输出和保护引用；只凭 cursor 续页，可调整页大小/字节预算，不能重复 selector/筛选或切换格式。过期或不兼容页显式拒绝，不自动重新执行。普通查询默认每页 100 条、32 KiB。分页器按最终编码计入 header、完整记录、必要状态、cursor 和 end。

pipeline 固定一个 ReadContext。`pipeline --cursor CURSOR` 读取原请求冻结的结果，原规格文件可以删除。默认 `source` 校验工作区正文的索引哈希，默认 `search text` 捕获请求目录正文。`--source-mode archive` 显式读取活动图归档。`--revision` 只守卫活动图。正文回执披露实际来源、图版本、捕获身份和可用的 scope、world、module。

前台 `source --path FILE --lines START:END` 读取显式的工作区文件，路径相对项目根，行号与 `search text` 一致，两端包含。终点可裁到 EOF，起点超界报错。支持未跟踪或被忽略的普通 UTF-8 文件，路径逐级锚定且拒绝符号链接。回执带工作区捕获身份，续页交付冻结的字节。该模式独立于图和项目配置，图版本、语义范围、`--source-mode` 与后台模式不适用。

`resolve` 默认文本交付可复用的公开 ID。`--unique` 歧义时保留 `AMBIGUOUS_SELECTOR`，同时给出最多三个候选 ID。`calls` 和以调用关系结束的 pipeline 在每页内按连续的 caller 和来源文件分组。混合文件和缺少位置的关系逐条展示。现场 ID、UTF-16 坐标、次数和递归标记随完整关系交付。若单条关系超出字节预算，`RECORD_EXCEEDS_OUTPUT_BUDGET` 提示使用 `call-sites` 读取调用现场。前台 `call-sites` 的默认文本合并同 world、文件、caller 的连续标题及同值字段，保留每次调用及其绑定状态。`--detail` 展开证明。组头 `site-fields` 适用于随后同组行，遇到新组头或 world、文件、caller 变化时结束。`trace` 的 `@n` 引用本路径的第 n 个节点。`dispatch` 的 `@pN` 引用本调用组的证据，`proof` 与 `type-proof` 区分角色。`search text` 的 `matches` 可用闭区间表示连续命中。

批次经同一只读 Query RPC，CLI 检查批次和精简投影能力。批次在同一项目与 world 内固定一次 revision，每个分支独占借用该 revision 的只读 SQLite 连接。daemon 按最终输出执行总字节预算。默认生成分支回执时退出 0，即使部分分支失败。能力 `query-batch-v3` 使用 QueryBatchRequest 字段 13 传递命令级 `--strict`。最终交付中任一分支失败、截断或缺失语义或枚举证据，批次就标记 `partial`。严格模式保留原有分支记录，通过 QueryEnd 报告严格拒绝并退出 3。根查询遇到 `REVISION_CHANGED`、`INDEX_UPDATING` 或 `NO_INDEX` 时退出 1，回执给出错误及可用的版本信息。批次无 cursor 和持久任务事件。分支的计算、语义、枚举和交付各自披露，`next` 指示缩小分支。pipeline 显示受限或跳过的阶段，需重试时给计划动作；冻结页仍由 cursor 续读。举例见 [查询模块](modules/query.md#agent-批量查询)。

新查询按业务字段稳定排序，不将整条记录序列化为 JSON 比较。查询记录族顺序为 Fact、Call、Trace、Dispatch、Source、Text、Project、Group、Display；同键保留原顺序与重复次数，可选字段 None 在 Some 之前。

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

导出 XML `maven-inputs-v3` 和 manifest schema 5。旧清单需重新显式导出。模块的 `classpath_status` 按 MAIN / TEST 记录依赖状态，`dependency_failures` 记录缺失坐标、模块、作用域、POM、原因和轮次。清单的 `resolved_classpath` 只在依赖完整时为真。输入摘要始终指向本轮最终 inputs。缺口证明同时绑定 nonce、轮次、metadata、扩展、控制文件和有序模块内容。

worker 31 的 JavaConfig 与 analysis request/result 19 携带冻结的依赖状态及类型化失败信息，旧 bundle 在分析前拒绝。C ABI 4、graph model 8、compiler batch 4。现行图库版本见本页版本表。模块拓扑已捕获与外部 classpath 可用性分别表达；不以缺 jar 否定 reactor 源码上下文。

全局 coverage 使用 `*` 来源；模块级缺口同样影响 semantic evidence，不计作真实源码文件。SQL NULL 来源仍受现有图库 NOT NULL 约束拒绝。增量替换全局降级覆盖与诊断，不随任务次数重复累加；模式切换全量重建。报告新增可选 `analysis_mode/classpath_status`，当前报告必须提供其必需字段。

## 8. Rust 冻结输入与公共行

| 对象 | 契约 |
|---|---|
| `rust-inputs.json` | schema 2；输入策略摘要、辅助文件白名单、截断依赖；工具链版本、crate/依赖图、edition/target/cfg/env、controls/generated SHA256；所有源码路径限制在项目内 |
| `Discover.rust` | 冻结配置文件路径、长度、SHA256 和输出预算；worker 不重新读取项目配置，不执行 Cargo/build.rs/过程宏 |
| `Row.world` | Rust 必填且与捕获 source instance 匹配；Java 保持空值及原公开 ID；coverage/diagnostic 同样按 world 隔离 |
| `SOURCE_STATE` / `ANALYSIS_DEPENDENCY` | 保存 Rust 文件/接口摘要、声明名与文件/符号/查找/宏/impl 环境依赖，随 revision 原子发布 |
| 增量 | 新增、删除及零输出都有 owner replacement；同物理文件全部 world 一起替换，未变 owner 保留 |
| 混合发布 | Rust 和 Java 子任务分别封口；合并后在同一个图库事务校验和提交，任一失败保留上次提交 |

Rust 未绑定调用保留调用点，不伪造目标；只加载项目及一层直接依赖，截断、过滤和主动宏展开禁用均记录 coverage 缺口。strict 在 partial 时拒绝发布。Rust 原始 HIR/Salsa 数据不作为持久化契约。

## 9. 有界记录流与 Rust 增量存储

Rust 单语言由 blocking 记录生成器直接送入 IPC，daemon 复用 `analyze_into` 写私有候选。worker 和 daemon 队列各 4 批、8 MiB 解码数据预算，批次最多 64 行；Rust 生成器通常按 256 KiB 编码数据切批。预算覆盖已接收但尚未消费完的批次；单个合法超大行独占预算，仍受帧/结果上限约束。队列之外还允许一个有界待发送批次及编解码缓冲，因此队列预算不是进程 RSS 上限。

只有独立校验过的 End 才产生内部 `VerifiedEnd`；断流、错序、摘要错误或取消均不可封存候选。队列等待和终态发送可取消；worker 独立读半帧保留的控制流，写阻塞不阻止取消。混合 Java/Rust 使用已验证归档合并，全部成功后进入同一个图库事务。

物理 schema 17 沿用 schema 9 引入的 Rust 路径/world/key 内部整数引用，依赖只存在类型化表中；状态 JSON 不再包含 dependencies。baseline 批量关联重建完整 SourceState，公开 ID、worker 31 和 graph model 8 保持。

## 10. 取消与提交的裁决

一个任务只持有一个 PublicationFence。分析、读者排空和事务准备期间，取消赢得裁决时回滚。进入 COMMIT 后等待 SQLite 的真实结果，并用同一事务中的回执裁决发布。任务收尾前等待存储操作退出。

重复 request ID 在新任务准入前检查规范化参数摘要；重试可在通道饱和或 drain 时读取原任务。不同参数拒绝，新请求无名额时不登记任务。现行版本以本页版本表为准。

## Python 输入与版本

worker 31 的 `Discover.python` 与 Java/Rust 描述符互斥，携带冻结配置文件的路径、SHA-256 和长度。PythonConfig 不改变 Java ABI 或请求版本。Python world 包含显式上下文和根身份顺序；公共位置是一基 UTF-16 列，偏移来自原始 UTF-8 字节。

Python 当前输入 schema 3，仅接受 3；新增根 module、模块元数据和上下文发布范围/缺口。独立导出器仍可用 --pyproject 读取可选静态配置，统一准备默认检查入口根；没有 pyproject 不构成前置条件。adapter v7-comments 与固定后端提交严格核对，旧 worker 拒绝；新 profile 不复用旧结果。诊断仍按实际反向依赖归因，辅助/后端来源和未知影响保留。公共准备清单 schema 3、报告 schema 5 独立版本化，不升级 worker/daemon/GRA1/图库协议。详见 [统一输入准备](modules/inputs.md)。

物理 schema 17 在保持 schema 9 紧凑表结构的基础上扩展 Python 声明约束，逻辑 schema 36。Python 只发布已绑定目标，不按同名函数跨 world/语言补边。未解析调用继承已验证 source 的 language/provider。缺模块即使被源码 ignore 也计入完整性；严格模式拒绝 partial。详见 [Python worker](modules/python-worker.md)。

声明可见性沿用原字符串字段。`package-private` 在编译时归一为 `package`。仅请求 `crate`、`restricted`、`module`、`namespace`、`local` 时要求 `visibility-rust-js-ts-v1`。合法过滤无匹配项时保持原覆盖证据。

查询资源能力标签为 `query-resources-v1`，直接递归投影为 `call-recursion-v1`。Evidence 新增可选 resource_usage；正常输出省略。protobuf 采用新增字段号，daemon/worker/ABI 版本不变。账本快照按根操作写入，不把共享快照相加；冻结记录仅接受当前投影契约。

### 分析期限与 worker 终态

Analyze 携带任务剩余毫秒数。worker 使用本地单调时钟执行检查。Java JSON 与 Go protobuf 保留版本和可验证归档描述符。成功分析以经过校验的 End 结束，未变的 Java 工作器通过 Reuse/Reused 结束，失败通过 Failure 或 supervisor 的进程退出证据呈现。

索引报告记录阶段耗时、上下文、索引产物、故障详情和正文归档统计。查询继续使用自己的执行控制。

## 源码注释契约（C1 已交付，版本以本页开头为准）

C1 的版本与原验收按历史记录解释；当前版本以本页开头及 current-state 为准。注释模型的规则如下，本轮 CLI 展示重构不改变其图协议或已有 SDK 身份。

GRA1 新增 COMMENT=17、COMMENT_LINK=18；保留 reserved 6。两类行必须给出捕获源码的显式 world；注释 ID 由 producer、language、module、scope、world、相对路径、source hash、原始 UTF-8 起止偏移及 kind 的 JSON 数组摘要产生。正文映射、来源范围和声明引用在同一捕获文件/world 内校验；存储不推断语言归属。公开坐标为一基 UTF-16，字节区间为 UTF-8 半开区间，内部整数主键不输出。

`ReadCommand.search_in` 控制名字与注释检索范围。CLI 要求 comment-search-v2；删除 --context-before/--context-after 和 [query.comments]，旧参数／配置明确报错。CommentMatch 仅包含 comment、hits、links，不附带源码窗口；links 只接受 documents/enclosing_callable 和 language_rule。源文件仍按捕获 hash 验证，以计算原始命中范围。

注释查询冻结页采用本页开头列出的公开投影版本。旧投影游标要求重新查询。prepared 清单的 config_sha256 精确匹配原始配置字节，旧例外清单需要重新 index build --prepare。artifact、来源和语义 profile 校验保持。

JavaConfig 必填 target_java（8/17/25），附带 actual_java_version 与 toolchain_aliases。Java 分析请求拒绝缺失或非法的目标版本。SDK manifest 在 Java 后端身份中登记 target_java=[8,17,25]、compiler_bridges 映射及每个文件摘要；缺桥、错误摘要和混装 SDK 拒绝。javac-model-v52、compiler batch 4、C ABI 4 保持；Native 构建 JDK 25 与目标 JDK 分开。语义身份变化时根据索引计划全量重建。

prepared 输入清单当前为 schema 3。单元配置 artifact 仅接受 discovery/languages/modules，不包含根 schema/kind、扫描、资源或报告策略；任务公共策略从项目 TOML 一次归一，由原生单元共享。schema 1/2 明确拒绝并要求 index build --prepare，不提供旧配置视图转换。完整性仍以根配置原始 SHA 和各 artifact 原始字节校验。

worker 31 的 BuildContext 使用必需 unit、source_languages、modules/worlds、semantic_digest、producer 和图能力；后端由 details oneof 的 Java/Rust/Python/TypeScript 变体确定。Java 的目标版本/classpath/JDK/桥、Rust toolchain/adapter、Python 目标/adapter/后端提交与 TS 编译器/提交均进入各自类型化详情，不能由开放元数据选择后端。Discover 必须显式给出 unit 和发布源码语言；daemon 在启动和池复用时核对实例、后端、语言、worlds 及摘要。旧通用 source_version/classpath、缺失/重复详情和重复 unit 在 wire 解码前拒绝。上下文摘要包括稳定实例/语言/模块/world/后端详情，排除源码正文；规范化 SDK 定位等完整 profile 稳定性继续由公共捕获阶段处理。

报告 schema 5 的 contexts 数组保存每个已发现实例的上下文；失败在未发现上下文时为显式空数组。移除单一 context 和伪 multi 后端，schema 3/4 不转换、不补默认值。全局准备状态仍覆盖 FilesOnly 单元；有上下文不等于语义结果已经发布。

GRA1 的 Descriptor/OutputLimits 位于 `contracts::graph_delivery`。`graph-io` 负责归档读取、行队列和摘要校验。Java 从 JSON 解出描述符，公共读取器验证原始归档 SHA。IPC 行流使用 Verifier/Encoder 校验 chunks、count 和 SHA，完全匹配才生成 VerifiedEnd。

IPC 和 FrameReader 位于 `worker-runtime::ipc`，`contracts::frame_admission` 定义帧形状和长度检查。四后端共用 Session，daemon 使用 Receiver 核对冻结身份与结果阶段。Java 内部请求和描述符位于 `java-worker::engine_request`。见 [运行设施](modules/worker-runtime.md)。

R3 的语义 profile 使用核实后的上下文 semantic_digest，Java toolchain.home 作为来源保留而不进入该摘要。Java 依赖摘要保留顺序/内容身份，排除 export receipt；prepared generation、日志和 artifact 定位不进入语义摘要。原始配置/catalog/artifact 完整性校验保持严格。scope=PREPARATION 标识无语义归属的准备完整性文件；只有 profile 完全相等且 module/language 为空、world=files、非辅助来源时，复用比较才忽略其定位/回执变化。其他来源仍比较完整 SourceUnit。当前 DTO/协议字段与版本未改变，旧 profile 因摘要变化走现有全量策略。

捕获阶段的文件系统观察由 config 的 CaptureReader 持有：显式根、逐级 NOFOLLOW、同文件身份读取去重、排序目录/缺失查找和封存复核。不可变 observations 只属于主机任务，不加入语义 profile、worker wire 或图库 schema。根配置、prepared 清单/artifact、Java/Rust/Python 原生清单与控制验证通过 InputReader 接入同一读取器；捕获阶段命中缓存，不再重复读取活文件。外部 Maven 身份只校验 SHA，仍不可升级为内容输入。公共 InputCaptureReader 可接收按单元隔离的 DeclaredLink，核对精确目标、允许根、循环与跳数，并在封存前复核；链接和同路径内容分别保留观察。既有三语言原生清单尚不传入映射，仍拒绝源链接；TS/pnpm 产品接入由 T3 验证。取消由应用任务 token 的只读回调传入；config 不依赖应用层或编译器。

普通/prepared 捕获使用主机内 FrozenUnitView，按 AnalysisUnitId 保存独立 manifest、必要 blob 引用和 ObservationSet。路径操作在配置解析和捕获时均记录实例归属；观察正文共享不可变存储，视图仅通过索引迭代自己的观察。Java 依赖不再因固定 scope 筛选而从 prepared 视图丢失。相同物理根不构成自动合并条件；模块/world/路径及角色仍严格验证。此对象不进入 worker wire、语义 profile 或图库 schema，协议版本保持；执行计划/策略归一仍由 R4 完成。

同一捕获路径有多个实例归属时，Java 既有未填写 world 的行按其显式 module/scope 选择来源，不取路径上的第一个 world。显式非空 world 仍必须精确匹配；无归属、错 module/scope 仍拒绝。仅调整私有候选的来源校验，不修改公开 ID、GRA1 列或物理 schema。

CaptureScope 区分 Task 和 Unit。单元选择自身后端的输入、语言和模块，共享 TaskConfig。普通与 prepared 捕获共用单元构造。RunningUnit 持有输入守卫、冻结视图和会话状态。公共执行器按后端和稳定实例 ID 调度单元，Java/Rust 增量策略只决定自身单元的更新与基线。

revision 的主机元数据新增 `unit_ownership.version=2`：稳定实例、后端、Ready/FilesOnly、发布语言、模块/world/scope、producer、独立语义 profile/输入摘要、完整发布来源与完整输入及其辅助角色。范围从冻结输入取得，包含零输出单元/来源；辅助输入参与输入摘要，但不能取得发布归属。同一 world/path 的发布来源不能归两个单元。storage 在暂存前校验清单，与图和 revision 同一事务持久化。语义增量缺当前归属清单时返回 `UNIT_OWNERSHIP_REBUILD_REQUIRED`，使用 `index build --full` 重建归属。

PlannedUnit 包含 Ready、FilesOnly 和 Removed。Removed 取自旧清单。执行器仅为 Ready 单元启动相应 worker。禁用全部语言可在已有基线上清除旧归属，首次语义索引要求显式启用语言。普通和 prepared 索引使用相同的逐单元执行器，将所有单元更新合并到一个事务。


主机 LaunchSpec 必须携带任务 InputLease。Process 在启动协议前取得文件/spool/scratch 所有权，回收失败或任务 future/runtime 退出时由独立回收登记继续保有。停止确认包含所属进程组全部非僵尸成员退出及 leader 回收，不能仅以发送 SIGKILL 当作完成。有效 Acked 允许健康进程解除任务租约；错误 ACK 不解除。此为主机生命周期实现，不改变 worker 31 / Java ABI 4 或图 schema。现行三语言的 LaunchSpec 装配和 Java rediscover 已集中到 WorkerService 工厂，只能由公共单元 owner 调用；三语言任意单元合并由公共执行器驱动；TypeScript 执行也通过该工厂。

主机按任务固定一次 baseline，暂存用的基线读连接在提交前释放。Receiver 绑定单元冻结 manifest 和 v2 的历史输入：替换 owner 的 kind、producer、world/path 必须匹配，图行的 source、world、module/scope 和语言必须落在当前单元范围内。越界返回 `ANALYSIS_UNIT_SCOPE`，接收状态粘性失败，不能获得 VerifiedEnd；原始传输 SHA 先按原行验证；主机随后只将唯一绑定的隐式 world 显式化，投影另算 SHA，只有原始 End 校验成功且投影计数一致才给出投影的 VerifiedEnd。旧 v1 缺少完整历史输入，必须全量重建，不能推测缺失的辅助来源。

主机内部暂存输入区分 Analysis 与 Reused。后者仅在 worker 交付有效 Reused 回执后请求，不能带新行；存储再检查全局及逐单元语义身份、来源与角色。它保留基线的全局诊断/coverage/字典；普通空 delta 不取得这种保留权限。外部 Begin/End 和 CLI 的既有索引模式编码保持。

暂存、单元基线和活动图库使用 SQLite 标准 VFS。SQL progress handler 检查任务状态。存储层在事务中复核当前 revision、更新图库并校验。

原生 Java/Rust/Python 描述符在普通和 prepared 捕获中统一登记为 PREPARATION；实际构建控制文件仍为 CONTROL。完整性 SHA 校验保持，规范化语义 profile 决定复用。显式原生视图与等价 prepared 输入不因描述符角色不同而重做全量。


TypeScript 私有引擎协议由 `proto/codeana/typescript/v1/analysis.proto` 同源生成 Go/Rust 绑定，C ABI 使用 `codeana_ts_`。Prepare 返回清单描述符，Analyze 返回 TSF1 事实描述符。Rust 校验文件长度、条数、EOF 与 SHA，再用冻结源码计算坐标并组装图行。

TypeScript 私有输入视图必须显式携带 case_sensitive；Directory 的 listing_complete 区分存在观察和完整枚举。analysis proto SHA 不匹配时拒绝装载并要求重建 SDK。Prepare 的 protobuf inventory 只交付身份和观察，不代替 Rust 公共 capture 的内容封存。

TypeScript 准备结果在 worker 内经 inventory wire 准入和显式映射进入 `model::typescript::Inputs`，config 不依赖引擎 protobuf。原生清单与私有 analysis 各自版本化；清单要求显式大小写/目录完整性，内容和上下文分开校验。库、header、标准库及 proto SHA 进入语义身份，SDK 安装位置和准备 generation 不进入身份。CLI prepare provider 与产品 worker 复用公共 capture。

公共 capture 的 Entry 观察保存路径的实际 file/directory/other/缺失类型，封存时复核；Directory 仍专门表示完整枚举。TypeScript 原生上下文分别形成冻结单元，输入正文与发布角色分开，过滤仅影响发布。CLI TS prepare provider 和产品执行使用同一捕获端口。

prepared schema 3 的每个单元必须给出 `backend` 与非空、去重的 `source_languages`。JS 和 TS 共用 compiler context，只有启用的标签可以发布。准备摘要 schema 2 和索引报告使用同一单元形状。


普通与 prepared 索引均使用 TypeScript 的现行 SDK。有序 project references 与封存 compiler 配置核对，引用源码/声明产物为辅助输入，不能由消费者发布；缺声明产物保留失败查找与 unknown，不进行源码重定向。

多份 prepared TypeScript 配置可共用同一脚本 module 策略。每个 compiler context 持有独立的 unit/world、原生输入和冻结视图。同一 module ID 必须有一致的策略与后端。普通单元按 ID 选择冻结 context。

JS/TS 旧式配置可给出多个位置的语义等价原生清单，或由一个位置提供共享清单；先规范化内容，再判上下文冲突。已声明的每份清单仍以原字节捕获认证，清单位置和排版不进入编译器语义身份。普通计划直接使用冻结视图的单元 ID，不再用后端名代替实例；scratch 使用内部短序号目录名。

inputs4 在 Darwin 准备阶段通过只读 FD 保存文件与链接实际拼写，以同一编译器 canonical 规则核对；不同物理条目不能占用同一 canonical 路径。Rust 捕获验证目录条目的精确拼写并封存观察，同字节大小写改名也需重新准备。该策略独立升级 adapter，C ABI / 内部分析 / 输入清单仍为 1。非 Darwin 的不区分大小写路径捕获明确 unsupported，不能从本机验证推定支持。

TypeScript FrozenInputs schema 2 独立于语义 Inputs schema 1：一个已封存单元、完整内容对象引用及实际发布选择。spool 位置不进入语义身份，SDK/实例在读取前核对，缺失内容不从来源路径补读。过滤源在 Go VFS 中降为辅助并清空发布 owner；控制文件保持控制角色。调用方须保留 capture 租约直到 worker 停止。publication_root 明确项目公开路径根。

CLI TypeScript prepare 在原生发现后按文件匹配显式 module/source_roots 和当前 MAIN/TEST scope；最长路径前缀决定 owner，同深度多模块返回 TYPESCRIPT_MODULE_OWNER_CONFLICT。未覆盖文件保留辅助角色并清空 module/scope/world。模块语言选择共享后端，不把 JS/TS Program 拆成两个执行实例；world 仍由 context/module/scope 生成。此为主机清单归一，不改变 SDK、ABI 或 wire。

TypeScript inputs5 允许带 references 的空根 solution。CLI 按编译器返回的配置路径逐上下文准备，最多 256 个上下文，菱形引用只准备一次、循环引用拒绝；solution 自身作为零发布单元保留配置/观察。仅当选择的入口为空根 solution 时展开引用闭包，普通消费者仍只发布自身来源；外部引用源码需单独项目配置，当前跨项目只消费显式依赖声明。schema 3 的 prepared 输入清单允许同一 TS 入口覆盖多个独立单元，其他后端仍要求一份归属；缺配置失败后不切换活动清单。旧 inputs4 SDK 必须重建，TS ABI 1 / analysis 4 / 输入清单 1。公开语义与普通/prepared 产品已接入公共执行器。

跨入口的同 ID TS 上下文须经完整 semantic_digest、发布标签和模式核对才合并，入口/root 归属合并后去重；每份原配置和清单仍认证。不同上下文冲突及全局超过 256 个单元，在切换活动 catalog 前失败。


JS/TS 公开声明 vocabulary 位于 model::typescript::semantics：21 种声明及 public/protected/private/module/namespace/local；新增种类和可见性只放宽 JS/TS 的 SQL 分支。class/interface/enum 保留对应 type_kind，type_alias 等不假装 Java type。每个声明有独立 ID 与来源；合并组、值/类型/namespace 标记、实现状态和 UTF-8 字节区间进入 metadata。重复调用保留原始位置与 ordinal。

TypeScript Analyze 现在只走 semanticGraph：先声明表，再 CONTAINS、引用/导入导出和静态 CALLS。参数/接口签名与实现、辅助外部目标、unknown 分开，selected_declaration 保留重载依据；隐式构造器不补源码实现。两种语言静态查询由显式 LanguagePolicy 选择，CHA/runtime implementations 拒绝，跨标签绑定不裁掉。成员、JSX、注释与诊断按各能力的实际证据生成质量；不支持构造显式 partial。生产 worker 使用公共会话、预算交接、图交付与一次 CAS。

TypeScript Analyze 必须给出规范绝对 publication_root；它是整个 capture 项目根，与 compiler context.root 分开。公开 source 路径相对此根；FrozenInputs 2 同时封存该约定。BuildContext.adapter 为适配器名称加完整 CompilerIdentity 摘要，主机逐字段核对冻结身份；单元 ID 安全字符上限 128 字节。旧 analysis/FrozenInputs 不补默认值。
