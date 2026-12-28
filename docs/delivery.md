# 实施与验收

对齐日期为 2026-11-26。开发构建、产品回归、真实项目观测与正式验收分别记录。已执行范围、测量口径及原回执路径见 [当前实现](current-state.md)。

## 1. 当前状态

| 已落实 | 仍需完成 |
|---|---|
| Rust CLI/daemon/gRPC、任务与取消、原地图库更新与提交恢复 | 规模化公平性、内核级资源隔离 |
| Java 8／17／25 javac、Java 25 Native/G1、C ABI、NoCode、框架静态图 | Gradle、Linux、完整框架覆盖 |
| GRA1 行交付、紧凑图、单活 catalog、FTS，版本见 [公共契约](contracts.md#现行版本) | 当前版本完整语义和来源覆盖验收 |
| 查询/pipeline、源码、Git 对比与活动工作区转移、报告、GC | 跨语言语义 |
| 冻结 iopengw 单轮观测，逐轮输入和产物见当前实现 | 独占容量/稳定性能承诺；native_accepted/performance_accepted 仍 false |
| 独立 mock、真实 Rust fixture、一层依赖与过滤/预算回归 | 完整 Rust sysroot/过程宏/动态派发；Linux、稳定性能 |

旧版本 complete 回执不能放行新版本。图 fixture 不替代 raw model/AST 门禁；Hello 只证明接入，build-only 只证明构建与其实际运行过的测试。

## 2. 验证入口与顺序

| 本地入口 | 验证范围 |
|---|---|
| 定向开发测试 | Rust 用 `cargo test -p CRATE --locked FILTER`。CLI 和工作区用例先构建原路径产物，再运行对应 Python 文件和 `Class.test_method`。 |
| `just test-preflight EVIDENCE` | 文档、架构、用例登记、门禁自测、DDL、格式检查。无需 JDK。 |
| `just test-local [BASE] [EVIDENCE]` | 日常按改动选测。默认比较 HEAD，省略证据目录时写入 `target/local-时间戳`。无改动时显式指定较早的 BASE。 |
| `just test-fast EVIDENCE` | 文档、架构、DDL、Rust 单测和集成、mock CLI 以及独立 Rust 后端。无需 JDK。 |
| `just test-pr BASE EVIDENCE` | 日常 PR 门禁。纯文档跑文档检查，CLI 参数契约和呈现跑快速组与改动行覆盖，其余代码变更再按影响范围加真实后端冒烟。 |
| `just test-cli-model-e2e --help` | [CLI 模型 E2E](#cli-模型-e2e) 独立运行。日常门禁只跑离线自测，显式加 `--codex` 才启动模型。 |
| `just test-git-worktree` | 真实 Java、Rust、Python、JS/TS、混合 fixture 验证单库激活、Git 两端点和绑定核验。 |
| `just test-full EVIDENCE` | 先跑 Java fixture，再跑局部及产品门禁、真实后端和 prepared、资源与生命周期、覆盖基线。当前完整环境为 macOS ARM64。 |
| `just test-verify BASE EVIDENCE` | 一轮完成 PR 与完整门禁。快速门禁、相同冒烟用例和相同覆盖率采样各执行一次。 |
| `just test-resume EVIDENCE` | 在同一证据目录继续中断或超时的门禁，复用已通过且摘要一致的结果。断言失败后使用新目录复验。 |
| `just test-release EVIDENCE RUST_PACKAGE PYTHON_PACKAGE TS_PACKAGE JAVA_SDK GO_PACKAGE JAVA_PACKAGE` | 运行本轮 release 坐标对应的实际包。Java 使用原 Cargo 路径暂存并恢复，JS/TS 组合使用单独 Java SDK。`JAVA_SDK` 指安装后的 Java bundle 根目录。 |

| Java Native 稳定性专项 | 运行策略 |
|---|---|
| `just test-stability EVIDENCE` | 135 秒，每 12 秒启动一轮，适合检查生命周期。 |
| `just test-stress EVIDENCE` | 300 秒，轮次起点至少相隔 1 秒，给周期刷新预留空闲时间。 |
| `just test-soak EVIDENCE` | 7200 秒，每 12 秒启动一轮。发布前或生命周期大改时按需执行。 |

按场景选择入口。综合门禁已包含预检、PR 和完整回归，稳定性专项单独运行。预检枚举 application、storage、config、model 四个库的 Rust 用例，首次编译可能较慢。登记其他库的 Rust 必测项时同步扩展 `tests/gates/preflight.py` 的库列表。正式门禁仍核对每条必测项的执行结果。

`test-local` 对纯文档只查文档。Worker、调度、任务、归档、图恢复、批量查询及 CLI 参数和呈现按 `tests/gates/local.py` 选择 Rust 单测和 mock 产品用例，跨模块取并集。未映射路径、公共协议或语言适配器改动自动扩大到 PR 门禁，需要对应的工具及 SDK。`receipt.json` 的 `selection` 记录路径、测试组和扩大范围的原因。局部结果用于开发反馈，提交前仍需 PR 或综合门禁。

稳定性专项使用已安装的 Java Native SDK、Java 8 和 17 以及当前开发产物。源码变更后先执行 `cargo build --locked --bin codeana-cli --bin codeana-daemon --bin codeana-java-worker`。每轮使用独立 home 和自建 fixture，持有开发路径锁，核验二进制与 SDK 摘要。三种模式均检查发布、取消、检索、GC、复用、定时刷新、文件描述符和停机后数据库。证据包含 `samples.jsonl`、`receipt.json` 和日志。采样时长不含启动与收尾。原脚本 `--seconds` 仍可自定义时长，标记为 custom。

`BASE` 是 Git commit，比较范围包括暂存、工作区和未跟踪文件。重命名按旧、新路径选择后端。纯文档范围是 `README.md` 和 `docs/` 下的 Markdown。CLI 快速范围是 `crates/cli/src/command_contract.rs` 和 `crates/application/src/presentation.rs`，可与文档一起改动。单后端路径加对应冒烟，公共和未识别路径跑五个后端及混合冒烟。回执的 `pr_selection` 记录每个路径的选择理由及后端。

`EVIDENCE` 是 `target/` 下的新目录，续跑使用首次的目录。运行前退出占用原开发路径的 daemon 和 worker。完整门禁会运行快速门禁中登记为环境专项的 Rust `ignored` 用例。`tests/scenarios.toml` 登记必测 ID，每项必须通过一次，缺项、重复、跳过及工具缺失均返回非零。

`tests/product_cases.txt` 独立列出必测产品 ID、所属组、分片类型和隔离原因。新增、移动或删除用例时同步更新。无后端自测先校验发现清单，再跑 Java fixture。综合门禁的 `product-plan.json` 固定本轮执行与引用关系。PR 检查点按后端逐项选择，同一 fixture 组、隔离策略、运行产物、工具链、源文件、环境和采样配置匹配时，后续阶段复用已封存的通过证据。核对源分片、stdout 日志及覆盖率采样摘要，PR 覆盖率先封存。回执分别记录逻辑用例数、实际执行数与复用数。

Python 产品用例按分片启动独立进程，每片通常至多 8 项，共享模块或类 fixture 的用例同片，并采用组内最严格的调度限制。每片使用独立临时目录、应用 home 和覆盖率采样。历史冒烟固定单路，单独运行冒烟时也适用。其余产品分片默认两路，包括快速组、完整产品矩阵和 Rust／Python 包回归。开发产品分片按历史耗时均衡，经验证的混合后端确定性资源失败用例可以同时运行两个重分片。其余重用例最多同时运行一个，时序、取消、真实崩溃、共享 Maven 写入和固定路径替换继续独占。`CODEANA_TEST_JOBS=1` 可顺序复查。回执记录墙钟耗时、峰值 RSS 和活跃分片峰值。

Rust 覆盖率需要 `cargo-llvm-cov` 与当前工具链的 `llvm-tools-preview`。门禁在 `target/coverage-build/` 复用依赖编译缓存，每轮先清除工作区旧覆盖率对象和采样。产品测试把带覆盖率的产物装入原 `target/debug/codeana-*` 路径，测试后恢复并核对原产物摘要。

macOS ARM64 产品分片为每个 Rust 进程启用 LLVM 连续采样，并在链接时按 16 KiB 对齐覆盖率段。这样取消和崩溃用例强制终止 worker 时，也能保留已经执行的计数。覆盖率汇总仍校验并合并全部原始采样。

Java 使用固定 GraalVM 25 的 JVM fixture 和 JaCoCo 0.8.14，可用 `CODEANA_JAVA8_HOME`、`CODEANA_JAVA17_HOME`、`CODEANA_JAVA25_HOME` 定位目标 JDK。门禁使用两个独立 JVM 执行 `LombokJavaModelIT`、`LocalConstraintTest`、`CallGraphExtractorTest`、`JavaContractIT` 和 `JavaBindingEvidenceIT`。每个 JVM 独立使用 `ANATOMIST_HOME` 与 JaCoCo 采样，最后合并报告。其余类串行。Go 覆盖率使用固定上游和工具链，可用 `CODEANA_TEST_TS_SOURCE`、`CODEANA_TEST_GO_HOME`、`CODEANA_TEST_PROTOC` 指定本地路径，默认取 `target/ts-facts-tools/`。完整门禁还需安装 Native/G1 Java SDK、真实 JS/TS SDK 和 ABI fixture SDK，JS/TS 两个 SDK 分别可通过 `CODEANA_TYPESCRIPT_SDK`、`CODEANA_TEST_TS_FIXTURE_SDK` 指定。

CLI、公共 Rust 模块、语言适配器和 Java JVM 生产模块按改动的可执行行卡 90%，Go 按改动命中的块内语句卡 90%。Rust 的 PR 报告在快速和受影响后端冒烟结束后封存，完整门禁再加入其余采样。报告保留覆盖分子、分母和缺失映射。完整门禁生成各模块基线。

`plan.json` 冻结参数、源码、fixture、SDK、工具链与相关环境摘要。进程级步骤和各分片分别保存尝试编号、日志、回执及原始覆盖率采样。总回执汇总各分片和慢用例，`coverage/java-cases.json` 记录每项 Java 用例的 Surefire 用时。续跑核对已封存的输出和运行产物摘要，回收本轮遗留进程并恢复原路径文件。失败用例保留 CLI 记录、脱敏 daemon JSONL 和可提取的故障轮廓。可以按 trace、task 和 attempt 关联原始证据。见 [诊断](modules/operations.md#抽取排查轮廓)。

JS/TS 分发的异常场景和组合矩阵固定在 `target/typescript-release-runtime/rejections` 与 `target/typescript-release-runtime/matrix` 执行。包内二进制按摘要复用原文件，回执保存在每轮的 `EVIDENCE`。如已有放行的执行目录，可用 `CODEANA_TEST_TS_RELEASE_REJECTIONS` 和 `CODEANA_TEST_TS_RELEASE_MATRIX_RUNTIME` 指定并持续复用。

| 顺序 | 命令 | 验证内容 / 前提 |
|---|---|---|
| 1 Java fixture | just test-java | SDKMAN Java 8、17、25 及固定 GraalVM 25；桥、模型、组件测试 |
| Rust 规范 | just check-style | 主工作区、Python 和 TypeScript 探针全目标 Clippy 与格式，含 unsafe 注释和通配导入检查 |
| 2 Rust 产品 | just test-rust | DDL 生成一致、fmt、workspace、构建、图/文本 E2E、clippy；无 JDK |
| 3 Native/G1 | just test-java-native | 开发构建并安装 SDK、manifest、ABI 生命周期、GRA1 图、真实崩溃 |
| 4 原路径产品组 | just test-java-native-product EVIDENCE | group=graph；需已构建且兼容 bundle，不签完整迁移验收 |
| 5 分发 | just test-java-release | 构建 release、SHA/包检查、图/错误 JDK/自带 fixture；原 Cargo 路径临时 release 后恢复 |
| 6 自建 fixture 综合验收 | 当前功能 fixture、资源与混合分发门禁 | 排除 iopengw；固定自建输入、空应用状态及预算，单轮测量独立记账 |
| 正式构建前置 | `just test-java-jvm-complete EVIDENCE` | 先执行 JVM 组件和图产品全集，再核对运行包、来源、历史、能力分组和源码摘要。完整回执在 `EVIDENCE/seal/receipt.json` |

### macOS arm64 同批分发

准备同一 Worker 版本的 Go 和 JS/TS 正式 SDK，分别设置 `CODEANA_GO_SDK` 和 `CODEANA_TYPESCRIPT_SDK`。每轮使用新的绝对路径。先停止占用开发二进制的进程。

```sh
run="$PWD/target/distribution/round-01"
just test-java-jvm-complete "$run/jvm"
export CODEANA_JVM_ACCEPTANCE_RECEIPT="$run/jvm/seal/receipt.json"
just package-release "$run/packages"
p="$run/packages"
just test-release "$run/release" "$p/rust" "$p/python" "$p/typescript" "$PWD/target/lib/java" "$p/go" "$p/java"
```

封存检查 15 个分组。模型、绑定、分类、发布、查询、代表场景、查询矩阵和生命周期引用组件或图产品实跑明细，数量不重复累加。Native 构建前后核验 JVM 回执，在 `lang-java-adaptor/target/native/jvm-acceptance.json` 绑定回执与 Native 清单摘要。正式分发要求 G1 和 `verified-jvm`，冻结五个包、安装目录、release 可执行文件并核对 SHA。混装从 JS/TS 包取 CLI、daemon 和四个语言宿主，另加 Go 包的 worker、SDK 及独立 Java SDK，验证五后端 prepared 和 Git 声明对比。重跑时保留失败目录。

`./scripts/build-java-native.sh --build-only` 走完整开发构建，默认 G1；不带参数要求有效 `CODEANA_JVM_ACCEPTANCE_RECEIPT`。安装使用 `python3 scripts/install-java-native.py`，检查原路径无活跃进程、校验 SHA、归档旧 SDK 并原子替换。

JVM 图产品门禁同样使用原 `target/debug/codeana-*` 路径；新构建的 bundle 校验后安装到 `target/lib/java/jvm`，旧 bundle 归档在本轮证据的 `jvm-install/previous-jvm`。替换前要求无活跃进程，失败恢复旧 bundle。

`just smoke` 调用正式 Native 构建，只验 gRPC/FFI Hello；不应作为当前开发构建的默认推荐。实际入口以 [justfile](../justfile) 与脚本 help 为准，过期 Fact IR/CAF1 门禁、测试和旧文档已删除；共享进程工具位于 tests/product_support.py，当前主门禁使用 rust_graph_e2e.py。

## 3. 正确性门禁

| 场景 | 必须成立 |
|---|---|
| full / delta / healthy worker 复用 | 同输入/profile 的逻辑多重集、重复、NULL、coverage、诊断及来源一致 |
| 修改/新增/删除/停用 producer/XML 删除 | 清理相应归属；失败查找和依赖传播不留下旧事实 |
| MAIN / TEST / module / world | 语义读取与发布范围分开，身份不串；不支持的图明确拒绝 |
| 字典/整数引用 | 公共 ID/hash/ordinal 不变；NULL/空路径分开，完整外部目标元组不被简化 |
| metadata | 只合并原始相同字节；摘要碰撞仍核对完整内容，JSON 不重排 |
| 元注解 | 首次位置、归属状态、删除与跨 producer 观察保留；定义共享不丢来源 |
| FTS / 查询 / pipeline | 整数 node_pk 映射公开 ID；固定 revision；上游缺口传播；续页不漂移 |
| 错块/错序/错摘要/EOF/End/引用 | candidate 拒绝，不发布半图 |
| G1 / 取消 / OOM / 真实崩溃 | 每进程一次 isolate；失败换进程，旧 head 保留，所属 javac 回收 |
| 提交窗口/断连/重复请求 | 以图库内原子提交的回执裁决。崩溃时回滚未提交事务，恢复已提交任务 |
| 原地更新 / 查询准入 | 全量和增量使用同一 `facts.db`。落盘只暂停本项目的图查询。写满、取消或失败保留上次提交 |
| 源码和 Git 对比 | 普通 source 校验当前文件。compare 固定两份 Git tree、验证声明、匹配活动图，显式核验使用任务私有行证据 |
| 旧 catalog 或图库格式 | 明确提示在空 home 全量重建 |
| GC / 报告 | 引用保护；报告失败与 publication 分开 |
| 输入准备 | index 不运行目标构建/处理器；缺输入给 BuildAdvice；外部准备后重新捕获 |

fixture 的预期来自源码语义、人工断言或固定参考多重集；必须记录来源 commit/hash。`lang-java-adaptor/e2e/fixtures/*/AGENTS.md` 是参考场景输入，不改写成 code-ana 开发指令。

## 4. 性能口径

```text
固定输入 / 成套产物 / 预算
   → 独立空应用状态
   → 一轮 Native/G1 全量索引
   → 完整逻辑图校验 + 公共查询
   → index 秒 / 同时刻进程树 RSS / 磁盘峰值 / 发布 facts.db 大小
```

Native 没有冷热分类。应用缓存状态与 worker 复用是独立条件，记录即可；本次只做一轮，不要求三轮测量。启动时间、全量、增量和查询分别解释，阶段重叠不能直接相加。

历史 214.28 s 记录只有一轮实际索引，随后同库查询修复未重索引；对应 233.49 MB 是发布的单个 SQLite 图。它不代表 GRA1 传输字节、分析临时目录或整个 home；当时的峰值包含捕获、归档、候选、备份和旧 revision。当前口径见 [当前实现](measurements.md#工作区图库原地更新)。不同轮次的预算、GC/后端/源码可能不同，不能将单点差异归因到单项优化。

当前 854 个 partial 文件保留，不能写成完整语义覆盖；当前 native_accepted/performance_accepted 未关闭。

## 5. 文档校验

| 变更 | 检查 |
|---|---|
| 路径/导航 | 项目内链接存在；参考仓库链接标明历史来源；已删路径改作历史文字 |
| 格式 | Markdown 围栏完整、章节锚点有效、表格可读 |
| 配置 | TOML 可解析，cargo test -p codeana-config --lib 验证 schema 示例 |
| 版本/命令 | model 常量、ABI、.proto、DDL、.sdkmanrc、justfile 和脚本一致 |
| 证据 | 历史数字/失败不重写；已通过范围与未完成门禁分开 |

只修改文档时运行相关校验，不因文档同步重跑大型索引或 Native 构建。

Maven schema 5 的导出协议与 Resolver fixture 走 `just test-java-maven`；图产品套件覆盖依赖失效/恢复、源码模式、严格门禁和增量/全量一致。真实 SIGSEGV 测试会临时替换已安装库，必须与其他产品测试串行；启动和替换前检查 `STOP_RUNTIME_BEFORE_NATIVE_FAULT_TEST`，禁止带活跃 runtime 注入。

### CLI 模型 E2E

[独立测试目录](../tests/e2e/cli_model/)包含四套场景，共用真实 CLI、临时 home、二进制恢复和模型调用逻辑。用 `just test-cli-model-e2e --help` 查看入口。每套测试用独立的证据目录，保留失败记录。普通 CLI 契约测试仍通过 `tests/cli_contract_e2e.py` 运行。

| 套件 | 默认操作 | 显式加 `--codex` | 会话数 |
|---|---|---|---:|
| `commands` | 对照当前命令、帮助和查询结果 | 在同一轮确定性检查通过后让模型操作真实 CLI | 24 |
| `tokens` | 测量历史输出压缩任务 | 回放两版命令记录 | 12 |
| `information` | 测量历史查询和比较信息传递 | 回放两版命令记录 | 12 |
| `space` | 测量历史输出、传输与冻结页 | 回放两版命令记录 | 30 |

当前 CLI 改动用 `commands`。其余三套按下文的历史版本配对，单独回放时只传 `--codex --evidence`，读取先前测量保存的 `base/` 与 `head/` 记录。所有模型场景每题每版固定两次 `gpt-6.1-terra` 和一次 `gpt-6-luna`，均为 `medium`。离线自测可单跑 `PYTHONPATH=tests python3 -B -m unittest e2e.cli_model.offline_tests`。

#### CLI 命令与帮助复验

在同机、同 SDK 上构建 `30c0e06` 基线和待测版。两侧均需提供 CLI、daemon、Java worker 和 `codeana-export-java-inputs`。每套用独立 home 索引同一 Java fixture。保存 32 个公开动作、70 个短长帮助、Maven 清单和查询证据。准备和索引在测量之外。Java 包在独立 home 验证自动启动、重建、查询、状态和 Maven 扩展定位。

```sh
just test-java-maven
just test-pr 30c0e06 "$PR_EVIDENCE"
just test-cli-model-e2e commands --baseline "$BASE_BIN" --stage-baseline --evidence "$NEW_EVIDENCE"
```

在隔离环境安装 `tiktoken 0.12.0`，使用 `o200k_base`。先校验两版的帮助、调用现场、反向调用、派发、工作区行读取、流水线、批次、版本约束和手工核验。要让独立 Codex 会话验证包概览、无索引读取、现场与派发、部分结果识别，在上述命令末尾加 `--codex`，使用新目录。模型缺失直接报错。

新版本各模型须全部答对，保留 CLI 证据，不能把部分结果当作完整结果。分模型对照首次有效查询比例、每题 CLI 调用次数中位数、重试数和输入 token。首次有效查询比例不得下降，各题调用次数中位数不得增加。完整保留失败回执。

#### CLI 输出与 token 复验

在装好本仓 Java fixture 所需 SDK 的环境中，用两套实际二进制对照。基线目录须包含 CLI、daemon 和 Java worker。若本机只放行原开发路径，可用 `--stage-baseline`。脚本复用开发门禁的进程检查、路径锁和备份恢复。

```sh
just test-cli-model-e2e tokens --baseline "$BASE_BIN" --stage-baseline --evidence "$EVIDENCE"
just test-cli-model-e2e tokens --codex --evidence "$EVIDENCE"
```

首个命令需要 `tiktoken 0.12.0`。它核对四个固定任务的证据、字节、token、调用数及分页，并保存 33 个默认入口的原始 stdout/stderr。第二个命令将原始任务记录完整送入独立 Codex 会话，保存答案与用量事件。计入任务输入、命令、帮助、输出和续页，准备索引另列。缺失或答错的会话保留原回执。

#### 查询与比较信息协议复验

基线为 `7834f9c` 的 CLI、daemon 和 Java worker。候选沿用开发二进制路径，双方使用独立空 home 和同一真实 Java fixture。测试需要 `tiktoken 0.12.0`。

```sh
just test-cli-model-e2e information --baseline "$BASE_BIN" --stage-baseline --evidence "$EVIDENCE"
just test-cli-model-e2e information --codex --evidence "$EVIDENCE"
```

保存 33 个默认动作的原始回执，并核对比较、核验以及 trace → source 的证据。核验交接 token 至少降低 25%，完整两项工作流的 token 与 stdout 字节合计须降低，调用数不得增加。12 个独立 Codex 会话逐次检查答案，以两项输入 token 中位数的合计作对照，保留原始用量。同步运行 `just check-docs`、Java fixture 和 `just test-pr 7834f9c EVIDENCE`。本仓 Rust 功能验证用 `scripts/rust-source-dogfood.py` 生成冻结工程、独立 home 和固定预算。检查 `hash_file` 的单查、依赖查询、批次以及工作区漂移和留存正文，原样保存阻塞回执。

#### CLI 输出、传输和冻结页复验

以下历史对照使用 `a96dd07` 的 CLI、daemon 和 Java worker 作为基线，候选为 `7834f9c`。当前二进制沿用开发路径，两侧使用独立空 home 和同一 Java SDK。脚本需要 Node.js 和 tiktoken 0.12.0。

```sh
just test-cli-model-e2e space --baseline "$BASE_BIN" --stage-baseline --evidence "$EVIDENCE"
just test-cli-model-e2e space --codex --evidence "$EVIDENCE"
```

首轮核对五类结果的完整证据和短引用展开，保存 33 个默认动作、gRPC 消息帧字节与冻结页文件大小。stdout token 单列，完整任务另计命令、帮助、计划文件和续页。Codex 每项每侧跑三次，答案逐次断言，用量分别保存输入、缓存输入和输出 token。

## 本轮整改验收入口（2026-10-16）

真实项目单轮脚本显式接收 `--graph-gate`、`--lifecycle-gate`、`--release-gate`，分别指向本轮完整 Native graph/lifecycle 与 release 回执。它核对完整用例清单、当前文件 SHA 和 release 输入，不再使用历史固定回执或用例数。`--timeout` 默认 3600。运行目录由产品组准备，性能阶段从 runtime manifest 的 binary_directory 读取并核对原 target/debug 路径，不依赖复制可执行文件或 runtime/target 链接。

改代码前先封存当前 JVM 正确性基线；最终 Native 使用同一冻结提交、MAIN/TEST、配置与依赖。12 表按逻辑多重集比较，保留重复、NULL、数组顺序及字段值，仅排除明确的运行时 classpath 摘要证据。原实现重放已证明 JSON 对象键顺序跨进程变化，因此对象按键比较，原文摘要另行记录差异，不能声称原字节一致；存储仍保留输入 metadata 原文。测量前可修复未启动测量阶段的准备失败并保留回执；测量开始后的失败不可通过提高预算/重跑替换。

测量前后核对 Maven controls、external_controls、按顺序声明的 classpath JAR 以及捕获文件的 SHA。外部导出器须引用已冻结的原字节，不能依赖后续 SDK 安装会覆盖的路径；若仅变更该控制路径，也先重放改造前 JVM，确认逻辑图不变，再封存查询基线。公开查询比较 resolve、structure、source、search-code、search-text、overview 的记录多重集，保留重复和源码位置；仅 overview 顶层 profile 排除 JVM/Native 宿主身份差异。

固定预算：worker 4 GiB，宿主堆 1 GiB，javac 堆 512 MiB、并行 2；模型归档 256 MiB/context、解码 512 MiB/context、记录 100 万/context；结果 1 GiB、事实 500 万、scratch 16 GiB；编译上下文 120 秒、任务 3600 秒。全量索引只有一轮 Native/G1、独立空应用状态，不给稳定性能承诺。

来源工具 `java-coverage-inventory.py`、`java-coverage-acceptance-gate.py` 支持 `--reference-repo`，参考构建使用 `--source`；缺少固定对象直接失败，不使用 HEAD 替代。

2026-10-31 资源治理本轮按用户确认只验收自建 fixture，排除 iopengw，不重测或重标历史单轮结果；另用冻结的 120 文件自建 fixture 做一次有效 release/G1 观测，保留准备错误的原失败。Serial 开发产物、固定工具链 G1 fixture 与正式容量/稳定性能放行分开记账。

## 注释功能的固定 fixture 验收

三语言实际提取/检索与各组合由 comment_search、rust_comment、python_comment、comment_mixed 的 E2E 验证。Java 分发包含 comment-indexing fixture；Rust/Python 包包含各自语言 fixture。Java release 门禁覆盖注释查询及生命周期；共享 release 资源门禁的 --comment-package 参数核对包内全部五个二进制与执行字节，再串行验证注释/Native 组合，最后核对原二进制恢复和 SDK 未变。

C4 的单轮测量采用 fixtures/comment-indexing/acceptance.json：128 个类、每类 8 个方法，预期 3,328 条注释和五组路径限定查询。先用 comment-fixture-prepare 固定源码、预算、release 二进制、SDK 与 JDK 摘要；comment-fixture-functional 验证注释数量、方法定位和图完整性；同一目录通过后才能 comment-fixture-measure。测量使用独立空 home、同一源码/产物，不分冷热，不控制 OS page cache；现有监视器按同一时刻完整进程树采样，保留全部 stdout/stderr、采样及失败。排他 marker 防止重测。单轮本机 fixture 测量不代表容量、跨平台或完整 Native 迁移认证。

A6 的 reactor 新增 framework-lombok，JVM/Native 包检查和正式构建的生产源码集合核对均包含该模块。Native 构建也先 clean，防止旧 analysis-core 输出目录残留已迁出的 Lombok 类；SOFA→Spring 依赖保留。源码 ledger 只更新迁移目标/本地 SHA，保留原始来源提交与 SHA；覆盖 inventory 的八处目标按相同原始 SHA 迁移，完整覆盖标记保持 false。新模块 SDK 的构建与产品验收需单独记录，不借 C4 原性能结果放行。

### 投影 14 对照

用 `PYTHONPATH=tests python3 -m e2e.cli_model.multilang NEW_DIR` 分别在基线和候选产物上采集同一六语言 fixture 的 7 条命令、4 种交付模式。对照脚本使用独立的 tiktoken 0.12.0 环境。

```sh
PYTHONPATH=tests python3 -m e2e.cli_model.projection_cost BASE_DIR HEAD_DIR
PYTHONPATH=tests python3 -m e2e.cli_model.workflows --baseline BASE_BIN --stage-baseline --evidence NEW_DIR
```

第一条按命令和默认文本计算 token，另核对 JSON 字节、结果数和身份。第二条复用开发路径锁，按顺序执行旧版逐次查询和新版内联流水线，比较三个调查任务的源码片段或结构位置，保存管理与查询入口回执和帮助。两种路径的调用次数差异包含查询组合方式的变化。不要与综合门禁并发替换开发产物。
