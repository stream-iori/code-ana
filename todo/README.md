# 待办导航

仅维护工作清单及执行状态；CLI 主体与兼容删除清单已完成。分析与设计放在 design，验收证据放在 docs/current-state.md 和本地产物中。

| 任务清单 | 工作范围 |
|---|---|
| [六语言分析结果与交付重构总计划](multilang-result-refactor-plan.md) | 待实施。G0–G8 贯通查询、索引、比较、任务、报告和分发。先验证 source 的计算结论不受页预算影响 |
| [查询证据专项](query-evidence-refactor-plan.md) | 纳入总计划。Q01–Q11、T01–T28 负责主体、调用点、来源、读图和分页，随总计划一次切换 |
| [六语言直接调用归属](execution-regions.md) | S0–S3 的实现、版本与验证边界 |
| [多语言语义准确性与源码取证](multilang-semantic-evidence-plan.md) | S0–S5 已实现，五后端 PR 通过，较新版 Apple 工具链已做兼容性验证。引用、装配、局部源码、来源追踪和只读核验见[验收记录](multilang-semantic-evidence-plan.md#本机验收记录) |
| [compare 声明对比与 tree-sitter 移除](compare-declaration-refactor-plan.md) | 五后端已接入，macOS arm64 分发及混装通过。六文件耗时单独跟踪 |
| [javac 优化与语义增强](javac-optimization-plan.md) | 已接入 Maven 部分依赖、故障定位与分段模型。增量耗时和分发证据见实施记录 |
| [可靠性与局部重构](reliability-governance-refactor.md) | 任务、并发、五后端与 Rust 规范，按阶段验收 |
| [稳定性实施与验证](robustness-stability-plan.md) | 发布恢复、共享归档、取消、进程和内存上限 |
| [性能优化](performance-optimization-plan.md) | 索引、查询、物理存储、五后端与任务内并发 |
| [五后端重构](project-refactoring-plan.md) | 测试、输入、CLI、应用服务、存储与五后端逐阶段验收 |
| [Go 接入](go-integration.md) | 模块选包、类型分析、组图、混合发布与验证边界 |
| [主流程简化与职责收敛](main-flow-refactor-plan.md) | 已实施，四后端综合检查通过。见[实施记录](main-flow-refactor-plan.md#14-实施记录)。[Java](main-flow-refactor-plan.md#h1-java-调用事实) · [Rust](main-flow-refactor-plan.md#h2-rust-来源筛选与增量) · [Python](main-flow-refactor-plan.md#h3-python-目标分类与覆盖) · [JS/TS](main-flow-refactor-plan.md#h4-javascript-与-typescript-的绑定和组图) · [混合验收](main-flow-refactor-plan.md#h5-四后端混合验收) |
| [优先重构](refactor.md) | R1 统一公开能力契约 → R2 分离业务结果、公开投影与编码 → R3 收紧操作路由与服务职责 |
| [CLI 实施与验收](cli-implementation-plan.md) | 按 S0–S7 落实输入/help、投影/编码、分页预算、运行控制、回归与交付 |
| [查询与建库重叠性能](query-index-overlap-plan.md) | 暂缓。批次尾延迟、发布与回收持锁、周期刷新的资源竞争 |
| [索引内存与断点续跑](index-memory-resume-plan.md) | 首轮已实现 Java XML、装配查询和公共完整单元续跑。后续取证 Java 单元内部和其他后端的容量热点 |

分析、设计和验收方案统一放在 [design/](../design/README.md)。

[删除兼容清单](remove-legacy.md)。
