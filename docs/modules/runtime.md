# CLI 与 daemon

显式 drain 立即拒绝新工作，返回时原任务可能仍在运行。stop 和信号触发取消。关闭请求和最后一份活动租约释放时主动唤醒退出检查，锁内检查在途任务和取消登记。空闲超时、断连任务清理继续定时检查。停止或重启遇到正在关闭的监听端口时，按记录的 PID 和启动时间核对原进程退出。

[任务入口](../../crates/application/src/task_runner.rs)串联注册、捕获、执行和终态。准入、捕获、终态写入和 daemon 生命周期分别在 [task_runner 子模块](../../crates/application/src/task_runner/) 内维护。终态只准备一次，写入成功后运行一次清理并通知观察者。重启按提交回执恢复发布状态。

[worker 分析请求](../../crates/application/src/worker/analysis.rs)只允许在首个 Delta 的 Begin 前转为 Full，重试更换 attempt 并沿用原截止时间。流和归档共用校验、背压取消和写入等待逻辑。

> CLI 重构对齐 2026-11-09。现行版本与支持范围见 [当前实现](../current-state.md)；以下验收表是需保持的行为约束，未完成能力单独注明。

daemon 是跨 CLI 命令复用的本机常驻进程。单实例锁以用户应用 home 为单位。CLI 连接、执行并退出，后续命令复用运行中的 daemon。每次重新启动产生独立 generation。空闲退出由[用户配置](../configuration.md)控制。

daemon 在有界入口内调度采集、查询、Git 读取和发布。索引默认每用户同时分析／发布一项，提交采集也单独限为一项。索引空闲时先捕获再返回 TaskAccepted。工作区已有刷新或待回收图库时，排队任务先返回 TaskAccepted，轮到时再捕获，期间可观察或取消。短请求保留执行容量，取消可中断图库 SQLite 语句。

进程内共享调度器、任务登记、存储协调状态、只读图库连接池及符合条件的空闲 Java worker。查询和批次分支分别独占借用一个连接，读上下文释放后归还。批次共享固定 revision 与 GC 引用。预算、取消、游标和事务状态随各自请求管理。

工作区文本搜索在首页捕获当前配置和源码。显式 `--source-mode archive` 时读取归档正文，revision 单独守卫活动图。续页读取冻结分页对象。

**CLI 只表达任务；daemon 管执行、版本句柄和资源。**

D01/D02 使用每应用 home 一个 daemon，tonic gRPC/HTTP/2 + protobuf。有界调度和进程树 RSS 采样的覆盖范围见 [当前实现](../current-state.md)。握手版本见 [公共契约](../contracts.md#现行版本)。

接入 `TaskInput` 经显式映射成为 `TaskCommand`，调度依据命令判断分析与写入许可。任务分别通过 `TaskRegistration` 登记、`TaskReader` 查询和锁定重放、`TaskEventWriter` 写进度、`TaskCompletion` 推进状态。恢复只持有 `TaskRecovery`，与正常提交共享终态写入。状态读取用一条 SQL 同时取得操作、状态、结果和最后事件序号。状态及错误使用枚举，错误分类读取类型化 cause，不拆分错误文案。

[Engine](../../crates/application/src/engine.rs) 装配运行时与执行服务。daemon 使用 `task`、`task_events`、`watch_task` 和 `signal_cancel`。活动取消只访问控制句柄。持久状态在最多 16 个阻塞读取名额内查询，耗尽时返回 `QUEUE_BUDGET`。`TaskWatch` 用 RAII 维护 watcher 计数，断连释放订阅。`IndexService<R>` 通过 `IndexRepository` 管理关联候选类型，取消在进入持久化前、适配器写对象前及 CAS 前检查；提交后失败不回滚 revision。

## 1. 输入、输出与内部组件

| 组件 | 输入 | 输出 / 责任 |
|---|---|---|
| CLI parser | argv / pipeline 文本阶段 | 类型化任务；按本项目契约校验参数 |
| DaemonLocator | 用户、协议版本 | 用户级 endpoint 发现；启动竞争用独占注册控制 |
| GrpcGateway | protobuf 请求和应用握手 | unary 任务控制、server streaming 事件、版本不兼容原因 |
| ConfigResolver | 用户配置 generation、项目配置、明确 CLI overrides | 校验并冻结任务配置和字段来源；语言实际环境解析交给发现阶段 |
| TaskRegistry | 请求 ID、任务阶段 | 可重连任务状态，写操作的提交记录 |
| Scheduler | 项目、任务种类、预算 | 有界队列、执行许可、等待/拒绝原因 |
| WorkerService | 工具链、用户配置 | 创建 Worker，复用健康 Java 进程 |
| WorkerCapacity | 全局进程上限、请求数量 | 每个 daemon 一条 FIFO 队列，整组申请名额 |
| WorkerSession | 就绪单元、取消信号、截止时间 | 每次操作独占剩余名额，绑定任务 RSS，结束时检查预算。历史核验独立运行，共享全局容量 |
| Supervisor | 进程组、启动许可 | 持有已用进程名额，确认回收后释放。空闲 Java 仍占进程名额，解除原任务的 RSS 登记 |
| ResourceManager | 读者、连接、缓存、任务引用 | 预算执行、缓存淘汰、关闭与回收 |

同一应用 home 内以 ProjectKey/CheckoutKey/IndexTarget 隔离。各项目共享调度器和总查询容量，每个请求独占自己的查询状态、连接事务和预算。

当前通过本机 loopback TCP 承载 gRPC/HTTP/2，绑定端口由 daemon 登记到用户级运行目录；发现记录包括 endpoint、进程启动身份与协议版本。仅监听本机，随机 token 校验、0700 home 与 flock 单实例共同限制访问；端口发现不等于访问授权。Unix domain socket 可作为同一 gRPC 服务的本地承载优化，须验证库与平台支持，不能发展出另一套业务消息协议。

CLI 在建连时验证 daemon generation 并取得该连接的能力列表。命令和 pipeline 阶段通过该列表统一检查，重连后以新握手结果为准。daemon 的连接生命周期与任务生命周期独立。RPC 定义、protobuf presence、业务状态与传输状态分离详见 [公共契约的进程协议](../contracts.md#3-cli-daemon-与-worker)。

Java 分析进程内部为 `Rust host -> C ABI/FFI -> GraalVM Java shared library`；daemon 不装载该库。host 负责 isolate/线程和缓冲生命周期，supervisor 负责进程级取消兜底与崩溃恢复。host 与库的内存共同计入一个进程 RSS。D17 已接入目标 Java 8／17／25 javac 子进程。host/原生库拥有内部协议与上下文，supervisor 登记进程启动身份、归属及退出状态。顶层 worker 退出时必须回收所属子进程。启用 RSS 上限时同组子进程计入任务预算，`-Xmx` 约束 Java 堆。
默认使用 Native/G1；显式 JVM 用于开发/诊断：`Rust host -> JVM runner -> 目标 JDK javac`。JVM runner 单独验证 bundle manifest 与各文件 SHA；任务请求、结果及取消标记放在私有目录，Java 消费同一捕获输入/bridge。JVM host 与 javac 的 RSS 均计入 worker 进程树；JVM 堆上限复用 java_native_heap_bytes。后端显式选择，无 JVM/native 自动回退。显式 JVM 的宿主 JDK 25 由 daemon 与 worker 共用路径选择，bin/lib/release 内容摘要进入语义身份，发布前重新验证；路径搬迁不改变内容身份，宿主字节变化阻止旧基线复用。

用户配置管理 daemon 生命周期、worker 总资源上限和本机工具链别名；项目配置管理语言/module/world。首版用户配置经 drain/restart 切换 generation，任务固定生效值；项目无权改变单用户 daemon 的服务设置。具体字段与优先级见 [configuration](../configuration.md)。

## 2. 生命周期

```text
CLI 发现用户 endpoint --不存在--> 竞争启动权 --> 启动
       |                                      |
       +------ gRPC 连接 / Handshake <--------+
                       |
                  SubmitTask 登记
                       |
                  排队 / 执行
                       |
                  WatchTask 事件流
                       |
                  终态 / 输出完成

daemon: starting -> ready -> draining -> stopped
worker: starting -> ready -> analyzing -> frozen -> dumping -> idle / stopped
```

| 退出触发 | 处理 |
|---|---|
| 空闲 | 默认 600 秒，配置为 0 或启用周期刷新时持续驻留。活动计数与进入退出状态在同一个临界区判定。计数覆盖预检、登记、排队、捕获、运行、批次和终态落盘。 |
| `drain` / `restart` | 停止新工作准入，等在途工作收尾。已有任务可查询状态或重接观察。 |
| `stop` / 终止信号 | 停止新工作准入，请求取消，看最终提交状态，再等待任务落盘或批次读者归还。 |


配置周期刷新后，daemon 在每个间隔检查已有活跃图的工作区。同一工作区已有刷新时跳过本轮。Python、JS/TS 声明式输入失效时由任务静态准备，确认输入落后后记录 `stale`，发布或验证未变后清除。每个工作区的成功未变检查更新一条摘要，成功发布和失败保留任务回执。

图库写入前等待活跃读者释放。分页文件的清理由后台重试，留存过期和孤儿正文各在 60 秒循环处理。

工作归零后，gRPC 结束已开始的响应，daemon 关闭空闲 SQLite 连接和 Java worker，记录退出原因并尝试在一秒内刷完诊断队列，最后清理自己 generation 的 `endpoint.json` 并释放单实例锁。强制退出后的任务由下一 generation 按持久化记录恢复。握手不兼容时返回升级提示。

## 3. 并发与预算

| 资源 | 当前机制 / 约束 | 超限行为 |
|---|---|---|
| 同一 IndexTarget 构建 | 串行；发布仍校验 expected revision | 排队或返回冲突，不覆盖较新入口 |
| 仓库维护 / GC | 与版本捕获和引用变更协调 | 等待并重新检查引用 |
| 查询 | 总准入 8，重查与批次根合计最多 4。批次分支从重查执行槽取容量。默认 2 槽，其中 1 槽专供短查。单槽先服务已排队的短查 | 拒绝准入返回 `QUEUE_BUDGET`。使用独立读上下文与查询预算。 |
| 项目间分析 | 全局预算 + 每项目配额 | 公平排队，不允许单项目无限占槽 |
| CPU 密集解析、遍历、SQLite I/O | 使用受限执行池或 worker | 不阻塞接入和取消控制路径 |
| 缓存 | key 含 project/revision/profile/world/query policy；字节有界 | LRU/TTL 淘汰，只影响性能 |
| 输出连接 | 每条观察流有 8 项发送队列。客户端关闭流后释放观察者。 | 观察流长时间背压可拖延 gRPC 结束。CLI 等待原进程退出超时后返回 124，任务事件可按 `after_seq` 续接。 |
| gRPC | 有界消息、流数量、发送队列和 RPC deadline | 不把 HTTP/2 流控视为完整内存限制 |

资源预算需要覆盖 daemon 空闲、索引暂存、查询中间记录、Java/Rust RSS、传输缓冲、磁盘候选和结果缓存；不能只统计 Rust 堆。

Java 默认按预算规划编译上下文并发；显式 java_parallelism 支持 1–8，须通过 host/javac 预约检查。批次接收校验、模型解码、框架提取均有取消检查；不允许长 FFI 或阻塞编译器管道阻断取消入口。严重协议/进程错误结束 attempt，不自动重放。回收阈值需本项目测量，不能照搬参考实现的任务数或堆阈值。

解码按帧限制载荷，冻结页和检查点另有留存上限。RSS 按同一时刻采样进程树，不累加各进程独立峰值。

## 4. 取消、断连与重试

| 时点 | 处理 | 返回语义 |
|---|---|---|
| 队列中 | 移除任务，释放预约 | cancelled，未发布 |
| 分析/传输中 | 协作取消，超时后终止所属 worker/子进程 | cancelled/failed，候选不发布 |
| 校验完成、事务前 | 再检查取消意图 | 未提交可取消 |
| 提交事务中 | 以最终提交记录为准 | 不猜测成功或失败 |
| 提交后 | 保留 revision，可停止可取消的后处理 | published=true，另列报告/清理状态 |
| CLI 断连 | 查询默认取消；索引默认请求取消，已提交结果可重新读取 | 断连不等于回滚；是否允许后台继续由显式请求控制 |
| daemon 崩溃 | 恢复任务日志和 catalog | 已提交任务不重执行；未提交 attempt 标记中断 |

写任务以 `(client request ID, payload hash)` 检查重复；同 ID 不同内容拒绝，同 ID 相同内容返回现有状态。保留窗口过期后不能声称 exactly-once，应返回未知/过期状态并要求重新检查当前 revision。取消后只终止 supervisor 证明归属的进程。

## 5. 验收

| 场景 | 必须观察到 |
|---|---|
| 两 CLI 同时冷启动 | 只有一个兼容服务赢得对应 endpoint |
| 慢查询 + 新发布 | 查询始终读旧版，后续请求读新版 |
| 放大 Java fixture 分析 + 小 fixture 查询 | 查询能按预算获得服务，取消控制可执行 |
| 断连发生在提交后 | 重连返回已发布 revision，不重复构建 |
| worker 崩溃 | daemon 继续处理其他请求，旧 revision 可读 |
| 客户端/worker 不兼容 | 分析开始前明确失败，无产物损坏 |
| protobuf 新旧客户端 | 兼容字段可演进，未知必需能力或破坏性版本明确拒绝 |
| gRPC 流断开 / deadline / 重订阅 | 事件不重复输出，提交结果不丢，写任务不自动重复执行 |

当前默认预算与未完成规模化门禁见 [delivery](../delivery.md) 和 [配置](../configuration.md)。

JVM 回放阶段使用 `jvm_started/jvm_finished`，独立探针超时为 `JVM_TIMEOUT`；native 继续使用自己的阶段和超时代码。两者的 heap 配置仍使用现有 java_native_heap_bytes 字段。

## G1 的恢复边界

Native 默认 G1。一个 worker 进程仅创建一次 isolate，健康任务复用；teardown 后也不进程内重建。终态通过非阻塞 socket 异步等待，不周期 poll；取消/致命失败退出 worker，由 supervisor 启动新进程。缺失/未知 GC manifest 拒绝加载。配置 `limits.max_task_rss_bytes` 后，daemon 每 250 ms 通过一次有界的 `/bin/ps` 快照按任务汇总已登记的活跃进程组 RSS。超限或连续三次测量失败仅取消所属任务。采样可能错过短峰值，已获准的 COMMIT 仍可完成。默认关闭。

## 任务所有权与调度隔离

[会话入口](../../crates/application/src/worker_service/session.rs)统一处理资源准入和结果优先级。采样器供所有会话共享。单任务超限只取消该会话，已提交的发布结果保持有效。

[终态裁决](../../crates/application/src/task_runner/terminal.rs)只执行一次。已完成任务持久化回执后清理，待核实任务登记 `recovery_pending` 并保留检查点。两种状态共用写入重试和观察者唤醒。[任务恢复](../../crates/application/src/task_runner/recovery.rs)只通过任务仓储核对回执。启动时检查全部未完成任务，手动恢复只核对待恢复任务。

`Engine` 装配 TaskService 与操作入口。分析、只读与维护写入的在途额度各为 8。查询槽由 `max_query_tasks` 设置，至少有两槽时保留一槽给短查询。宽搜、深图遍历、较大的交付和后台读任务合计最多 4 个在途。批量请求占一个读准入名额，只有分支领取执行槽。短查、重查和批次分支在等待及持有执行槽时都计入读压力，新的归档分析批次降为单路。候选库工作在有短查询时定期让出执行，图库原地提交保持原子。

`WatchTask` 从 catalog 补读已提交事件，通过任务通知等待后续提交。结果和终态在同一事务落盘，慢消费者通过有界通道背压。断线后用 `after_seq` 续接。

单查、pipeline、批次和比较使用同一前台 `Query` 流在 daemon 渲染并计量回执，交付带偏移的字节块和终态。CLI 在流闭合并通过长度校验后写入结果。查询在捕获、执行、编码和传送期间计入活动，断连传播取消。传送最长等待 10 秒。普通前台和后台查询共用查询预算及冻结页。分支 `compare` 使用前台 Query，续页依据两个固定 Git SHA；显式核验占用分析调度额度。前台查询的摘要经诊断写入器异步保存。

`PublicationFence` 用原子状态在取消和开始提交之间裁决。存储在复制/同步后、catalog 写入前检查屏障；提交开始后的取消不能撤销 revision。提交出错后的 durable commit 检查发生在 join 完成之后。幂等查重使用独立的有界读取名额，先规范化路径和参数并匹配原任务，未命中才申请新任务提交名额和读取 Git 身份。登记事务再次查重；拒绝新请求不会登记 queued 任务。

提交去重、名额预约、任务登记与 TaskControl 安装位于短准入临界区；源码捕获在临界区外执行。初次 SubmitTask 尚在捕获时，重复请求已能取消同一任务。提交中的任务不会被误认为 WatchTask 断连；捕获结束才启动断连计时。

任务运行状态由 TaskService 独立拥有。TaskRunner 只持有任务服务和操作装配器；查询阻塞任务只捕获 QueryService，活动文本任务只捕获 HistoryService。索引接收本任务 TaskContext，超时/取消仍先裁决发布屏障、取消累计账户，再等待工作完成和 worker 回收，最后落终态、释放源码 spool 与队列许可。Engine 不再承载这些状态或跨模块策略实现。

## CLI 投影与运行边界

```text
命令输入契约 → 本地校验 → doctor / daemon 只读探测
                      └→ 原请求恢复/任务准入 → OperationRouter
                                            ├─ QueryService：固定上下文求解
                                            ├─ HistoryService：快照、比较、冻结页
                                            ├─ ReportService
                                            └─ MaintenanceService：GC / recover
类型化 Record / TaskResult ┬→ 前台最终回执字节 → stdout / 原子导出
                         └→ 持久事件 → watch 回放
```

查询核心继续只依赖窄读取接口。任务、发布和引用保护使用既有端口/事务，不随投影改动图库或公开 ID。前台回执和后台事件各自要求有效终态与流闭合。

前台 `compare`、`call-sites` 和批次默认使用精简文本。`compare` 和 `call-sites` 可用 `--detail` 展开。daemon 在发送前按最终字节数收敛记录和关联。CLI 在本地把批次的项目路径转换为绝对路径。

| 命令 | 行为 |
|---|---|
| `daemon start` | 启动本 home 的服务，或确认已有认证实例可用。正在排空时返回 `DAEMON_DRAINING`。 |
| `daemon status` | 只读探测。空 home 报 `stopped`，启动锁已持有且端点未发布时报 `starting`。连接失败、过期端点、认证和协议错误各自披露。 |
| `daemon status --detail` | 显示已认证实例的 generation、PID、可执行文件、构建提交、Cargo profile 和 daemon 协议。历史实例缺少的字段显示 `unknown`。 |
| `daemon drain` | 停止接收新任务，等待现有任务结束 |
| `daemon stop` / `daemon restart` | stop 请求取消，restart 先 drain。用 PID 与进程启动身份核对旧实例退出。停止态下，stop 直接确认，restart 启动实例。 |
| `task status TASK_ID` / `task cancel TASK_ID` | 取消返回 signal_sent 表示已通知活动任务，无需等待 catalog。not_active 附带持久状态。成功退出仅确认请求处理完毕，最终执行与发布结果以 status 或 watch 为准。 |
| `task watch TASK_ID --after-seq N` | 续看 N 之后的任务事件。默认从 0 开始。 |

stop 和 restart 的 `--timeout` 默认 10 秒。未确认旧实例退出时返回 124，保留已知状态。restart 还会核对新 generation。`codeana-cli --version` 显示编译时 Git HEAD、Cargo profile 和 daemon 协议。开发 smoke 使用显式端口检查 gRPC Hello。

应用层的现行启动工厂为 WorkerService::launch：普通和 prepared 的每个 RunningUnit 先拥有冻结输入及 guard，再请求装配 LaunchSpec。Java 健康池 rediscover 也在该工厂内，失败直接返回且不另发 grant；其他后端启动新进程。mock 输入只允许显式 Fixture 且须匹配服务的 fixtures 配置。账户及 scratch 已结束、进程仍健康的 Java 单元可在提交后交给池，owner 随即进入 Released；错误回执或活跃任务不能移交。进程监督、输入租约和停止确认继续由 supervisor 负责。


TypeScript 与既有三后端共用启动工厂、LaunchSpec 和 supervisor。Hello/Discover 严格核对 worker/model、单元、JS/TS 标签、grant 与完整编译器身份。Go 任务每次新进程，Reuse/Reused 后接收主机 Cancel 再退出；Ack 后关闭原生会话并退出。进度记录 inputs / backend_run / archive / transport；doctor 明确标记 SDK 尚需实际索引校验。Go 不加入 Java 健康池。

后台任务先释放执行和刷新许可，再写终态。落盘失败时保留准入名额和原结果，退避重试。续跑索引登记一次性清理动作并持有断点租约。任务回执写入失败时保留该动作，成功后执行一次；清理失败由索引记录告警。终态事件与回放记录在同一事务中提交，周期无变化按任务 ID 只累计一次。关闭时，未写入的任务沿用启动恢复流程。

索引执行上下文通过任务事件写接口报告进度。任务注册、查询、终态确认和启动恢复由任务服务负责。

### 期限与观察流

Git 身份、忽略路径和分支查询遵守同一个任务截止时间和取消信号。异常报告复用已绑定的项目身份。SubmitTask 和 Query 的客户端 RPC 期限预留 2 秒交付时间。观察流单次发送最多等待 10 秒。停机时若 catalog 终态写入仍失败，观察者收到 `TASK_TERMINAL_UNAVAILABLE`、任务 ID 和最后序号，重启后可查询并续读。发布已进入 COMMIT 时等待它结束。
