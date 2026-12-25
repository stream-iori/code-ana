# 多语言语义准确性与源码取证优化计划

**S0–S5 已实现，五后端 PR 通过，较新版 Apple 工具链已做兼容性验证。** 见[本机验收记录](#本机验收记录)。

索引负责定位符号、调用和跨文件关系，`source` 按需返回可核验的源码片段，Agent 结合上下文判断局部业务逻辑。 六种语言共用 Rust 查询实现，仅在已有语义或坐标有误时修改对应适配器。

```text
call-sites ─┬─ source                         调用表达式
            ├─ source --before 10 --after 5    前后文
            ├─ source --owner                  所属声明
            └─ dispatch → source --from target
                                               候选实现及全部来源
```

不建方法体或局部变量索引，不新增专用 GRA1 行、图库表、覆盖类别或配置。实参、赋值和前序退出通过源码阅读判断。查询期间不解析 AST、不启动编译器。允许破坏性变更，只升级实际受影响的协议和语义版本。

## 实施清单

### S0 固定基线与失败样例

- [x] 固定代码、工具链、SDK、协议、配置和输入摘要。六种语言分别准备本仓最小样例，标明预期调用点、引用、源码范围及已知缺口。
- [x] 通过真实 worker → SQLite → CLI 复现引用漏查、同一行注入点合并和逐调用点证据丢失。保留原始失败回执。JS/TS 同一目标的正文在基线已合并，未复现重复交付。另用两个不同调用点 ID 共享同一范围的单测验证合并。

| 调研线索 | 产品回归要验证的结果 |
|---|---|
| [关系筛选](../crates/query/src/lib.rs)与[存储映射](../crates/storage/src/graph_query.rs)的独立探针显示显式筛选遗漏部分关系 | S1 单查、组合筛选和聚合均保留正确的出现次数 |
| [装配派生 SQL](../crates/storage/src/graph_candidate/derivation.rs) 在内存样例中只保留 8 条候选中的 4 条 | S2 四个注入点各保留两个候选，全量与增量一致 |

### S1 修复引用与调用证据

- [x] 统一 `references`、`overview`、pipeline 和 [compare 定向核验](../crates/application/src/compare/binding.rs) 的引用分类。普通 Git 声明对比继续由 [compare 计划](compare-declaration-refactor-plan.md)负责。
- [x] JS/TS 的 `READS_WRITES` 同时命中 `reads` 和 `writes`，组合查询按一次出现计数。核对已有引用中的复合赋值、自增自减、字段和索引访问，修正错误分类。
- [x] Go 与 JS/TS 的 `USES_TYPE` 命中 `type`。按生产者和语义角色区分 `REFERENCES` 中的类型、反射与普通引用。`all` 包含普通引用，排除调用和继承。
- [x] 保留原始关系、world、坐标与真实次数。逐调用点区分绑定、候选枚举、计算限制和交付截断。未知、动态和零候选现场都保留原因。

### S2 修复 Java 与框架证据

- [x] 区分字段、构造参数和方法参数的注入点身份。派生与复用 `WIRES` 时保留注入点 ID、参数序号、限定符、资源名、文件、完整范围和出现序号。
- [x] 关联接收者字段和注入点。限定符命中作为支持证据，保留其他合法 CHA 候选。XML 属性引用定位所属元素并核验原始文件摘要及范围。
- [x] 用同一行两个字段、同一方法两个同类型参数和两个实现，核对 **4 个注入点、8 条候选**。更换限定符后对照全量和增量，另测 Spring、SOFA 单独及组合开启。
- [x] 从创建现场导航到匿名实现和编译器确认的覆写，保留原构造目标与次数，不据此推断回调执行。绑定、声明常量、构造器委托、Maven、诊断和内存优化由 [javac P0–P6](javac-optimization-plan.md)跟踪。

### S3 增强 source 局部读取

| 命令 | 状态 | 读取范围 |
|---|---|---|
| `source <ID>` | 已有 | 声明或调用现场 |
| `source --path FILE --lines 10:30` | 已有 | 当前工作区指定行 |
| `source <SITE_ID> --before 10 --after 5` | 已实现 | 多行调用起止行及前后整行 |
| `source <SITE_ID> --owner` | 已实现 | 通过现有 caller/parent 关系读取所属声明 |
| `source --from target` | 默认合并相同片段 | 在 pipeline 中合并相同目标片段，保留全部来源 |

- [x] 复用[现有范围和位置换算](../crates/query/src/source.rs)。前后行数分别取 0–100，未指定的一侧为 0，文件边界自动裁剪。行窗口与 `--owner` 互斥，均仅用于调用现场。缺少请求所需的精确范围时报告缺口，不能静默扩成整文件。
- [x] 保留整文件哈希校验、显式归档、累计预算和冻结分页。局部读取只缩小返回范围，本期不改磁盘读取方式。工作区正文与索引不符时拒绝拼接，归档缺失时不替换成当前文件。
- [x] 默认按 revision、world、源码身份与摘要、范围、读取模式合并相同片段。保留所有输入位置、调用点和目标声明，来源随正文冻结。

### S4 扩展批量查询与证据追踪

- [x] 为 `query batch` 增加 `dispatch`、`references`。单查、batch 和 pipeline 共用适用的 source 参数及校验。保留 8 分支上限、单 world、共享预算、失败隔离、请求顺序和严格模式。
- [x] 在 [pipeline](../crates/query/src/pipeline.rs) 合并选择器前保存来源。个别目标未解析、无源码或受限时继续交付其他可用结果，逐现场保留原因和后续动作。根级版本冲突、取消和无效计划沿用现有错误处理。
- [x] 验证 A、B、C 指向同一实现，D 指向另一实现，E 未解析。默认去重后应交付两份正文、四个可追溯来源和 E 的缺口，跨页不丢失。Java 保留 CHA，其他语言沿用各自静态策略。
- [x] 同步 CLI、gRPC、公开投影、帮助和 [Agent 查询指南](../docs/skills/code-ana/SKILL.md)，区分按图版本读取和按路径读取当前工作区。

### S5 只读核验新鲜度与综合验收

- [x] 增加 `doctor --verify-inventory` 和 `doctor --verify-content`，可单独或组合使用。固定已发布 revision，按[输入证明](../crates/config/src/capture/freshness.rs)核对增删、配置、环境及已索引文件摘要。不得修改活动图、隐式准备输入或运行目标构建。
- [x] 分项返回总数、前 20 个路径和截断标记。确认变化返回 `stale` 并保留其他缺口，无法核验返回 `unverified`，全部请求项一致才返回 `verified`。未执行、读取失败、超时和取消均不得算作一致。
- [x] 先验 Java，再逐语言验证下表，最后跑五后端混合工程。共测引用、逐现场证据、局部源码、去重、批量、分页和新鲜度。按后端已有边界对照全量、增量、复用、删除与续跑。
- [x] 覆盖 CRLF、BOM、中文、emoji、Unicode 换行、长方法、多行调用、同路径多 world、哈希不符、归档缺失、预算耗尽和版本切换。

| 语言 | 专项验证 | 新鲜度输入 |
|---|---|---|
| Java | JDK 8/17/25 绑定、匿名实现、Spring/SOFA 和 XML | 源码根、资源、Maven 清单、classpath、工具链 |
| Rust | HIR 引用、trait 未知派发、多 world | crate、feature、cfg 和冻结输入 |
| Python | 动态目标、普通引用、定义与读取 | 包根、`.py`、`.pyi`、`py.typed` 和解析环境 |
| Go | 类型引用、复合读写、接口、go/defer | 模块文件、候选源码、标签、平台和测试变体 |
| JavaScript | 复合读写、动态属性、JS↔TS 调用 | 配置、目录枚举、缺失查找和链接 |
| TypeScript | 类型引用、重载、声明与实现 | tsconfig、项目引用和依赖声明 |

## 验收与回填

- [x] 固定自建输入、预算、工具链与产物，基线和候选各用独立空 home 测一轮。记录查询耗时、源码读取次数、交付字节、进程树峰值内存和索引耗时。按[性能计划](performance-optimization-plan.md)调查回退。
- [x] 同步实际受影响的架构规则、用例登记、覆盖映射、[契约](../docs/contracts.md)和模块说明。定向测试后运行 `just check-style`、`just check-docs`、`just test-preflight EVIDENCE`、`just test-pr BASE EVIDENCE`。
- [ ] 保留原锁，按[实施与验收](../docs/delivery.md)重新运行 `just test-verify BASE EVIDENCE` 并核对结果。
- [x] 每批在 `target/multilang-semantic-evidence/<阶段>/<批次>/` 保留原始失败和复测回执，按实际结果勾选任务。六语言和混合工程分别登记，开发验证不代表正式放行。

| 阶段与提交 | 输入与产物 | 预期与实际 | 回执与剩余风险 |
|---|---|---|---|
| S0 · `1f88fd3` | 合并基线 `4d64811` | 复现 Java 4/8 候选、Go 类型与读写漏查 | `S0/1`，追加旧版与新版对照见 `S0/2` |
| S1 · `7309000`、`2c6d2ea` | Go、JS、TS 自建用例 | 复合读写在组合中只计一次，单次 SQL 取并集 | `S1/1`、`S5/1/product-current`，JS/TS 使用 worker 30 的既有 SDK，当时重建受 clang 版本限制，12 月 25 日已完成重建和复测 |
| S2 · `87892b7`、`6ae26bc`、`2c6d2ea` | Java Native G1 开发包 | 4 点 8 候选，全量与增量一致。限定符只标记匹配 Bean。检查三种扩展开关、匿名覆写、XML 范围和哈希 | `S2.1/1`、`S5/1/xml-product`，多行 XML 漏末字符的原始失败见 `S5/1/stage-matrix2` |
| S3–S4 · `f050fb1`、`ba0add3`、`4fc266c`、`9401a0b` | Java、JS/TS、Rust 查询单测 | 5 个现场，2 份正文、4 份有效来源、1 份缺口。每页 1 行。哈希变化后仍返回未受影响的正文 | `S3/1`、`S4/1`、`S5/1/product-current` |
| S5 · `e7a6cb8`、`2c6d2ea` | 独立 home，六语言及混合工程 | 检查同一版本、正文变化、目录新增、缺口保留与停机只读 | `S5/1/matrix`、`matrix2`、`matrix3`、`doctor`，各语言覆盖范围见下表 |

### 六语言与混合工程

`S0/2` 保存两个版本的协议表、fixture 和生成配置的测试脚本 Git 对象 ID、开发产物及 SDK 摘要。JS/TS、Rust、Python 的对照脚本同时保存输入摘要和 CLI 输出。Rust 使用独立目录导出输入，源码相同，生成清单摘要不同。Java 和 Go 旧版失败见 `S0/1`。

| 范围 | 已执行的定向场景 |
|---|---|
| Java | javac、Spring、SOFA、XML、匿名实现与 Native 开发包 |
| Rust | HIR、world、增量和严格模式。两个 world 共 10 个现场，Counter 引用 0 → 4，`--owner` 返回 main 函数 |
| Python | 推断、复用、严格模式与输入变化。factory 引用 0 → 2。此样例的声明范围只有名称 `exercise`，`--owner` 只返回该名称，正文可用行窗口读取 |
| Go | 包图、接口与 go/defer、类型与复合读写、全量替换、只读核验 |
| JavaScript | 跨语言调用、动态目标、复合读写、来源与缺口。旧版与新版均为两份正文，来源从 0 条增至 5 条 |
| TypeScript | 类型、复合读写、SDK ABI、跨页和批次。与 JS 对照相同，复合读从 0 次到 3 次，组合读写共 4 次 |
| 五后端混合 | 同一发布、复用、全量对照和发布后核验。首次缺 Maven 使 Java 退到文件模式，使用本机 Maven 复测通过 |

### 追加回归

- `1bf4ab2`、`8b2efe5` 增加 javac 8、17、25 及失败路径验证。
- `1d26a43` 修复未解析现场误用其他文件覆盖率提示。初始结果见 `S0/2/newRP` 和 `S5/1/reason-old`。修复后 Rust 的 4 条缺口和 Python 的 1 条缺口均为 `no_candidates`，见 `S0/2/newFixed`。其他文件覆盖信息仍在请求汇总中。
- `S5/1/final-reason` 记录 48 个查询单测与 JS 跨页验证。函数超过 300 行，多行调用前后各取 100 行，带中文、emoji 与 CRLF，拼接所有分页后核对原文。

### 单轮测量

`performance/1` 保存测量脚本、输入与产物摘要、标准输出、诊断流和两份 `result.json`。对 `4d64811` 与 S4–S5 开发产物各执行一次，二进制以回执摘要为准，早于 `2c6d2ea`。Go fixture、独立空 home、1 MiB 交付预算。进程树 RSS 为采样峰值，未计采样间隙的瞬时峰值。

| 观测 | 基线 | 阶段产物 |
|---|---:|---:|
| 索引含准备（ms） | 3393.61 | 2270.33 |
| 现场 / 源码 / pipeline（ms） | 25.19 / 13.55 / 20.18 | 25.78 / 14.26 / 21.43 |
| pipeline 读取 / 哈希 / 命中 | 1 / 1 / 6 | 1 / 1 / 6 |
| pipeline 字节 / 正文字节 | 2213 / 63 | 4847 / 63 |
| 峰值 RSS（KiB） | 180992 | 174880 |

两轮均有 7 份现场片段，阶段产物多了 7 条来源及对应片段 ID。单轮耗时差不能证明稳定性能趋势。后续补充逐现场状态和 SQL 合并，未重测，不能作为最终版本性能放行依据。

### 本机验收记录

以下目录相对 `target/multilang-semantic-evidence/`。依据各后端已有能力分配场景，未逐语言穷举全部组合。开发验证不代表分发或发布验收。

| 范围 | 结果 | 依据 |
|---|---|---|
| 静态检查 | 格式、Clippy、文档、架构、DDL、用例登记通过 | `preflight/3`、`S5/1/final-reason` |
| 五后端 PR，`4d64811` → `1d26a43` | **通过**。751 个 JVM 用例。产品用例实际执行 165 项，复用 2 项。改动行覆盖率 application 92.98%、query 93.59%、storage 97.14%，无未映射文件和产物漂移 | `pr/3/receipt.json`、`pr/3/coverage/changed.json` |
| 早期尝试 | 保留缺 cargo-llvm-cov、已安装 TS SDK 不匹配、测试清单和改动行覆盖不达标等失败记录 | `pr/1`、`pr/2`、`verify/1`、`verify/2` |
| 早期对照，2026-12-25 | 临时更新工具链锁后通过，随后已恢复原锁。43 个步骤全部通过，含 `coverage-go`。五后端产品用例 320 项，实际执行 299 项、复用 21 项，无产物漂移 | `verify/4/receipt.json` |
| 早期综合门禁，`8b2efe5` | **未通过**。PR 覆盖检查已通过，完整回归在 `coverage-go` 重建 TypeScript 适配器时因 `C_COMPILER_VERSION` 中止 | `verify/3/attempts/coverage-go/0001/command.log` |
| 独立产品回归，`8b2efe5` | 五后端 full 组 153 项通过。其后追加的现场原因与长函数测试单独复测 | `suite/1/full/receipt.json`、`S5/1/final-reason` |
| 独立组件，`1d26a43` | 13 项通过，含三轮进程回收、Maven 导出、G1、Java Native 崩溃恢复和七项 TS 组件测试 | `components/1` |
| TypeScript 适配器 Go 测试 | 使用本机编译器、已有生产构建准备的源码和 Go 绑定，核对 overlay、协议和源码摘要后，离线重跑 71 项通过。未生成 SDK | `components/ts-go/log` |

工具链要求为 Apple clang `21.0.0 (clang-2100.4.1.1)` 和 macOS SDK `27.2` 或更高版本，保留原锁文件及摘要。2026-12-25 本机使用 `2100.5.3.3` 和 `27.3` 的对照验证通过。现有脚本仍精确校验版本，不能据此认定所有更高版本都能直接通过门禁。见 [TypeScript worker](../docs/modules/typescript-worker.md)。

## 参考来源

2026-12-24 调研基于 code-ana `a5dca92` 和 Anatomist `5a0b191..dcb4e83`，排除 ATC。仓库参考基线仍为 `4a903272c22083585107e982f2899ed03a280aa2`。移植时逐文件核对提交、SHA 和本地改动，维护[来源清单](../lang-java-adaptor/upstream-sources.json)。

| Anatomist 提交 | 取舍 |
|---|---|
| `0a365aa`、`1b2ae9f` | 诊断、资源及故障边界归 javac 专项 |
| `4b11a1e`、`2f1c92b` | 借鉴逐现场完整性、框架证据、匿名实现导航和清单核验 |
| `09c4385`、`719f894`、`2c1cf14` | 借鉴来源追踪、批量查询和失败隔离 |
| `eaaccc9`、`dcb4e83` | 取局部阅读场景与行窗口，实参和控制结构按需读源码 |
