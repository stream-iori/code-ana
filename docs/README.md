# code-ana 文档导航

先读 [当前实现与验证边界](current-state.md)，再查架构、契约和模块。现行版本见 [公共契约](contracts.md#现行版本)，本机测量回执按其产物解释。

```text
当前实现 → 架构 / 契约 → 配置 / 模块 → 验证与分发
```

| 现行指南 | 内容 |
|---|---|
| [当前实现](current-state.md) | 现行版本、升级、任务语义和未完成范围 |
| [历史测量与验收回执](measurements.md) | 每次测量的输入、版本、产物、结果和适用范围 |
| [总体架构](architecture.md) / [公共契约](contracts.md) | 进程、身份、GRA1、取消和发布边界 |
| [Rust 代码规范](rust-style.md) | 模块组织、类型、错误、并发和 unsafe 审查 |
| [设计原则](principles.md) | 已发布证据、版本、新鲜度与 Agent 的判断方式 |
| [Agent skill](skills/code-ana/SKILL.md) | 分支对比、语义核验与工作区过期处理 |
| [配置](configuration.md) | 显式语言、外部 Maven metadata、预算和优先级 |
| [Go 解析与分发](modules/go-worker.md) | 纯 Go 模块、离线准备、测试变体、静态调用与分发验证 |
| [统一输入准备](modules/inputs.md) | index build --prepare、多独立工作区、Python 环境、降级和全局报告 |
| [Java fixture](examples/java-fixture-config.toml) / [用户配置](examples/user-config.toml) | 目标 Java 8 与本机工具链；使用前替换真实路径 |
| [本仓 dogfood 配置](examples/codeana-dogfood.toml) | Rust 双工作区、Python 脚本、Java 25 Maven 适配器的联合索引 |
| [完整配置 schema 示例](config.toml) | 混合语言请求形状；Rust 需外部导出的冻结输入 |
| [CLI / daemon](modules/runtime.md) / [索引](modules/indexing.md) | 任务、调度、冻结输入和增量 |
| [Java worker](modules/java-worker.md) / [Rust worker](modules/rust-worker.md) | Java 与 Rust 分析链路、能力限制 |
| [Python worker](modules/python-worker.md) | 显式冻结输入、Pyrefly、两个 Cargo workspace、fixture、分发和真实项目验证边界 |
| [TypeScript worker](modules/typescript-worker.md) | 冻结输入、Go 事实协议、Rust 组图与普通/prepared 索引 |
| [worker 运行设施](modules/worker-runtime.md) | IPC 进度、请求状态、终态、FFI owner 与账本交接 |
| [公共图交付](modules/graph-io.md) | GRA1 原始校验、公共行流、队列配额和 VerifiedEnd |
| [存储](modules/storage.md) / [查询](modules/query.md) | 物理 schema 22、逻辑 schema 38、只读投影和 pipeline |
| [版本与源码](modules/versioning.md) / [诊断与报告](modules/operations.md) | 单项目图库、Git 对比、源码校验和报告 |
| [决策登记](design-review.md) / [实施与验收](delivery.md) | 已落实决策、剩余门禁与实际测试入口 |
| [JS/TS 分发](typescript-package.md) | 不可变 SDK 版本、release 包、独立 home 与开发路径恢复 |
| [Rust 回归](rust-first.md) / [Java 分发](java-package.md) | 无 JDK 的 mock 回归与真实 Java 包运行 |

## 维护约定

| 规则 | 做法 |
|---|---|
| 现行文档 | 改代码时同步版本、能力、命令和失败处理。`just check-docs` 核对公共版本表与仓库链接 |
| 内容归属 | 设计约定归架构/契约/模块，当前支持范围归当前实现，已执行的历史测量归测量与验收回执；改造过程由 Git 历史保留，不另建实施记录目录 |
| 清理 | 过期方案与测试直接删除；共享工具先拆出，修正门禁/导入/打包/覆盖映射；测量不重标产物 |
| 参考仓库 | 记录固定 commit、文件 SHA 和改动；同级 Anatomist 链接是研究线索，不能当作当前分支快照 |
| 性能 | Native 不分冷热；本次只测一轮，写清输入、缓存状态、产物与预算 |
| 验收 | 区分开发构建、fixture、真实项目测量和正式放行；不把未完成项写成通过 |

开发约定见 [AGENTS.md](../AGENTS.md)，常用命令以 [justfile](../justfile) 为准。

CLI 的输入/输出、游标、观察和导出契约见 [公共契约](contracts.md) 与 [运行模块](modules/runtime.md)。设计依据保存在 [design](../design/README.md)，执行清单保存在 [todo](../todo/README.md)。
