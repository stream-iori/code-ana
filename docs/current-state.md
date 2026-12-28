# 当前实现与验证边界

对齐日期 2026-12-28。源码为准，历史回执按其提交和产物解释。

| 边界 | 当前实现 | 核查入口 |
|---|---|---|
| 协议 | daemon 22、worker 31、SDK 6、catalog 13、公开投影 14。使用空 home 建库。[历史回执](measurements.md)沿用实测版本。 | [现行版本](contracts.md#现行版本) |
| 直接调用归属 | 六语言按执行区域记录调用。旧图库使用独立空 home 重建，历史验收不覆盖新版本。 | [调用归属与验证](../todo/execution-regions.md) |
| 分支对比 | Git 独立交付文件、重命名及补丁。五个 worker 可在无 daemon、无索引时提取六种语言的声明。 | [对比边界](modules/versioning.md#对比两个提交) |
| 故障隔离 | catalog 记录发布意图与已确认版本。故障项目隔离，待核实任务保留为 `recovery_pending`，暂停共享正文删除。完整构建可按摘要修复正文。 | [图库与归档](modules/storage.md#图库恢复与正文保护) |
| 资源 | 每个 daemon 默认最多 16 个 worker 进程，按任务整组排队。可配置每任务 RSS 阈值，默认关闭。主库、阶段库和检查点不预查磁盘余量。 | [稳定性验证](../todo/robustness-stability-plan.md)、[配置示例](examples/user-config.toml) |
| 服务 | Rust CLI → loopback gRPC → 每应用 home 一个常驻 Rust daemon | `crates/cli/`、`crates/daemon/`、`proto/codeana/v1/task.proto` |
| Go | macOS ARM64，纯 Go 单模块、MAIN/TEST、跨包静态调用与声明差异。五后端混合发布和单元复用已用自建 fixture 验证。 | [接入边界](modules/go-worker.md) |
| 分析 | Rust 独立 worker → C ABI → Java 25 Native Image → 目标 Java 8／17／25 javac 子进程 | `crates/java-worker/`、`lang-java-adaptor/` |
| 后端 | javac 唯一后端；显式 JVM 后端供开发/诊断，无自动回退 | `crates/application/src/java.rs` |
| GC | Oracle GraalVM G1 默认；每进程仅创建一次 isolate，健康任务复用，故障后换进程 | `crates/java-worker/src/native.rs` |
| 输出 | 内部 GRA1 + protobuf Row。CLI 默认文本，比较、批次和前台调用现场默认精简 | `crates/application/src/presentation.rs`、`proto/codeana/v1/task.proto` |
| 单元执行 | 任务内默认串行，可显式配置双路归档分析，统一提交 | [索引编排](modules/indexing.md) |
| 存储 | 每个 Git 项目一份活动 `facts.db`，图、活动目录、证明和回执一起提交 | [存储](modules/storage.md) |
| 查询与诊断 | 前台查询直返并复用已发布 revision 的 SQLite 只读连接。daemon 汇集 worker 诊断，异步写 JSONL，供离线提取排查轮廓。 | [存储](modules/storage.md#只读图库连接)、[诊断](modules/operations.md#查询耗时诊断) |
| 紧凑布局 | 物理 schema 23，整数引用、路径/world/外部目标字典、重复大 metadata 共享、元注解定义/归属分离 | `crates/storage/src/compact-schema.sql`、`compact-meta.sql` |
| 正文归档 | 清单保留分析输入身份，活动图选择性保留正文。按原始 SHA-256 去重，压缩可配置。 | [存储](modules/storage.md#正文归档) |
| 配置 | 显式启用语言。Java plain 使用显式源码根，Maven 可用 `index prepare` 准备 schema 5 清单，按模块与作用域保留可信依赖 | [多语言输入准备](modules/inputs.md) |
| Rust 源码分析 | rust-analyzer 0.0.349 独立 worker；冻结输入、声明/引用/调用、world 与增量替换；sysroot/过程宏/动态派发仍有缺口 | [Rust worker](modules/rust-worker.md) |
| Python 源码分析 | Pyrefly 1.4.0 独立 worker；显式冻结输入、声明/引用/调用、保守增量与多语言发布；动态目标保留未知 | [Python worker](modules/python-worker.md) |
| JS/TS 源码分析 | 固定 typescript-go 封存语义与字节范围，Rust 计算坐标和注释 ID，经公共执行器验证、组图和发布 | [TypeScript worker](modules/typescript-worker.md) |

## 任务和存储

| 入口 | 当前约定 |
|---|---|
| 提交 | 先规范化请求并查重。命中时跳过 Git 和新任务排队，登记事务再次查重 |
| 取消 | `signal_sent` 只确认已通知活动任务。`not_active` 携带持久状态。以 `task status` 或 `task watch` 核实发布结果 |
| 查询 | 任务操作名、状态、结果及最后事件序号来自同一 catalog 快照。catalog 13 保留请求摘要、操作及项目路径 |
| 图库 | 读者固定版本后在协调锁外读取。独立保护候选目录、冻结页和正文回收，图库空页按项目回收 |
| 升级 | 同步更换 CLI 和 daemon，为 catalog 13 指定空应用 home 重新建库。原 home 保留给原版本 |

详见[任务生命周期](modules/runtime.md)、[存储](modules/storage.md)和[工程规范](rust-style.md)。

## 当前支持与验收范围

| 范围 | 本机证据 | 待验证 |
|---|---|---|
| macOS ARM64、Java 8／17／25、Rust、Python、JS/TS、Go | Java fixture、五后端索引、增量与全量图对照、本仓联合索引 | Linux、完整上游语义及来源覆盖 |
| Maven 外部输入、静态框架图、Git 对比、活动工作区转移和发布恢复 | 模块文档及[各阶段回执](measurements.md) | Gradle、完整框架规则、跨语言符号绑定 |
| 容量与分发 | [同批分发验收](delivery.md#macos-arm64-同批分发)和[固定输入单轮证据](measurements.md) | 跨平台放行、容量与稳定性能。正式 Native 以当批 JVM 和发行回执为准 |

历史测试按记录日期、二进制和 SDK 归属。现行协议见 [公共契约](contracts.md#现行版本)。

## 查找历史证据

| 范围 | 对应记录 |
|---|---|
| 多语言与恢复 | [五后端](measurements.md#五后端重构回归2026-12-12) · [Java](measurements.md#java-reactor-内部续跑2026-12-08) · [Python、Rust、JS/TS](measurements.md#pythonrustjsts-单元内部续跑2026-12-10) |
| 空间与并发 | [图库原地更新](measurements.md#工作区图库原地更新) · [跨项目读图](measurements.md#不同项目同时读图) · [前台查询](measurements.md#前台查询直返与-worker-诊断2026-11-19) |
| 专项测量 | [历史三语言注释索引与 C4](measurements.md#历史三语言注释索引c0c4a4a7) · [历史单轮数据](measurements.md#最新单轮结果) |

本轮只使用仓库自建 fixture。开发构建和历史测量均不能作为新版正式放行依据。
