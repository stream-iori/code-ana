# code-ana 开发约定

| 边界 | 约定 |
|---|---|
| 架构依据 | 先读 `docs/architecture.md`、`docs/contracts.md` 和对应模块文档。设计与实现冲突时，查证后同步修改。 |
| CLI / daemon | Rust；CLI 与本机用户级 daemon 使用 HTTP/2 + protobuf（gRPC）。项目在 daemon 内隔离。 |
| Agent 查询 | 分支对比先用 `compare A B`，按返回的证据核验。看到 `stale` 或刚编辑时先读文件并用 `rg` 或 `search text` 核对。见 [code-ana skill](docs/skills/code-ana/SKILL.md)。 |
| Java | Java 代码放在 `lang-java-adaptor/`（旧 `lang-adaptor/` 已删除）；原生适配器使用 Java 25 + GraalVM Native Image 生成共享库；独立 Rust worker 通过 C ABI / FFI 调用。禁止 JNI。 |
| Java 后端 | 仅采用 javac；不引入 JavaParser/SymbolSolver，也不提供回退。原生库协调目标 Java 8／17／25 javac 子进程；各桥由匹配的目标 JDK 编译，原生库独立构建。显式 JVM 仅供开发/诊断，无自动回退。 |
| Go | 显式准备时用离线 go list。独立 Rust worker 经 C ABI 调用固定 Go 1.26.2 共享库，仅读取冻结包图和源码。见 [Go worker](docs/modules/go-worker.md)。 |
| JS/TS | 独立 Rust worker 装载固定 typescript-go 共享库；最小适配器 inputs8，TS ABI 1 / analysis 7 / 输入清单 1 / FrozenInputs 2。Go 封存语义事实，Rust 计算坐标、组图并交给公共执行器；默认安装与本机测量结果见当前实现；不运行目标安装、构建、业务代码或插件。 |
| JDK 选择 | `lang-java-adaptor/.sdkmanrc` 固定 GraalVM JDK 25，Oracle `25.3.4+1.r25-graal`；进入该目录执行 `sdk env`。默认 Native GC 为 G1；显式 Serial 仍支持。 |
| 配置 | 语义索引须在 `.code-ana/config.toml` 显式启用语言；FILES 和工作区文本搜索可无语言配置。Maven 自动展开模块需外部准备的 `inputs_manifest`；Lombok 配在 `[languages.java.lombok]`。 |
| 构建 | 产品只给目标项目的构建建议，不自动运行目标项目的编译命令或注解处理器。禁用处理器、无业务字节码生成的 javac parse/analyze 属于索引分析。开发和测试可显式编译本项目与 fixture。 |
| 存储 | GRA1/protobuf 行交付。catalog 13、图库物理 schema 22、上游逻辑 schema 38。每个项目一份活动图库，`index activate` 在同一 SQLite 事务转移活动目录。旧 home 使用新应用 home 重建。内部整数主键不输出。 |
| 生命周期 | G1 每个 worker 进程仅创建一次 isolate，健康任务复用；teardown 后也不在同进程重建，取消/致命失败由 supervisor 换进程。 |
| 验证顺序 | Java fixture 优先；能力对齐不要求 Anatomist 协议兼容；后续仅使用本仓库自建 fixture 验收；iopengw 不作为开发、构建或放行前置。Native 不分冷热；性能只做一轮，固定输入、空应用状态、预算和产物，保留原失败回执。 |

## Rust 工程规范

遵循 [Rust 代码规范](docs/rust-style.md)。变更后运行 `just check-style`。修改任务或存储接口时同步架构规则、测试登记及文档。

## 软件设计六大原则（设计指导）

| 原则 | 含义 |
|---|---|
| 单一职责原则 | 一个模块只承担一类职责，避免多个变化原因耦合在一起。 |
| 开闭原则 | 对扩展开放，对已有代码的修改保持克制。 |
| 里氏替换原则 | 子类型应能替换其基类型，并保持原有契约成立。 |
| 接口隔离原则 | 使用方只依赖它需要的接口，避免臃肿接口。 |
| 依赖倒置原则 | 高层策略和底层实现共同依赖抽象，而非高层直接依赖细节。 |
| 迪米特法则 | 对象尽量只与直接协作者交互，减少对其他对象内部结构的了解。 |

现行说明先读 [文档导航](docs/README.md)、[当前实现](docs/current-state.md)、[架构](docs/architecture.md) 和 [现行协议版本](docs/contracts.md#现行版本)。参考 Anatomist 固定 `4a903272c22083585107e982f2899ed03a280aa2`，来源清单保留各自提交，不能把 sibling HEAD 或旧验收回执当作当前依据。

## 开发与验证

| 场景 | 命令 / 约束 |
|---|---|
| Rust 回归，无 JDK | `just test-rust`；含架构依赖门禁、生成 DDL 检查、workspace、图/文本 E2E、clippy |
| 快速反馈 | `just test-preflight EVIDENCE` 核对用例登记、架构、格式等。`just test-local [BASE] [EVIDENCE]` 按改动选测，默认 BASE 为 HEAD，未映射改动扩大到 PR。 |
| Native 稳定性 | 使用当前开发产物和已安装 SDK。按需选 `just test-stability EVIDENCE`（135 秒）、`just test-stress EVIDENCE`（5 分钟）、`just test-soak EVIDENCE`（2 小时），独立于综合门禁。 |
| 日常开发与 PR | 先跑改动对应的定向测试，再用 `just test-pr BASE EVIDENCE` 检查受影响的后端和改动行覆盖率。 |
| 本地综合门禁 | `just test-verify` 同时执行 PR 和完整门禁，`just test-resume` 在同一证据目录续跑。独立入口仍为 `just test-fast`、`just test-pr`、`just test-full`、`just test-release`。见 [实施与验收](docs/delivery.md#2-验证入口与顺序) |
| 测试并发 | Git worktree 冒烟固定单路，其余产品分片默认双路。 |
| 测试二进制路径 | 构建和运行时尽量沿用已放行的二进制路径与文件名。更换路径可能触发安全软件拦截，需要等放行后才能继续。新一轮回执单独保存，JS/TS 分发使用固定执行目录。 |
| Java fixture | `just test-java`，优先验证分析与模型 |
| Python fixture | `just test-python`；先 Java fixture，再 Python 核心与 CLI；独立 workspace 使用 `just build-python` 构建 |
| Python 分发 | `just package-python /absolute/new/package`、`just test-python-release /absolute/new/package`；Java SDK 单独安装 |
| Native 开发构建 | `./scripts/build-java-native.sh --build-only`；默认 G1，不签正式验收 |
| Native 安装与产品回归 | `just test-java-native`；安装 SDK、ABI 生命周期、图与真实崩溃 |
| Java 分发回归 | `just test-java-release`；原 Cargo 路径暂存 release 后恢复，禁止混装/活跃进程替换 |
| 正式构建 | 不带 `--build-only` 时要求 `CODEANA_JVM_ACCEPTANCE_RECEIPT`；详见构建脚本 |
| 紧凑 DDL | 改 `anatomist-schema.sql` / `compact-meta.sql` 及生成器，再生成 `compact-schema.sql`；`python3 scripts/generate-compact-schema.py --check` |
| mock | 独立 home + 显式 `--dev-mock-fixtures`，仅 Rust 产品回归，不是 Rust/Java parser |

不能把 Hello、开发构建、旧版本或 fixture 的通过写成当前正式放行；Java 17 已完成本机自建 fixture、产品与分发验证；Java 25 按当前回执核对产品与分发范围。Linux、Rust 完整语义/来源覆盖与容量/稳定性能仍有未完成项。当前边界见 `docs/current-state.md`。历史项目测量及 C4 自建 fixture 唯一单轮记录见 `docs/measurements.md`。

`lang-java-adaptor/e2e/fixtures/*/AGENTS.md` 是 Anatomist 参考场景的分析输入，保留其原始 CLI/编辑边界，不作为 code-ana 根目录开发命令。

```sh
cargo build --workspace --locked
cargo run -p codeana-cli -- daemon start
./scripts/build-java-native.sh --build-only
python3 scripts/install-java-native.py
```

常用入口以 `justfile` 为准。`just smoke` 仅验证 gRPC/FFI Hello，内部调用正式 Native 构建并要求有效验收回执；不替代 javac/图产品测试。新增或修改能力时同步现行 docs；过期文档与旧协议测试直接删除，共享工具先拆出，并修正门禁、导入、打包和覆盖映射；不把清理写成正式验收通过。
