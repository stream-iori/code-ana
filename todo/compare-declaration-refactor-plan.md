# compare 声明对比与 tree-sitter 移除计划

**五个后端已接入，macOS arm64 分发及混装通过。** 六文件启动耗时独立跟踪。 五个语言后端直接从 Git 两端的源码提取声明，Rust 统一计算差异。移除 tree-sitter 及六个语言包，不保留回退。缺少组件时，CLI 指明受影响的文件、缺什么、怎么补，继续交付 Git 差异和其他语言的结果。

## 1. 改造前后的行为

| 核查项 | 改造前 | 改造后 |
|---|---|---|
| [依赖入口](../crates/syntax/Cargo.toml) | CLI 和 daemon 经 application 引入 codeana-syntax，内含解析器和六个语言包 | 移除这组依赖，语言规则集中到各自适配器 |
| [声明提取](../crates/application/src/compare/syntax.rs) | 按路径选语法，读取两个 Git blob，在进程内解析 | 只向对应后端批量发送本页需要解析的源码 |
| [公共差异计算](../crates/syntax/src/lib.rs) | 提取和匹配共用一个组件 | 保留声明模型、分组和差异算法，移出各语言解析逻辑 |
| [活动图观察](../crates/application/src/compare/live.rs) | 读取已对齐一侧的图，按文件采样关系 | 继续独立取证，声明解析失败也可返回已有图证据 |
| [定向核验](../crates/application/src/compare/historical.rs) | 历史端点需要展开源码树、捕获项目输入、启动分析单元 | 仅供核验调用和引用目标，普通声明对比跳过这些步骤 |

只有 CLI 和 Git 时可获取文件清单、重命名和补丁。完整声明对比需要相应语言组件，主要新增成本是进程启动和 SDK 分发。启动耗时、内存和最终包体变化以实测为准。

## 2. 输入和职责

```text
compare BEFORE AFTER
  └─ 固定两个 SHA → 变更路径、模式、blob ID
       ├─ Git 文件记录和可选补丁 ─────────────────┐
       ├─ 按语言和解析版本分批读取两端源码         │
       │    └─ Worker 提取声明 → Rust 计算差异 ───┤
       └─ 可选的活动图观察 ──────────────────────┤
                                                └─ CLI 文本 / JSON
```

- [CLI 本地入口](../crates/cli/src/branch_compare.rs)与 daemon 共用 application 的对比流程。没有 daemon 和索引时，CLI 可直接调度已安装的 Worker。无需初始化项目图库、切换分支或写入项目目录。
- 先做路径过滤、分页和相同内容判断。按两侧各自的文件类型和语言版本解析，记录实际采用的版本。相同 blob 且解析条件相同才可跳过。跨语言重命名分别处理两侧，不能跨语言配对声明。
- 只传固定提交中的源码，不从当前工作区补读同名文件。不运行目标项目构建、依赖安装、注解处理器、插件或业务代码。

### 五个后端

Java 与 [javac 优化与语义增强](javac-optimization-plan.md)共用工具链选择、编译器桥、进程管理和源码坐标转换。本计划负责 `ExtractDeclarations` 和 Git 两端的声明提取。普通声明对比只调用 `parse()`，不依赖 Maven、项目 classpath、NoCode 签名或语义索引。调用与引用目标仍由定向核验处理。

| 后端 | 可复用入口 | 需要增加或拆出的能力 | 重点用例 |
|---|---|---|---|
| Java | [JavacTask.parse()](../lang-java-adaptor/analysis-core/src/worker/java/com/anatomist/worker/JavacWorker.java) | 沿用 Native 适配器和匹配的 JDK 8／17／25 桥，禁用处理器，解析后提取声明，跳过 analyze 和字节码生成 | 包、重载、构造器、多字段、record |
| Rust | [ra_ap_syntax 和 item()](../lang-rust-adaptor/src/extract.rs) | 按 edition 直接解析文件，拆出不依赖 HIR、Cargo 包图和 sysroot 的遍历 | impl 所属者、trait、字段、可见性 |
| Python | [Ruff AST 遍历](../lang-python-adaptor/src/facade.rs) | 在独立 Python Worker 内直接解析模块，跳过 Pyrefly 求解和环境准备 | 类、函数、装饰器、默认参数、pyi |
| Go | [go/parser](../lang-go-adaptor/internal/engine/engine.go) | 经固定 Go 共享库从 AST 提取声明，脱离 [go/types 对象](../lang-go-adaptor/internal/engine/declarations.go) 和 go list | 接收者、泛型、分组字段、别名 |
| JS/TS | [typescript-go 声明分类](../lang-typescript-adaptor/overlay/engine/declarations.go) | 先对锁定版本验证独立解析入口，再经共享库接入。按扩展名选择语法，跳过完整 Program 和 checker | JS、JSX、TS、TSX、箭头函数、重载、声明文件 |

## 3. Worker 协议与差异规则

在[现有 Worker 协议](../proto/codeana/v1/worker.proto)中新增独立的 `ExtractDeclarations` 请求和结果。握手确认能力后可直接提取，跳过索引专用的 Discover、Analyze、图交付和发布确认。沿用进程监督、取消和期限控制。

| 数据 | 最小内容 |
|---|---|
| 批量请求 | 后端、解析版本、期限，以及每份源码的请求内 ID、语言、相对路径和 UTF-8 正文。application 持有 ID 到文件及前后端点的映射 |
| 逐文件结果 | 对应 ID、实际解析器和版本、状态、失败原因或完整声明列表。拒绝未知、重复或缺失的结果 ID |
| 声明 | 语言内的所属作用域、种类、名称、可读声明头、规范化声明头摘要、源码范围。保留现有起始行字段 |
| 版本 | 同步更新 Worker 协议、实际变更的桥接协议和 SDK 能力校验，登记公开输出变化。旧组件能力不足时明确提示升级 |

差异计算沿用现有的 `added`、`removed`、`header_changed`。

1. 各语言按语法边界生成声明头，排除函数体、普通注释和无意义排版，保留字符串内容及有语义的标记。区分同名成员的所属类型、模块或接收者。
2. 按语言、作用域、种类和名称分组。先逐一抵消规范化声明头相同的项，忽略单纯行号移动。组内只剩一对时报告声明头修改，其余按增删列出，避免猜测重载对应关系。
3. Git 确认的新增或删除可将不存在的一侧视为空集合。一侧读取失败、缺组件、语法错误或提取不完整时，禁止将其当作空集合，避免整文件误报增删。
4. 沿用 `unsupported_source`、`unchanged_source`、`syntax_unavailable`、`limited`、`checked`。只有完成比较才能报告声明无变化。声明变化本身不能证明调用目标发生变化，继续通过 `--verify` 或 `--verify-ref` 核验。

## 4. CLI 交付

以下为示意。准确字段和状态见[现行契约](../docs/modules/versioning.md#声明差异)。使用现有 `compare A B`、`--detail`、`--json`、`--path` 和 `--patch` 入口。

**默认文本**按文件列出变化，混合语言项目中单个后端缺失时仍显示其他结果。

```text
M src/Order.java
  declarations unavailable · Java Worker 未安装
  请安装与当前 CLI 匹配的 codeana-java-worker
M src/lib.rs
  ~ pub fn pay(cents: i32) → pub fn pay(cents: i64)  L15
  + pub fn refund(cents: i64)                       L21
  - pub fn close()                                  L30
M service.py
  = declarations unchanged
```

**详细文本**展开作用域、声明种类、前后签名和行号，显示解析器及版本。缺失时分别说明 Worker、SDK 共享库、目标 JDK 或版本不匹配。源码错误给出文件和端点，建议用 `--patch` 核对。

**JSON**保留[现有文件记录](../crates/model/src/compare/records.rs)的 `declarations.state` 和 `changes`，增加可选的机器可读原因和组件信息。下例只展示受影响字段。

```json
{
  "after_path": "src/Order.java",
  "declarations": {
    "state": "syntax_unavailable",
    "reason": "worker_missing",
    "component": "codeana-java-worker"
  }
}
```

组件缺失计入 `file-evidence-omitted`，保留成功取得的 Git 记录。Git 引用无效、用户取消和请求超时仍走原命令错误路径。续页固定原 SHA、投影和图版本。

## 5. 分阶段实施

本轮从 `a5dca92` 起步，本机回执保存在 `target/javac-compare/`。S0/1 与 S6/1 的相同六文件 fixture 均报告六处 `header_changed`。Go 的声明头改由 go/format 输出，紧凑文本改用符号，详细结果附两端解析器。S6/1 的 `mixed4`、`versions3` 和 `jcompare2` 分别覆盖局部失败、跨 JDK 对比和图核验。回执不代表分发放行。

同平台五包与混装见 [分发实测](../docs/measurements.md#macos-arm64-正式分发包)。`target/javac-optimization/S8/1/release/receipt.json` 记录正式 G1 和包摘要，混装含 `compare-backend-declarations` 及 `compare-java-per-endpoint`。

#### 六文件单轮测量

2026-12-23 在本机 Darwin arm64 使用两个独立空 home，固定相同提交、`--json --limit 32 --max-bytes 65536`。两侧为 debug 构建，候选使用开发 Native/G1。每侧只跑一次。S8/1 的 `round.json` 记录产物 SHA-256、参数与原始结果，`*-samples.json` 记录进程树采样。

| 观察项 | 基线 a5dca92 | 本轮候选 |
|---|---:|---:|
| 墙钟时间 | 1,429.7 ms | 4,103.3 ms |
| 同时刻进程树 RSS 采样峰值 | 18,336 KiB | 207,712 KiB |
| CLI 文件 | 57,860,216 B | 55,030,856 B |
| 声明头变化 | 6 | 6 |

小样例增加了进程和 SDK 开销。采样观察到 Java、Rust、Go、TS worker 和目标 Java 子进程，未捕获短时 Python worker。各 worker 可见时间区间见[单轮调查](../docs/measurements.md)。启动总数未核准，正式包大小单独计量。CLI 大小仅覆盖单个可执行文件，采样值不能外推到大项目。

- [x] **P0 固定基线。** 保存自建 fixture 的现有 CLI 和 JSON 结果。定义请求、逐文件结果、声明头规则和版本校验，登记协议测试。
- [x] **P1 Java 和 Rust。** 先验证 Java fixture，再验证 Rust。打通本地 CLI 和 daemon 两条路径，覆盖无索引、无依赖和组件缺失。
- [x] **P2 Python、Go、JS/TS。** 接通独立工作区与共享库，验证同批多文件、跨语言重命名和局部失败。
- [x] **P3 公共比较与交付。** 复用 Rust 差异算法，完善精简文本、详细文本、JSON、错误提示、分页和字节预算。
- [ ] **P4 对照验证。** 按下表检查六种语言，用保存的基线解释每项输出变化。记录性能、产物及原始失败回执。
- [x] **P5 清理和交付。** 移除 tree-sitter、六个语言包和无用传递依赖，更新锁文件。将[架构门禁](../scripts/check-architecture.py)从限制依赖位置改为禁止引入，更新[边界测试](../tests/architecture_boundary_tests.py)、测试登记、分发检查、架构、协议、版本对比指南及 Agent 使用说明。保留公共差异测试。
- [ ] **P6 后续增强。** 单独评估 `--declarations-only`、`--public-only`、`--kind`、`--change`、`--files-only`，细分可见性和注解变化。仅为能唯一匹配的变更声明展示调用关系，标明图对应端点。此阶段不阻塞移除。

## 6. 验收清单

| 场景 | 通过条件 |
|---|---|
| 六种语言 | 覆盖增删、声明头修改、重载和同名不同作用域。仅改函数体、普通注释或排版无误报 |
| Git 边界 | 覆盖新增、删除、纯重命名、扩展名变化、工作区脏文件、路径筛选和跨页分支移动。始终读取固定 SHA |
| 安装组合 | 拆分[现有无 daemon 测试](../tests/branch_compare_e2e.py)。组件齐全时无索引可比较声明，只有 CLI 和 Git 时能取文件差异，部分缺失时只影响对应语言 |
| 失败与预算 | 覆盖语法错误、缺 SDK、版本不匹配、超限、取消和 Worker 崩溃。保留单侧源码 512 KiB、每侧 8192 条声明、单文件最多展示 24 条变化的边界，超限披露缺口 |
| 并发与资源 | 按后端和版本分批，两端共用批次，禁止逐文件启动进程。沿用并发上限和 Java isolate 生命周期，取消或超时后回收进程和临时输入 |
| 性能 | 使用固定自建 fixture、空应用状态、相同预算和明确产物，基线与候选各测一轮。记录耗时、峰值 RSS、进程启动数和包体大小，Native 不分冷热 |
| 其他能力 | 回归索引、增量、查询、图观察及定向核验。复核 [compare 契约](../docs/modules/versioning.md)和[运行设施](../docs/modules/worker-runtime.md) |
| 依赖与交付 | 检查主工作区及 Python 独立工作区的锁文件和 Cargo 依赖树，无 tree-sitter 依赖。运行 `just check-style`、`just check-docs`、语言定向测试及受影响的 PR 门禁 |

完成一项后再勾选并关联回执。对照结果、性能数据和分发验证分别记录，历史测试通过不能替代新实现验收。
