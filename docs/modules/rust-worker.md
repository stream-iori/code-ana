# Rust 源码分析

注释、实现关系和 HIR 绑定共用按路径与 world 的来源筛选。辅助声明仍进入目录。绑定前计算需处理的来源，绑定后用真实依赖与失败查找确定要替换的记录。

> 现行协议见 [公共契约](../contracts.md#现行版本)，本机验收见 [当前实现](../current-state.md)。

统一入口 `index build --prepare` 支持同仓库的多个独立 Cargo workspace，默认仍 offline/locked；拿不到可信依赖图时仅提供文件/文本及明确缺口，不伪造 crate/cfg。原导出器保持，见 [统一输入准备](inputs.md)。

Rust 使用 `lang-rust-adaptor` 中的 rust-analyzer 0.0.349，由 `crates/rust-worker` 独立进程承载。CLI、任务调度、GRA1、图库、历史版本和查询沿用公共实现。

```text
显式 Cargo metadata / 已有 build messages
                   │ export-rust-inputs.py（不编译）
                   ▼
.code-ana/rust-inputs.json + 项目内依赖/生成源码
                   │ 校验 controls SHA256，冻结源码
                   ▼
codeana-rust-worker → rust-analyzer HIR → bounded rows / IPC
                   │
Rust-only ────────────► GraphStream → private candidate → 校验 → CAS
Java + Rust archives ─► 合并 candidate → 校验 → CAS
```

## 选型与依赖

| 方案 | 适用性 |
|---|---|
| rust-analyzer syntax + HIR | 采用；同一数据库处理模块、crate 图、cfg、重导出、类型绑定；声明宏仅保留源码定义 |
| rust-analyzer LSP 进程 | 适合编辑器；本项目已有 worker 生命周期和冻结输入协议，不额外引入 LSP 工作区加载行为 |
| syn / tree-sitter | 适合语法提取；不能单独承担跨 crate 名称、类型和调用绑定 |
| rustc 内部 API | 语义最贴近编译器，但工具链耦合及编译驱动不适合本项目的输入/执行边界 |

`ra_ap_*` 固定为同一个 `=0.0.349`，兼容当前 Rust 1.96。Salsa 与其宏固定 `0.28.2`；`unicode-ident=1.0.24` 与 lexer 的 Unicode 17 匹配。升级时成套运行 workspace、真实 Rust E2E 和 dogfood；不把内部 API 当稳定接口。数据库构造集中在 `facade.rs`；不启动 Cargo loader 或 proc-macro server。

## 配置与运行

```toml
schema_version = 1
kind = "project"
[languages.rust]
enabled = true
mode = "semantic"
[languages.rust.discovery]
inputs_manifest = ".code-ana/rust-inputs.json"
[scan]
scopes = ["MAIN", "TEST"]
include = ["**"]
exclude = ["**/examples/**", "**/benches/**"]
[languages.rust.dependencies]
include = ["**"]
exclude = ["tests/**", "examples/**", "benches/**"]
```

```sh
# 先由开发者准备 Cargo.lock 和依赖；以下导出只执行 metadata/rustc 查询。
python3 scripts/export-rust-inputs.py --project /path/to/project
# 如已显式构建，可带 --build-messages /path/to/cargo-messages.json
codeana-cli --project /path/to/project index
codeana-cli --project /path/to/project resolve answer
codeana-cli --project /path/to/project calls main
```

输入清单为 schema 2；旧 schema 1 需重新导出。导出默认 `cargo metadata --offline --locked`。`--cargo-config` 可重复传入 Cargo 的命令行配置，不读取或回显用户凭据。依赖源码和已有生成 `.rs` 复制到清单旁的项目内目录。索引只消费冻结文件；不运行目标项目的 `build.rs`、过程宏或 Cargo 编译。Cargo 控制文件或 Rust 输入选择策略变化要求重新导出；仅修改预算/报告设置不要求重新导出，也不改变语义 profile。缺失清单返回 `BUILD_INPUT_REQUIRED`。显式 `modules.worlds` 的 target/features/default_features/cfg 参与导出，未指定时使用 host/default features。

`analysis.toolchain` 当前仅接受 `auto`；可用 `--cargo` / `--rustc` 显式选择执行文件。目标平台内置 cfg、test 和 feature 不允许通过额外 cfg 覆盖。带 build messages 时只接受一个配置 world，且调用方必须提供与该 world 对应的已有构建消息；当前不验证其完整构建来源链。

## 已实现与限制

| 能力 | 行为 |
|---|---|
| 声明 | 函数、struct/enum/union、trait、impl、字段、variant、类型别名、const/static、模块、声明宏；保留 Rust kind/visibility |
| 引用与调用 | HIR 已绑定的跨文件/跨 crate/别名/重导出目标；外部目标单独表示；未绑定调用保留调用点 |
| cfg/world | 同一物理文件按 crate/target/feature/test 建独立虚拟文件和 ID；semantic 不发布 cfg 禁用声明 |
| trait/impl | impl 节点到 trait 的 `IMPLEMENTS`；直接可绑定调用发布目标 |
| 声明宏 | 保留源码宏定义；不主动展开或发布生成事实，调用记录 `RUST_MACRO_EXPANSION_DISABLED`；HIR 内部仍可能按需展开，过程宏不执行 |
| 过程宏 / trait object | 不执行过程宏；不能确定派发时保留未解析调用和 coverage 缺口，不猜测运行时目标 |
| syntax | 仍需输入清单，输出语法声明并标 `RUST_SYNTAX_ONLY`；不宣称语义完整 |
| 标准库 | 当前导出器尚不装载 sysroot 源码，明确 `RUST_SYSROOT_MISSING`；标准库类型和调用可能无法绑定 |
| 缺构建输出 | `RUST_BUILD_OUTPUT_MISSING`；已有显式 build messages 中的 cfg/env/OUT_DIR 可冻结输入 |
| 混合项目 | 合并两种语言的已封口 archive，一次发布；Java 子任务当前全量分析，Rust 可输出 delta |

coverage/diagnostics 按文件和 world 保存。任何 partial 使 `index build --strict` 拒绝发布并保留旧 head。`derive` 保守标为过程宏缺口；不将缺少诊断视为完整编译检查。查询只读取已发布图，不现场重启分析器。

## 增量与测试

`rust_source_states` 保存源摘要、接口摘要、声明名；`rust_analysis_dependencies` 保存已绑定文件/符号和成功/失败查找。接口、宏或 impl 环境变化使依赖方失效；普通函数、impl 方法及内联模块中的函数体修改可仅替换所属文件。同一文件的全部 world 一起替换，以适配公共 store 的文件替换边界。删除/零输出仍有 replacement。

输入未变且 profile 相同时跳过 HIR/事实生成，正常备份、验证及发布候选；其他任务重新建立 HIR 数据库，扫描源码声明、导入和宏定义接口，再只对受影响 owner 提取引用和调用；未变 owner 复用持久化依赖摘要与原图。函数体修改有单文件验证；接口/导入变化保守传播至下游 crate。不跨进程复用 Salsa，不承诺跳过 HIR 内部的全部依赖计算。

| 验证 | 入口 |
|---|---|
| 单元 / 解析集成 | `cargo test -p codeana-rust-adaptor` |
| 真实 fixture | `fixtures/rust/workspace`：双 crate、别名/重导出、trait、宏禁用、cfg；`dependency-depth`：项目 → A → B → C，仅保留项目与 A |
| 公共产品路径 | `python3 tests/rust_language_e2e.py`：真实 worker、world、查询、delta/full、strict、过期清单；build.rs 陷阱证明未编译 |
| 自身源码 | `scripts/rust-source-dogfood.py`；当前源码功能回执 `optimized-functional`，固定旧输入 512 MiB 单轮 `optimized-512m`；256 MiB 失败 `memory-v2` 保留 |

图库与 worker 版本见 [公共契约](../contracts.md#现行版本)。旧图库需 `index build --full`，旧 bundle 按当前协议重建。开发回归和 dogfood 的验收范围见 [当前实现](../current-state.md)。

## 冻结输入与执行

准备阶段生成规范输入清单。捕获读取每个目录的输入快照，worker 读取封存内容并检查输入身份。保留任务取消、期限、有限帧和可验证 End。

`facade/inputs.rs` 先按 crate 登记冻结文件，保留输入顺序。一个任务内每个实际冻结路径只读一次，并校验长度、SHA-256 和 UTF-8。多个逻辑文件或 world 使用同一路径时复用校验后的正文，最后一个使用者取走原正文。各 crate 实例仍拥有自己的虚拟文件、cfg 和坐标。

生产 worker 在文件加载和实质分析期间检查取消与期限。带资源预算的组件入口在提取前额外检查 AST 节点数和深度。

## 流水线与诊断

```text
blocking HIR → 声明/绑定 → 增量与替换范围
                                  ↓ Begin
blocking 行生成 → 有界队列 → async IPC → 有界 GraphStream → blocking SQLite
                                                        ↓ VerifiedEnd
                                             校验 → blob → 原子发布 → ACK
```

不增加 HIR 并行度或常驻 Salsa。按文件缓存行首索引和声明/关系分组，任务内缓存源码定位与 canonical path；位置保持一基 UTF-16。接口摘要排除执行体，关联常量、签名、导入和 impl 头仍参与失效。尚未开始 HIR 的无变化 worker 正常退休。

队列每侧默认 4 批 / 8 MiB，最多 64 行/批，Rust 按 256 KiB 常规切批；大行独占，详见契约。`rust_stream` 披露 daemon 队列估算峰值、发送等待和消费等待；`rust_worker_memory` 包含 worker 的 phase_ms 与队列摘要。`record_validate_ingest` 包含等生产者的时间，与分析/传输有重叠，不能将阶段直接相加。

详细模式下，`worker-rust-*.json` 分别记录源码读取和摘要校验的次数、字节，以及 AST 预扫、数据库构造、声明、绑定、记录生成和发送时间。读取与校验包含在数据库构造内，记录生成与发送可能重叠。详见 [运行与诊断](operations.md)。

自身验证继续使用 `scripts/rust-source-dogfood.py`：`--functional` / `--measure` 分开用途，`--worker-memory-mib 512` 同时配置项目和独立用户上限，`--profile debug|release` 选择已构建二进制。`--reuse-inputs --reference-evidence <旧证据目录>` 验证并复用冻结源码及输入，不重导。已有 marker/receipt 或非空 home 一律拒绝覆盖。回执含耗时、同一时刻 daemon+worker 树 RSS 总和、独立峰值、SQLite/dbstat 与 blob 大小；保留原失败回执。

固定旧输入本轮：内部 index 54.453 s，facts.db 9,777,152 bytes（9.32 MiB），监督器 worker 峰值 339.67 MiB；公开图和 109,394 条增量依赖与旧参考逐项相等。单样本、partial，不作为稳定性能放行；原始回执及各阶段口径见当前实现文档。



## 源码注释

复用固定 RA 的 COMMENT token；嵌套块注释保留为一个外层事实，字符串中的伪标记不采集。内外文档注释和字面量 `doc` 属性按 AST 归属，转义正文逐段映射原始 UTF-8 源码；非字面量属性不执行，独立披露 `RUST_DOC_ATTRIBUTE_NON_LITERAL`。普通 doc 元数据（hidden/alias 等）不作为正文。

声明引用只取同一语法节点已发布的 ID。最近函数、闭包、async/const 块和非 callable item 构成作用域边界；匿名 callable 只保留范围。前置/行尾语句关联限制在同一块并标为 heuristic。每个替换的源码/world 即使零注释也交付 COMMENTS 覆盖；未映射到 HIR 模块的冻结源码仍提取词法事实。绑定覆盖缺口不直接污染注释覆盖。

注释与现有 Rust facts 共用替换集、GRA1 流和单次 candidate 发布；同路径多 world 的替换边界保持。`tests/rust_comment_e2e.py` 验证真实公开查询、world 隔离、声明投影、增量清空和历史读取；各组合由 `tests/comment_mixed_e2e.py` 验证。当前阶段结果以 current-state 与 C3 回执为准，分发属于 C4。

公共 BuildContext 已使用稳定 unit、显式 source_languages、modules/worlds、semantic_digest 与类型化 Rust 详情。工具链/目标及 adapter 身份不再伪装成公共 source_version/classpath 或图能力字符串；daemon 在创建和会话绑定时核对实例、后端、producer、world 与摘要。报告 schema 4 的 contexts 保留各实例；旧单一 context 不回填。

## 直接调用归属

适配器 `rust-analyzer-0.0.349-codeana-7-regions` 为闭包、async、const 和 gen 块按语法范围建立独立的 source_region。注释仍保留匿名作用域范围，不投影到外层函数。保留外层声明作为词法父级，区域不注册为新的 HIR 定义。声明的名称和全文分别按语法节点取范围。
