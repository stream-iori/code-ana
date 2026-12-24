# javac 优化与语义增强开发计划

**已接入作用域级 Maven 缺口、故障上下文及大模块分段解码。** 全量进程树峰值下降 9.5%，增量耗时增加 22.7%。单轮结果与限制见[测量记录](../docs/measurements.md)。

## 1. 分工与依据

```text
共用目标 JDK 选择、编译器桥、进程管理和源码坐标转换
  ├─ compare 计划   Git blob → parse → 声明头 → Rust 比较
  └─ 本计划         冻结输入 → parse / analyze → 独立模型 → 事实与证据 → GRA1
                       ↑                           ↓
                 Maven 外部准备             增量、检查点重放、统一发布
```

| 相关计划 | 本清单的边界 |
|---|---|
| [compare 声明对比](compare-declaration-refactor-plan.md) | 由 compare 负责 `ExtractDeclarations`、仅解析声明和移除 tree-sitter。普通声明对比不启动 Maven、不加载项目依赖或签名、不调用 `analyze()`。语义变更另用 `--verify` 核验 |
| [多语言语义准确性与源码取证](multilang-semantic-evidence-plan.md) | S1 统一引用筛选，S2 负责框架证据和匿名实现导航，S3–S4 复用现有坐标和调用关系读取源码、追踪来源。本计划 P0–P6 负责 javac 绑定、声明常量、匿名构造器委托、Maven 输入、诊断和资源优化。两边共用回归样例 |
| [主流程重构 H1](main-flow-refactor-plan.md#h1-java-调用事实) | 沿用目标选择、可信度判定、证据编码的职责划分，复用现有推断状态和预算 |
| [索引内存与断点续跑](index-memory-resume-plan.md) | 复用物理模块 × MAIN/TEST 的调度、批次检查点和故障测试。P5 优化模型驻留、编译输入选择和并发控制 |
| [性能优化](performance-optimization-plan.md) | 复用固定输入、进程树采样、逻辑图对照和回退调查标准。为本次改动另存回执 |

2026-12-22 调研使用 code-ana `78724a8` 和 Anatomist 本地 main `5a0b191`。仓库参考基线仍为 `4a903272c22083585107e982f2899ed03a280aa2`。移植时按文件核对实际来源提交、SHA 和本地改动，保留[既有来源记录](../lang-java-adaptor/upstream-sources.json)。

| Anatomist 线索 | 参考范围 | 已知限制 |
|---|---|---|
| `f641f3c` | 缺类型重载、静态导入、常量与绑定证据、部分 Maven 依赖 | Maven 需适配本仓外部导出和 Rust 校验链路 |
| `4c6e636` | 嵌套 Lambda 参数的具体类型 | 本仓推断逻辑已拆到 `ModeledInference`，需保留候选间的状态隔离 |
| `fe77248` | 测试源码遮蔽、匿名构造器委托 | 仅按相对路径遮蔽会误伤不同包的类型。直接改写构造器目标会改变调用图 |
| 2026-12-24 补查 `0a365aa`、`1b2ae9f` | 诊断分组与预算回归、故障定位、分段解码、受限源码查找、并发控制 | 对照 P4–P6 核验。保留本仓冻结输入、检查点及累计资源账本，性能收益待本仓测量 |

临时 JVM 副本在 JDK 8／17／25 上复现了下列绑定与遮蔽样例。结果用于编写回归测试，尚未验收本仓 Native、CLI、持久化或性能。

## 2. 分阶段任务

联合改造基线为 `a5dca92`。本机证据根为 `target/javac-compare/`，初次失败与后续结果分别保留。

| 阶段 | 实施及证据 |
|---|---|
| S0 输入 | S0/1 的提交、产物摘要和六文件 Git 对比。另用 8、17、25 的 javac 和 javap 复核可编译样例，均调用 `pick(String)`，匿名构造器委托 `Base(String)` |
| S1 绑定 | S1/1 的 original、retest 和 JavaBindingEvidenceIT、LombokJavaModelIT。交换重载顺序均未决，无关静态导入保留唯一候选，嵌套 Lambda 恢复三处 INFERRED |
| S2 协议与解析 | [compare 实施记录](compare-declaration-refactor-plan.md#5-分阶段实施)和[版本表](../docs/contracts.md#现行版本)。Worker 与 SDK 必须成套更新 |
| S3 作用域与详情 | S3/1 的 JavacSignaturePlanIT、DeclarationMetadataContractIT 和 full2。S8/1 的 constant、create-call-sites、invalid-call-sites 保留实际 CLI 详情。TEST 在解析后、分析前按同模块包名及顶层类型过滤 MAIN 声明，冲突保留完整源码重试 |
| S4 | schema 5、maven-inputs-v3。依赖状态、缺口回执、有序依赖和 prepared 模块映射按同一份冻结输入校验 |
| S7a | 诊断分组与展示上限、javac 进度、错误链和限长脱敏 stderr |
| S7b | 分段与共享缓存、累计重读预算、JDK 8 冻结源码查找、加权并发。完整逻辑图摘要匹配，增量耗时单独跟踪 |
| S8 | JVM 自建 fixture 封存、正式 Native/G1 构建证明和五分发包验收入口。macOS arm64 五包及混装通过 |

### P0 固定输入与预期

- [ ] 在[绑定测试](../lang-java-adaptor/java-bridge/src/test/java/com/anatomist/core/javac/JavaBindingEvidenceIT.java)和 [Lombok 模型测试](../lang-java-adaptor/java-bridge/src/test/java/com/anatomist/core/javac/LombokJavaModelIT.java)补齐下表样例。记录原始失败，按源码摘要、调用范围、目标、证据等级和未解析原因逐项对照。
- [x] 对可编译的自建重载与匿名类样例，用匹配 JDK 的 `javac -proc:none` 和 `javap -c -s` 核验描述符与委托链。缺类型样例用正反例约束推断，不能用未解析总数判断准确性。
- [ ] 固定多模块、MAIN/TEST、部分缺包、大文件和大量诊断的自建 fixture。保存工具链、SDK、二进制、配置及预算摘要，按第 3 节采集基线。

### P1 修复调用目标

| 样例 | 原始表现 | 验收预期 |
|---|---|---|
| 交换 `pick(Missing)` 和 `pick(String)` 的声明顺序，用缺失类型 `Missing` 的实参调用 | 一种顺序推断到 `pick(Missing)`，另一种未决 | 两种顺序均未决。只有一个候选且实参与形参指向同一缺失声明时仍可推断 |
| 显式导入 `missing.first.Alpha`，再静态导入无关的 `emptyList` | 本来可恢复的调用丢失 | 同一类型仍可推断，`missing.second.Alpha` 保持未决 |
| `Comparator.comparing(o -> o.getValue().getText())` 与 `Collectors.toMap(c -> c.getText(), …)` | 三处未解析 | 恢复一次 `Map.Entry#getValue()` 和两次 Lombok `Config#getText()`，均为 `INFERRED` |

- [x] 在 [WorkerOverloadEvidence](../lang-java-adaptor/analysis-core/src/worker/java/com/anatomist/worker/WorkerOverloadEvidence.java) 的错误恢复路径交叉检查符号表与源码声明。按所属类型缓存候选，覆盖可变参数、继承不完整和预算耗尽。候选无法证明唯一时保留未解析现场。
- [x] 解析缺失类型名时跳过明确无关的静态导入。同名静态导入、通配导入或冲突导入仍需排除歧义。
- [x] 在 [ModeledInference](../lang-java-adaptor/analysis-core/src/main/java/com/anatomist/extract/ModeledInference.java) 中，仅在候选试探结束且函数式接口参数仍为未绑定类型变量时采纳 javac 的具体参数类型。排除 `Object`、错误类型和仍含未绑定参数的结果。

### P2 源码作用域与查询证据

- [ ] 在 [JavacContexts](../lang-java-adaptor/analysis-core/src/main/java/com/anatomist/core/javac/JavacContexts.java) 和 [JavacSignaturePlan](../lang-java-adaptor/analysis-core/src/main/java/com/anatomist/core/javac/JavacSignaturePlan.java) 统一 TEST 可见性。按同一物理模块内的包和声明二进制名判断遮蔽，同步处理显式源码与 NoCode 声明目录。MAIN 不读 TEST，不能因文件内一个同名类型丢弃其余声明。
- [x] 保留匿名构造器原调用目标及出现次数。仅在 javac 能解析合成构造器中的父构造调用时，附加委托目标证据。用 [DeclarationMetadataContractIT](../lang-java-adaptor/java-bridge/src/test/java/com/anatomist/extract/DeclarationMetadataContractIT.java) 核对重载、匿名类身份和单条调用。
- [x] 仅对 javac 已求值的 `static final` 标量字段，在声明详情暴露 `constant_type` 和文本形式的 `constant_value`。未求值时省略。未绑定调用保留编译器原因并显式标记 `bindingResolved=false`、`evidenceComplete=false`。已绑定但证据不完整的调用仍保留目标。

### P3 保留可信的 Maven 依赖

schema 5 按物理模块与作用域保留可信制品。旧清单须重新显式导出，prepared 项目重新准备。

- [x] 在[外部导出器](../lang-java-adaptor/java-bridge/src/maven-worker/java/dev/codeana/maven/MavenInputsWorker.java)区分依赖图收集失败和个别制品缺失。仅在仲裁结果可信时按原顺序保留可验证的 jar 及 reactor 依赖。无法确认仲裁时只保留已验证的 reactor 关系。
- [x] 扩展 [Rust 导出组装](../crates/application/src/maven_inputs/model.rs)和[清单校验](../crates/config/src/java_inputs.rs)。按物理模块 × scope 记录缺失坐标、POM 和失败原因。有可用外部依赖且存在缺口时报告 `CLASSPATH_PARTIAL`，全部不可用时报告 `CLASSPATH_UNAVAILABLE`。主动选择源码模式单独保留。
- [x] 使普通与 prepared 索引、Worker 请求、Java 分析、coverage 和报告使用同一份冻结状态。普通模式披露缺口，strict 拒绝不完整结果并保留旧图。无效模型、回执损坏、取消和超时不得当作缺包继续分析。
- [x] 将依赖状态、缺失坐标和有序依赖内容身份纳入语义摘要。重新显式导出后，状态变化按现行策略重建 Java 单元，不复用身份不匹配的签名或检查点。索引阶段不启动 Maven。

### P4 降低提取开销并定位故障

- [x] [JavaModelExtractor](../lang-java-adaptor/analysis-core/src/main/java/com/anatomist/extract/JavaModelExtractor.java) 按文件一次分组诊断，避免每个文件扫描全部诊断。保持文件内顺序，无路径诊断只归入首个发布文件。只限制报告展示，记录总数和省略数，绑定判定仍使用完整诊断。
- [x] Worker 失败时关联任务、模块、scope、目标 JDK、编译阶段、当前文件与最后完成文件。保留原始异常链、退出状态和限长脱敏的 stderr 尾部。区分编译器断言、协议损坏、预算超限与取消。

### P5 大模块内存优化

测量 [JavacModelConsumer](../lang-java-adaptor/analysis-core/src/main/java/com/anatomist/core/javac/JavacModelConsumer.java) 收集完整上下文和 [JavaModel](../lang-java-adaptor/analysis-core/src/main/java/com/anatomist/core/java/JavaModel.java) 缓存源码、语法树的开销。本轮采用组合对照，尚无各开关独立性能归因。

- [x] **P5.1 分段解码。** 常驻声明和类型目录，按文件保存语法树与绑定的偏移、长度和摘要。完整校验批次后才交给提取器，重读时复核分段。将结果超过 8 MiB、缓存 64 MiB 且最多 32 个文件作为实验起点。同步约束源码、语法和注释关联缓存，避免其他引用阻止淘汰。
- [x] **P5.2 预算与重放。** 区分当前驻留量和累计工作量，重解码仍计费。模型、声明租约与结果文件覆盖整个消费期，提取完成或失败后释放。独立检查点重放不得依赖已清理的临时文件。
- [x] **P5.3 按需读取依赖源码。** 先验证 JDK 8 Maven 场景。优先使用可信 NoCode 签名，缺签名时只允许 javac 从冻结清单按需查找可按包路径定位的依赖源码。目录枚举和按名读取均受限。同模块、非标准布局及额外顶层声明保留显式输入，冲突沿用一次完整冻结源码重试。
- [x] **P5.4 限制重任务并发。** 将源码体积、文件数和预算纳入现有就绪槽位准入。大上下文可独占执行，小上下文仍按依赖就绪调度。JavacParallelAnalysisIT 对照单路及多路的模型和事实。
- [ ] 单独测量多模块并发权重对排队时间、同一时刻进程树峰值的影响。当前大模块单轮数据不能分离调度策略的影响。

### P6 综合验证与交付

- [x] 按第 3 节逐项核对模型、Native/G1、CLI、增量、续跑、取消及分发。Java 仍只使用 javac，Rust worker 经 C ABI 调用 Java 25 Native 库，目标 JDK 8／17／25 各用匹配桥。禁止 JNI、目标构建、处理器和业务字节码生成。健康进程复用同一 G1 isolate，致命失败或取消后换进程。
- [x] 每批随改动更新语义身份和失效测试。按[现行契约](../docs/contracts.md#现行版本)同步实际受影响的 manifest、Worker、Java 请求、桥、SDK 和公开投影。与 compare 协调共用协议版本，拒绝错配组件。同步来源清单、架构门禁、用例登记、覆盖映射、[Java 模块说明](../docs/modules/java-worker.md)及[配置指南](../docs/configuration.md#maven-依赖失败与源码模式)。

### P7 后续增强评估

- [ ] 评估 JDK 8 下较低 `source`／`target` 级别与平台 API 的差异。记录是否立项及依据，不阻塞 P0–P6。

## 3. 验收与实施记录

| 场景 | 通过条件 |
|---|---|
| 调用与查询 | P1 样例在三个目标 JDK 上一致。编译期常量、未绑定原因、匿名类委托在模型和公开详情中可核对。逐条解释预期变化 |
| MAIN/TEST | 同路径同包能找到 TEST 的 `testOnly()`。同路径不同包时，`other.Dup` 调用 `p.Dup.mainOnly()` 仍指向内部目标。不同路径同声明也能正确遮蔽。NoCode 命中和源码回退结果一致 |
| [Maven 对齐](../tests/java_maven_alignment.py) | 覆盖单 jar 缺失、仅 TEST 缺包、健康兄弟模块、仲裁失败及依赖恢复后再次缺失。无关模块不降级，旧绑定清除，恢复后补齐关系 |
| 图与[检查点](../tests/index_checkpoint_e2e.py) | 同输入全量、增量、续跑对照公开 ID、调用多重集、证据、坐标、注释归属、诊断和 coverage。缓存淘汰后重读一致，覆盖批次落盘前后强杀 |
| 故障与预算 | 大量前置错误不掩盖后续歧义。截断、摘要不符、预算耗尽、超时、取消和崩溃均不发布半图，旧图可读，进程和临时输入可回收 |
| [compare 回归](../tests/branch_compare_e2e.py) | 保持现有 Git 取证能力。声明入口接通后，在无索引、无项目依赖时验证只解析声明，单独核验调用目标 |
| 性能 | 固定自建输入、预算和产物，基线与候选各用独立空 home 测一轮，Native 不分冷热。记录全量、无改动和单文件增量耗时，分阶段统计编译文件数、诊断数、归档字节、重解码次数、暂存盘及宿主与子进程 RSS。按同一时刻求进程树峰值 |

先在 `lang-java-adaptor/` 执行 `sdk env`，回仓库根目录优先跑 `just test-java`。按影响运行 `just test-java-source-audit`、`just test-java-native` 和 `just test-java-release`。每批执行 `just check-style`、`just check-docs`，定向验证后运行 `just test-pr BASE EVIDENCE`。沿用[性能计划](performance-optimization-plan.md)的调查线，非目标阶段耗时回退超过 5% 或串行峰值增长超过 10% 时查证原因。

每批新建 `target/javac-optimization/<阶段>/<批次>/`，保留原始失败和复测回执。完成后勾选对应任务，并在下表追加记录。单轮数据、开发构建和分发回归分别记录，不据此签署正式放行。

| 阶段与提交 | 输入与产物 | 用例及预期 | 实际结果与回执 | 失败与剩余风险 |
|---|---|---|---|---|
| S4 | `target/javac-optimization/S4/1` | 缺包、作用域隔离、仲裁失败、恢复、strict 保留旧图 | Maven 对齐与 12 项 Native 图通过。S8/1 的 collection 和 prepared 另验版本区间失败及 prepared 部分依赖 | 早期命令及失败日志保留 |
| S7a、S7b | `target/javac-optimization/S7b/1` | JDK 8／17／25、分段淘汰重读、截断拒绝、单轮逻辑图对照 | targeted2、baseline、candidate；三个阶段图摘要分别一致 | 大模块增量回退，未独立测各项开关 |
| S8 | `target/javac-optimization/S8/1` | 单平台五包与混装 | `jvm4/seal`、`native-lifecycle`、`relocation2`、`release` 的 receipt.json 通过，见[实测](../docs/measurements.md#macos-arm64-正式分发包) | 首轮组件发现漏计全限定注解，混装预跑遇源文件变化。保留失败目录 |
