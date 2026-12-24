# 诊断与报告

JSON 和 Markdown 使用同一份全局报告摘要，索引报告版本见[公共契约](../contracts.md#现行版本)。失败、取消、strict 拒绝也保存可用摘要，最终计数不可得用 `measurements_available=false` 表达。执行诊断单独写 JSONL。输入准备的报告见 [统一输入准备](inputs.md)。


> 对齐 2026-11-24。现行版本与支持范围见 [当前实现](../current-state.md)。

`doctor --verify-inventory` 核对已发布清单、配置、目录与链接等输入证明、外部文件和 Java 工具链。`--verify-content` 按路径核对已索引文件摘要。可组合使用，共用同一 revision、期限和资源预算。核验只连接现有 daemon，不启动 worker、准备输入或写入 stale 标记。没有运行中的 daemon 或缺少可读版本时返回 `unverified`。

`verification` 分项列出检查数、变化和未核验条数、各自前 20 个路径或检查项及截断标志。已知变化优先返回 `stale`，同时保留未完成项。缺少证明、输入已失效导致无法重新捕获等情形返回 `unverified`，只有请求的检查都通过才返回 `verified`。超时和取消可能直接终止请求。

`doctor` 前台读取项目和应用配置，探测 CLI 附近的安装文件。已有 daemon 时通过认证握手确认其状态。`--detail` 展开 daemon 实例和 CLI 检查路径、配置及字段来源。缺清单时显示路径和 `codeana-cli index build --prepare`。Java 版本取自已识别的 SDK 清单。`present_unverified` 表示发现 SDK 元数据，真正的就绪性由索引核验。

报告保存全局诊断计数、分组和可比指标差值。`report compare BASE_REPORT_ID REPORT_ID` 比较兼容的报告。`report show REPORT_ID --markdown --export NEWPATH` 将单份报告写入新路径。真实 javac 诊断进入图与报告。

**执行、质量、门禁、发布和报告是五个独立结果。**

业务语义标注与独立人工笔记已移除；产品不再提供 `annotate` 或读写 `annotations.db`。Java 源码注解与元注解继续通过 `annotations` 和按注解搜索查询。

## 1. 状态模型

| 维度 | 例子 | 不得推导 |
|---|---|---|
| execution | 分析完成 / worker 崩溃 / 取消 | 执行完成不等于门禁通过 |
| assessment | 解析缺口、classpath 缺失、producer 失败 | 放宽 health policy 不会改善质量 |
| gate | 所选策略通过 / 拒绝及 blocking codes | gate 拒绝不等于程序崩溃 |
| publication | 未提交 / 已发布 revision / 冲突 / 保留旧版 | 发布后报告失败不能写成未发布 |
| report | 保存成功 / 写入失败 / 关闭 / 已过期 | 无报告不代表无索引事实 |

对外按本项目独立定义的结构与退出码表达；字段与默认值见现行公共契约。恢复可核实提交，却未必能核实质量/门禁/报告；这些维度保留 unknown，不能从已发布反推成功。

## 2. 组件与接口

| 组件 | 输入 | 输出 |
|---|---|---|
| DiagnosticCollector | producer 诊断事件 | 总量、分组、样例、被省略数量 |
| HealthEvaluator | 原始质量事实、policy | assessment + gate，质量本身不变 |
| doctor | 项目、应用 home 和可用的认证握手 | 当前配置与来源、SDK 就绪性、daemon 实例 |
| ReportStore | 提交身份、阶段状态、计时、诊断 | 版本化全局摘要，不保存文件级诊断明细 |
| ReportReader / compare | 保存的报告 ID | 有界阅读和可比性结果，不重新执行索引 |

报告里的身份必须来自本次提交返回值，不能在输出时重新读取 active head，否则可能描述另一次发布。计时父子阶段有重叠时不直接求和。

### javac 诊断与执行记录

| 记录 | 要求 |
|---|---|
| 原始诊断 | 保留 code、severity、parse/analyze 阶段、模块/world/source、原始 span、消息及重复次数；无位置诊断归上下文 |
| 绑定证据 | 声明选中、局部证据完整、javac/model/source 恢复来源分别呈现；诊断不机械否定所有绑定 |
| 截断 | 样例截断与编译器诊断收集耗尽分开；后者若影响可靠绑定判断应终止，不能宣称零错误或完整 |
| 失败分类 | 源码错误/模型不完整进入 assessment；编译器不可用、协议损坏、解码超限、崩溃进入 execution failure |
| 执行度量 | 进程 generation、task/attempt/context、输入/发布文件数、classpath 顺序、编码/解码量、签名命中和源码回退原因 |
| 时间与内存 | 子进程单调时间仅同一进程内直接比较；堆池峰值之和不当作同时堆峰值；进程树 RSS 同时采样 |

无诊断、处理器未执行、模型可用、成功编译是不同命题；产品 javac 分析不执行注解处理器，也不出具构建成功证明。

## 3. 输出和报告契约

| 行为 | 约束 |
|---|---|
| stdout / stderr | 数据命令使用本项目文本契约；进度/人工诊断走 stderr；quiet 的实际参数以 CLI help 为准 |
| 报告级别 | off 关闭；basic/full 均保存全局摘要；内部调度 ID 不强制公开成 run_id |
| 自动报告 | 采用本项目声明的大小/数量预算；独立于语义事实生命周期 |
| 显式导出 | 新路径、禁止覆盖；不参与自动报告 GC |
| 写报告失败 | 返回失败状态/非零退出；同时保留真实 published revision |
| 报告对比 | project/profile/扫描策略满足可比性；缺基线明确失败 |
| 报告过期/格式不支持 | 明确 unavailable/unsupported，不重跑写操作 |

报告字段、预算和退出码用本项目 fixture 冻结；公开输出以 [本项目契约](../contracts.md) 为准。

## 4. 验收

| 场景 | 期望 |
|---|---|
| 分析完成但门禁拒绝 | assessment 不变，旧 revision 标为 retained |
| 发布成功后报告磁盘写失败 | 非零退出与 published=true 同时可解释 |
| 旧版 basic/full 报告对比 | 能力不兼容时明确拒绝，不重跑分析 |

Maven 自动降级时，导出 warning 与索引/报告的 `analysis_mode=source_only`、`classpath_status=unavailable` 对齐，图中的 `CLASSPATH_UNAVAILABLE` 保留模块、POM、可用坐标和脱敏原因。模块级来源 `*` 的缺口影响 semantic evidence；`--strict` 拒绝保留旧 head，普通发布不代表完整语义。


## 查询耗时诊断

前台查询通过 `Query` 直接返回。`request_end.data.result.transport=direct` 标记 daemon 的直返路径，成功的 CLI `client_end` 确认收到了终态并完成输出。摘要在 daemon 写入器中批量写出。详细模式下，`graph_scan_metrics` 提供 SQLite VM 步数和连接级页缓存未命中，Java 准备分别记录 `java_source_copy`、`java_jdk_hash`、`java_worker_rebind`。worker 的 `worker_report` 以业务 attempt 关联，`worker_diagnostic_loss` 表示独立诊断流的覆盖缺口。

| 开关 | 记录位置 | 内容 |
|---|---|---|
| 默认 | `<app-home>/logs/daemon.jsonl` | daemon 启动、退出、前台查询摘要、拒绝、失败、取消、预算限制、发布、GC 和耗时至少 100 ms 的后台任务或批次 |
| `CODEANA_PERFORMANCE_TIMINGS_DIR` | 同一 daemon 日志，CLI 的 JSONL 走 stderr | 完整的请求阶段、分支、终态观察、连接借用和后端 attempt。daemon 按启动时环境决定是否详细记录。 |

自动启动的 daemon 将启动和写日志异常等简短消息写入 `<app-home>/daemon.log`。结构化事件使用 schema 1，经 1024 条有界队列异步写入，每批最多等待 25 ms，达到 64 条或约 64 KiB 时写出。保留 `daemon.jsonl` 和 `.1` 到 `.3`，每段最多 8 MiB。丢记录时尽可能写 `diagnostic_loss`。磁盘持续写失败时看 stderr，强制退出后用缺失终态和退出记录识别采集缺口。

设置证据目录并用该环境启动 daemon。用相同环境运行日常 CLI，系统自动通过 `trace_id` 串起命令，daemon 同时记录业务 `request_id`、需要持久任务时的 `task_id` 及批次分支。已运行实例需重新启动才会读取新环境。按 generation 和 trace ID 找记录，再用 project、revision、world 核对上下文。日志省略源码、选择器正文和认证 token。

| 维度 | 原始日志 |
|---|---|
| CLI 与任务 | CLI 的 `cli_discovery`、`cli_connect`、`cli_handshake`、`cli_query`、`cli_submit`、`cli_observe` 和 daemon 的 `request_start`、`request_end`、`observation_end` |
| 查询与读锁 | `queue`、`coord_wait`、`coord_hold`、`catalog_open`、`revision_catalog`、`revision_decode`、`pool_wait`、`sqlite_open`、`sqlite_validate`、`reader_metadata`、`graph_scan` 和 `query_execute` |
| 批次与结果 | `branch_end` 独立记录起止、错误码及分支。`delivery_encode`、`persist_events` 和终态记录交付过程。批次各分支按真实重叠区间对照。 |
| 图库与源码 | `connection_pool` 记录命中、打开、归还或关闭。`source_metrics` 记录应用读取字节、SHA-256 次数、位置表准备和缓存命中。 |
| 后台工作 | 捕获、分析、候选、`publication` 及 `gc` 的时间区间。详细模式的 `index_unit_prepare` 记录每个就绪 unit 的输入准备与 worker 握手。发布记录另含协调锁与提交点。`worker_attempt` 记录后端、尝试编号和采样进程组 RSS。 |
| 索引与定时刷新 | `index_refresh_submitted` 关联任务，`index_refresh_skipped` 给出跳过原因，`index_refresh_prepare` 记录准备耗时。详情中的 `index_capture` 记录捕获清单和触发来源。任务终态的 `trigger` 区分 `periodic` 和 `manual`，已提交或验证未变时包含清单摘要。 |
| 索引写入 | `index_capture_timing`、`index_blob_install` 和 `index_blob_wait` 分别记录冻结输入、内容安装和候选完成后等待安装的时间。详细模式的 `blob-install-detail` 有文件同步次数和字节数，暂存和图库提交阶段记录 FTS、调用、装配和索引重建。 |
| 新鲜度与版本守卫 | `index_input_changed` 关联已确认落后的 revision，`evidence` 给出捕获输入、分析上下文或已保存的输入观察证据。 `revision_changed` 记录期望和活动版本。 |
| 查询容量 | `query_admission` 记录短查或重查的准入和占用，`query_execution` 记录执行槽中的短查、重查数量及本次排队耗时。详细模式记录成功准入和执行，默认也记录准入拒绝。 |
| 截止时间和回执 | `task_deadline` 记录耗尽阶段，`post_publication_interrupted` 记录已提交的版本和中断原因，`task_replay_budget` 记录终态缩减。 |
| 回收与留存 | `cleanup_queue` 记录待删除对象数及最早等待，`cleanup_retry` 给出对象、工作区和退避，`cleanup_complete` 确认移除。 `retention` 记录已用字节与清理数量，`retention_budget` 记录拒绝类别、请求字节和容量。 |
| 定时器 | 提交、跳过、失败和确认未变事件带工作区标识，可直接定位只跳过而未创建任务的定时器。 |

`utc_ms` 用于按记录时间过滤。同机单次采集的 `start_ns`、`end_ns` 可对齐并发，`elapsed_us` 用于阶段分布。同步阶段在同一线程上采样时才有 `cpu_ns`。进程组 RSS 峰值来自 worker 启动以来的采样。物理磁盘 I/O 和 OS 调度等待当前为 `null`。应用层读取与图流队列分别计量。

用 daemon 的 `worker_report` 关联 task、unit 和 attempt，再在证据目录按 attempt 找 worker 计时文件。

| 报告 | 阶段 |
|---|---|
| `worker-rust-*.json` | 冻结正文读取与摘要校验、AST 预扫、数据库构造、声明、绑定、记录生成与发送 |
| `worker-python-*.json` | 冻结输入读取与校验、各上下文的 Pyrefly 求解及事实提取、记录生成与发送。发送计时从第一批记录起算。 |
| `worker-typescript-*.json` | Rust 冻结输入加载，Go Program、语义和归档，Rust 校验解码、图投影与发送。Go 计时以任务私有文件传回。 |

跨运行时和异步发送只记录墙钟时间。后端处理可与上下游重叠，父子区间也有包含关系。诊断文件缺失应结合 worker stderr 和 attempt 状态解释。

### 索引容量基线

在构建锁定的 Release CLI、daemon 和对应 worker 后，通过 `python3 scripts/index-capacity.py --case rust --evidence target/index-capacity/new-rust` 运行一次。另有 `python-single`、`python-worlds`、`typescript-single` 和 `typescript-references`。Python 使用 `scripts/build-python.sh --release` 构建独立 worker。JS/TS 用 `CODEANA_TYPESCRIPT_SDK` 指定 SDK。`--probe` 使用同结构的小 fixture，`--fixture PATH` 可在新证据目录沿用已准备好的原始绝对路径。

采样从空 home 提交全量开始，准备与图库比对在计时之外。每 0.5 秒采样 CLI、daemon 及其子进程 RSS，每秒采样 home 内可见文件的逻辑与分配字节。收到候选、提交或任务终态事件后补采；事件写入与采样都有延迟。系统页缓存未控制，匿名临时文件、采样间隔内已回收的内容和漏掉的短进程属于观测缺口。

`receipt.json` 保存同快照总峰值、分进程采样、图库摘要和 worker 计时。worker 报告的 `checkpoints` 是可选的诊断字段，使用本机单调时钟。Rust 的两个计数依次为持有语法树与已提取声明和关系数。Python 求解和提取阶段记录输入模块数，world 封存点记录保留的 world 数和该 world 的模块数。JS/TS 写归档前记录声明数和引用与调用总数。对照峰值时要区分集合计数和实际字节数。

### 抽取排查轮廓

对已索引项目，将 CLI stderr 和 daemon 日志交给仓库脚本。下例的应用 home 已在详细诊断环境下启动。

```sh
export CODEANA_PERFORMANCE_TIMINGS_DIR=/tmp/codeana-timings
target/debug/codeana-cli --home "$APP_HOME" --project "$PROJECT" resolve main \
  2>/tmp/codeana-cli.jsonl
python3 scripts/summarize-diagnostics.py "$APP_HOME" /tmp/codeana-cli.jsonl \
  --operation resolve > /tmp/codeana-profile.json
```

输入支持应用 home、日志目录或指定日志文件。用 `--from` 和 `--to` 限定带时区的 ISO 8601 时间区间。先读 `coverage`，再看 `operations`、`slow_requests`、`failed_requests` 和 `workers`。 `lifecycle` 从原始事件提取查询槽、截止阶段、提交后中断、工作区刷新、回收和留存。即使没有 `request_end`，也能按原始事件排查。CLI 与 daemon 成功耗时各自计算 P50/P95/P99，证据的 `file` 和 `line` 指向原始记录。后台重叠列出同窗事实，耗时归因以锁等待、同步 CPU 或同一请求的资源计数为依据。

### 单轮对照

`python3 tests/query_latency_once.py --evidence NEW_DIR` 保存单轮基线。改造后在同机和相同 SDK 上用新的证据目录加 `--baseline BASELINE/receipt.json`，比较两并发短查询的固定 fixture P95 与建库重叠增幅。命令沿用 `target/debug/codeana-*`，每轮使用独立 home，失败也保存回执。

多后端单轮入口为 `python3 tests/query_latency_once.py --matrix FIXTURES --evidence BASELINE`。改造后复用同一个 `FIXTURES` 绝对路径，另设 `--evidence CANDIDATE --baseline BASELINE/receipt.json`。按 Java Native/G1（JDK 17）、Rust、Python、四后端混合顺序执行，使用同一机器、SDK 和预算。每组从独立空 home 首次发布后查询活动图。记录落盘期间的 `INDEX_UPDATING` 停读，延迟只统计成功的查询。每类至少取得 25 条全程处于写入准入前的建库区间的短查询，按提交顺序取每类前 25 条和独跑对应样本。重叠 P95 增幅上限为 20%。批次、重查询和发布瞬间记录各自的真实重叠样本。

回执保留每条查询的 CLI 和 daemon 时间、公开结果摘要、实际重叠样本、连接及源码计数和原始日志。涉及 worker 宿主改造时，候选命令用 `--allow-worker-host-changes` 明确记录宿主二进制差异，并校验前台直返及各后端的关联上报。SDK 和 fixture 继续按摘要比较。见 [本机单轮回执](../measurements.md#前台查询直返与-worker-诊断2026-11-19)。
