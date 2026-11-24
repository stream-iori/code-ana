# 设计评审与待决项

**Java 后端固定 javac，目标 Java 8 的 Native/G1 分析、图存储与 Rust 产品链路已实现。以下保留决策编号与历史依据；当前状态以源码和本项目回执为准，参考项目通过不等于本项目通过。**

对齐日期：2026-10-16。版本、最新单轮和未完成门禁见 [当前实现](current-state.md)。

## 1. 从目标倒推设计

```text
Agent 要可信答案
    -> 每条关系能回到源码或配置证据
    -> 空结果必须说明覆盖与计算限制
    -> 多阶段查询必须使用同一版本

支持多语言
    -> 共享事实与查询契约
    -> 解析器、名称解析、框架推导留在语言前端

频繁查询同一项目
    -> 已发布结果独立于分析进程
    -> 常驻 daemon 跨命令复用调度与任务状态
    -> 用实测决定哪些只读资源值得跨请求复用
```

Rust、daemon、SQLite 都是实现选择；正确性首先由输入捕获、事实身份、发布事务和证据约束保证。

## 2. 哪些合理，依据是什么

| 设计 | 判断 | 依据 / 成立条件 |
|---|---|---|
| Rust 编排，语言 worker 分析 | 合理 | 隔离 AST、语言依赖和分析崩溃；Rust 本身不自动带来正确性或提速 |
| Java 内部完成分析后交付 | 已有单轮观测，仍有容量边界 | GRA1 消除了旧 Fact JSON 投影与去重副本；模型/事实视图峰值仍须实测，不能据一次项目宣称容量上限 |
| 保留调用点，再投影方法关系 | 必须保留 | 同一方法对可出现多次；去重关系无法还原调用位置与证据 |
| SQLite 先行 | 合理 | 参考项目有存储、历史和测试经验，本项目已有不可变 revision/CAS 实现；图遍历仍需测批量邻接，不能凭数据库类别决定迁移 |
| daemon 执行整条 pipeline | 合理 | 单条 pipeline 共享固定版本和读上下文。跨请求复用进程级状态、已解析的 revision 元数据及只读图库连接。 |
| 公共模型区分 world / snapshot / profile | 必须保留 | 同文件可能在不同构建上下文中产生不同事实，源码相同不代表语义相同 |
| Java 优先，P2 完善产品能力 | 合理 | 报告、历史、恢复仍需验证；无旧版替换门禁 |
| 多语言模型，Rust 后续实现 | 用户已确定 Java 优先 | P0 保留 language/world 扩展边界；Rust 冻结输入 adapter 已接入，Java fixture 优先的验证顺序保持 |

## 3. 决策登记

用户已确认 javac 唯一后端、服务与 FFI 方向，以及全新产品、建议式构建、显式语言配置、source 读取策略和 Java fixture 优先；具体实现建议与待验证细节分别列出。用户后续决策优先于原提案，编号供模块设计引用。

| ID | 待决问题 | 建议默认方案 | 状态 / 最晚决定点 |
|---|---|---|---|
| D01 | daemon 管理范围 | 每个用户应用 home 对应一个常驻 daemon，内部项目隔离 | 单实例、生命周期与资源边界见 [运行时](modules/runtime.md) |
| D02 | CLI-daemon 通信 | HTTP/2 + protobuf gRPC，.proto 为源；loopback + token | 已落地 tonic；握手版本见公共契约；任务/事件与传输状态分开，规模化背压仍按预算验收 |
| D03 | revision 物理存储 | 不可变 SQLite generation；delta backup，私有候选，catalog CAS | 已落地；图库版本见公共契约；复制和磁盘峰值单独记录，失败保旧版 |
| D04 | Java 容量边界 | 进程树 RSS、heap、解码/结果/暂存分别限额 | fixture 和冻结 iopengw 单轮已验证；正式容量承诺未完成，不把 heap 当 RSS |
| D05 | 基线与重规划 | 固定 revision/profile；归属替换、有界重规划 | 已落地；旧格式要求全量，worker 不读半成品 |
| D06 | 语言查询策略 | Rust 只读逻辑投影与公共事实，Java 层级/CHA 不重跑 javac | 查询/pipeline 与固定图门禁已实现；raw type/binding/syntax 图查询不支持；Rust 冻结输入 adapter 已接入，语义缺口见 Rust worker 模块 |
| D07 | 身份与归属 | 公开 ID/hash/ordinal 与源/module/scope/world/producer 归属 | GRA1 与紧凑布局已验证；内部整数主键不成为公开身份；完整来源覆盖仍有门禁 |
| D08 | 产品与兼容范围 | 全新产品，独立定义 CLI/输出/配置/存储；不做旧版兼容或迁移 | 用户已确认；Anatomist 只提供设计、代码和 fixture 参考 |
| D09 | 目标项目构建 | 读取已有可验证产物；缺失时返回 cwd/argv/目的/预期产物，Agent 或人类自行执行后重试 | 用户已确认；产品不执行 Maven/Gradle/Cargo 编译、build.rs、过程宏或代码生成，不提供 allow 自动执行开关 |
| D10 | 历史与用户数据 | 捕获源码与冻结结果 | 快照与引用按项目隔离（catalog 4）；人工笔记与业务语义标注已移除 |
| D11 | 项目与 world | project/checkout/target 隔离，module/scope/world 固定 | 已实现 Java 模块/MAIN/TEST；Rust feature world 已接入冻结输入；跨语言符号桥仍未实现 |
| D12 | 验收与性能 | 先 Java fixture，后冻结真实项目；Native 不分冷热，性能一轮 | 当前 214.55 s / 233.62 MB 为单轮观测；正式迁移/容量/稳定性能未关闭 |
| D13 | Java 与互操作 | lang-java-adaptor/，Java 25 GraalVM G1 shared library；独立 Rust C ABI host，无 JNI | 已落地 ABI 4；每进程一次 G1 isolate 创建，故障后换进程；Oracle SDK 固定 |
| D14 | 配置 | 显式 languages.<id>.enabled；公共/语言/module/world 分层 | 严格 TOML 已实现；Java auto 需外部 inputs_manifest；Rust schema 不等于 adapter 能力 |
| D15 | source 读取策略 | 普通 source 校验工作区文件 hash，不匹配报错；历史 source 读取冻结内容 | 用户已确认；这是新产品行为选择，与旧版兼容无关 |
| D16 | Java 解析后端 | javac 唯一后端；不引入 JavaParser/SymbolSolver、不建兼容 AST、不做双后端或失败回退 | 用户已确认，2026-09-29 |
| D17 | javac 执行 | 原生库协调目标 Java 8／17／25 子进程，独立模型与桥分别版本化 | 分别构建与冻结三个目标桥，验收范围见[当前实现](current-state.md) |
| D18 | 查询一致性与索引刷新 | 读提交、请求内可重复读、跨请求版本守卫。主动和定时刷新使用同一发布事实 | [已发布证据、版本与新鲜度](principles.md#已发布证据版本与新鲜度) |

## 4. 下一步决策边界

| 待验证项 | 需要的证据 |
|---|---|
| 完整迁移与来源覆盖 | 当前版本模型/绑定/语法、原始测试清单和图差分；不复用旧版本签名 |
| 容量/性能 | 固定预算和输入的单轮数据；内存/磁盘峰值与查询/取消响应，不先给稳定承诺 |
| 跨平台/JDK/Gradle | 实际构建、运行与产品故障门禁；schema 接受不能代替能力 |
| Rust/跨语言 | 真实 adapter + 已声明能力矩阵；不得用 mock 冒充解析器 |
| 查询/运维限制 | 单条 SQLite 语句取消、调度公平性等按实际代码逐项补齐 |

当前直接依据为 [公共契约](contracts.md)、[Java worker](modules/java-worker.md)、[存储](modules/storage.md) 和 [当前实现与验证边界](current-state.md)。

## 5. 常驻 daemon 的查询与诊断

早期单轮显示，混合批次与建库重叠时，读上下文初始化和查询执行都可能增加。连接池复用打开和校验结果，并共享已解析的 revision 元数据。详细日志记录锁等待、真实分支区间和 SQLite 扫描计数。见 [现行单轮回执](current-state.md#前台查询直返与-worker-诊断2026-11-19)。

| 改造 | 当前边界 | 证据 |
|---|---|---|
| 结构化日志 | 常态写摘要，详细环境覆盖 CLI、daemon、分支与后台阶段。ID 自动填写。队列、轮转、异常和覆盖范围有明确边界。 | 普通查询、批次、取消、发布、GC 及日志丢弃均有专项测试。 |
| 常驻读资源 | storage 管理按 home 与 revision 隔离的有界只读池。请求独占借用，归还清理回调和事务。空闲退出、drain 与 stop 共用准入状态。 | 同一 revision 再次查询无需物理打开。两查询槽可并行，GC 保留在途引用并淘汰待删除版本的空闲连接。 |
| 前台查询与后台任务 | 前台直接交付结果与终态，分页仍使用已提交的冻结页。显式后台任务可重放。 | 持有 catalog 写事务时，前台查询仍返回，任务和事件表行数保持。 |
| worker 诊断 | worker 在私有 gRPC 双向流上报，daemon 异步批量写 JSONL。业务通道独立处理分析、取消与结果确认。 | 断开诊断流仍可建库并发布。真实四后端上报与业务 attempt 关联。 |
| 离线排查轮廓 | 仓库脚本按时段、操作和结果提取百分位、资源计数、慢分支与重叠窗口，保留原始文件和行号。 | [日志与脚本入口](modules/operations.md#查询耗时诊断) |

### 仍需实测的瓶颈

若慢查询的 `coord_wait` 持续升高，先按 `publication` 和 `gc` 区间定位对应的持锁者，再评估缩短 GC 锁内扫描。若耗时集中在执行，先取线程 CPU、进程组 RSS 和系统级 I/O、调度采样，再决定是否调整候选写入和建库让行。保持建库单槽和短查询保留槽，比较时记录查询 P95/P99、索引耗时及结果摘要。
