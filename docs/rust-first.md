# Rust 实现与本地验收

**Rust 主链路可用独立 mock-worker 验证。集成测试按场景隔离，并验证发布崩溃窗口、迁移回滚和报告失败；diff 保持原行为，暂不扩展。当前 Java/G1 与紧凑存储见 [当前实现](current-state.md) 和 [Java worker](modules/java-worker.md)。**

```text
clap CLI ── authenticated gRPC ── Rust daemon
                                  ├─ 配置 / 捕获 / 任务 / 取消
                                  ├─ worker 专用 FD，长度前缀 protobuf
                                  │       └─ Rust mock-worker：匹配 fixture 输入 SHA-256
                                  ├─ SQLite candidate → immutable revision → catalog CAS
                                  └─ 查询 / pipeline / snapshot / diff / report / GC

生产：Rust java-worker ── C ABI 4 ── Java 25/G1 ── Java 8 javac
      GRA1/protobuf 行 → 紧凑 SQLite（物理 13 / 逻辑 36）；mock 保留独立回归
```

Rust 源码分析使用真实 `codeana-rust-worker`，无需 JDK；配置、输入导出及当前语义边界见 [Rust worker](modules/rust-worker.md)。以下 mock 示例用于公共产品回归。

## 运行

不需要 JDK：

```sh
just test-rust
just demo-rust
```

手动运行时，两个终端使用同一个绝对 `--home`。必须复制 fixture；随意增加文件、改配置或源码都会导致输入哈希不匹配。

```sh
cargo build --workspace --locked
cp -R tests/fixtures/java/base /tmp/codeana-example-project
./target/debug/codeana-daemon \
  --home /tmp/codeana-example-home \
  --dev-mock-fixtures "$PWD/tests/fixtures/mock.json"
```

另一终端：

```sh
cli=./target/debug/codeana-cli
"$cli" --home /tmp/codeana-example-home --project /tmp/codeana-example-project index
"$cli" --home /tmp/codeana-example-home --project /tmp/codeana-example-project calls main
"$cli" --home /tmp/codeana-example-home --project /tmp/codeana-example-project call-sites main
```

默认生产目录为 `~/.code-ana`。普通 CLI 可启动同目录的 daemon；生产模式使用已安装的 Java bundle，缺失时返回 `UNSUPPORTED_ADAPTER`，不会自动启用 mock。mock 必须显式指定独立 home，home 内模式标记禁止与生产数据混用。

## 命令

所有查询可使用 `--revision <revision-id>` 或 `--revision snapshot:<name>`。省略 revision 时使用当前 checkout 最新入口；`source` 校验当前文件，历史读取捕获 blob。

| 命令 | 示例 / 行为 |
|---|---|
| index | `index --full`；默认兼容 profile 才走 delta；`--strict` 拒绝 partial coverage 发布 |
| doctor | 输出生效 generation、有效配置、字段来源、模块与当前能力；无语言项目也可运行 |
| resolve / search-code | 精确身份优先；名称选择；`--unique` 拒绝歧义；search-code 为字面子串 |
| structure | `structure app --depth 3` |
| calls / call-sites | `calls main` 去重关系；`call-sites main` 保留每次调用；`--direction in` 反向 |
| references / annotations | 引用出现；已发布的 Java 注解 facet |
| type-relations / callable-relations | 继承、实现、覆盖事实；可指定 `--relation` |
| runtime-implementations / dispatch | 静态可能候选，附 proof；明确 open-world 限制；dispatch 输入 call-site ID |
| trace | 有界调用遍历，`--depth` 上限 32 |
| source / search-text | 源码按 UTF-8 字节范围分块；工作区文本搜索独立捕获，可由 `search.text.include` 选中 `text_only`，无需语义索引；历史只搜原快照文件 |
| overview | 固定修订的事实计数、profile、coverage 证据 |
| pipeline | `pipeline /path/stages.txt`，最多 16 个类型校验阶段 |
| snapshot | `snapshot before --kind files` 可不启用语言；`--kind analysis` 仍需适配器；`--target HEAD` 捕获 Git commit；保存有效配置与捕获策略 |
| snapshot-list / snapshot-remove | 列出/删除命名快照引用 |
| diff | `diff --base before --target after --section files`；另有 declarations / relations / impact |
| report | `report <task-id>`；`--base <task-id>` 比较同 profile/捕获策略/级别的指标，旧版无 summary 报告明确拒绝比较；`--export` 只写新路径 |
| gc / recover | 默认预览；显式 `--execute` 修改；recover 要求无其他活动任务 |
| task | `task status/cancel/watch <task-id>`；watch 可用 `--after-seq N` |
| daemon | status / drain / stop / restart；mock 重启需显式 fixtures |

pipeline 示例（stages.txt）：

```text
resolve 'fixture.App#main()'
calls
source --from callee
```

同一 pipeline 固定一个 ReadContext。非法类型连接在读取前拒绝；下游空结果不会清掉上游 coverage 缺口。

分页通过 `--cursor` 续读；仅传原命令与 cursor，选择参数从冻结请求恢复，可调整展示条数和字节预算。结果冻结 24 小时，工作区变化、发布新修订都不改变续页。过期明确失败，不自动重跑。GC 清理过期页及其引用；任务输出事件保留 24 小时，任务身份/发布终态继续保留，过期 watch 返回 TASK_EVENTS_EXPIRED。报告默认保留至少 30 天。

## 输出与任务

```text
src/p/Service.java
  owner p.Service
    method greet(java.lang.String) @6:5–9:6
end
```

默认 text 不输出 record/terminal JSON。结构化测试/导出显式加 `--format json`；`--detail` 查看来源。`--export NEWPATH` 原子导出且不覆盖。分页只需原命令和 `--cursor TOKEN`，不再重复 selector/筛选；格式与上下文从冻结请求恢复。

RPC 任务终态仍是类型化 protobuf。stdout 为结果/显式观察事件，stderr 为未形成回执的错误。退出码：0 成功、1 错误、2 CLI 参数错误、3 strict 门禁拒绝、124 超时、130 取消。

| 状态边界 | 实现 |
|---|---|
| 幂等提交 | 同 request ID + 同参数返回原任务；参数变化拒绝 |
| 断连 | 提交/最后一个 watcher 断开后 10 秒宽限；`--background` 保留任务 |
| 调度 | 每项目同时一项分析、同目标写入串行；只读查询可并发；全局有界执行槽与 8 任务队列 |
| 发布 | 所有块、计数、摘要、owner、引用、coverage 校验后才发布 |
| 发布后中断 | catalog commit 优先，响应超时/ack 失败不能撤销发布 |
| 重启 | 未提交任务失败终止；已提交任务恢复 published，不重复执行 |
| 认证 | 动态 loopback 端口、随机 token、0700 home、flock 单实例 |

## 模块和数据

| crate | 职责 |
|---|---|
| model | 身份、查询实体、owner 替换与证据（不是完整 Fact JSON 存储） |
| contracts | task/worker protobuf、大小受限的帧、领域映射 |
| config | 严格 TOML、显式语言、模块/源码范围、输入捕获 |
| application | 调度、worker 监督、发布编排、历史与运维 |
| storage | SQLite、blob、catalog、任务事件 |
| query | 面向 FactReader 逻辑投影的查询和 pipeline；SQL 在 storage |
| cli / daemon | 命令行解析 / gRPC 接入 |
| mock-worker | 已知输入回放与协议故障注入，不包含 Java parser |
| java-worker | Java 8 Native/G1、异步完成 FD、GRA1 交付；范围见 Java worker |

当前 home 共享一个 catalog，以 project/checkout/target 隔离；每个 revision 独立 SQLite。catalog schema 3 需要新建应用 home 并重建索引。GC 删除中断留下的 `cleanup_pending` 由 recover 重试。配置、报告、快照和冻结页是 catalog 中的版本化对象。

## 有界执行及首版限制

| 项目 | 当前实现 / 限制 |
|---|---|
| 输入 | 配置文件最多 1 MiB，源码/IPC 帧 8 MiB，捕获累计 2 GiB，依赖单项 256 MiB，最多扫描 100,000 项、捕获 10,000 文件；结果默认 64 MiB / 100,000 行，Java 可显式放大预算；符号链接输入拒绝 |
| 并发 | 默认 2 个 worker，最多 8 个活动/排队任务；用户 max_workers 上限 8 |
| worker 内存 | 默认每 worker 256 MiB；按独立进程组 RSS 每 100ms 调度采样，超额终止；不是内核级硬隔离 |
| 超时 | 任务默认 120s，显式 deadline 最大 86400s；单 javac context 仍最多 3600s。捕获、查询、发布和 Git 读取在阻塞线程运行；查询在选择器/源码读取边界检查取消，正在执行的单条 SQLite 语句尚无中断钩子 |
| 输出 | 默认 100 条、32 KiB；最多 10,000 条、8 MiB；至少 2 KiB 用于终态和记录 |
| 发现 | mock 只支持显式 Java source_roots；生产 Java 的 auto 支持已有 Maven inputs_manifest，索引不调用 Maven。缺输入返回 BuildAdvice，cwd 指向用户 checkout；Gradle 未支持；Rust 使用独立冻结输入导出器 |
| 增量 | Rust 真正执行 backup + owner 替换；mock 用全 owner 替换验证独立 worker 基线，不宣称语义失效算法 |
| 高级语义 | 消费已有 overrides/implements 等事实；不在 Rust 重做 javac 类型推理。派发候选、impact 明确可能性 |
| Git | 只读解析 commit/tree/blob；不运行 checkout、构建、钩子或 annotation processor |
| diff | 文件 hash；声明/关系语义多重集；不推断重命名。位置独立 ID 的完整跨版本对应仍需要 Java producer 契约 |
| GC | 引用可达性回收 revision/blob；按项目 keep/年龄/图文件字节预算回收，失败登记待清理并恢复；命名快照/未过期报告/读者保护引用，预算不足返回 budget_unmet。字节预算当前只计 facts.db，不是整个 home 的硬配额 |
| 报告 | off/basic/full；诊断总量、分组、至多 100 条样例与省略数；自动报告上限 4 MiB。显式导出不可覆盖；没有 Java 原始诊断时 mock 不能验证诊断质量 |
| 平台 | 本轮 macOS 实测；Linux 分发未验收；Rust 源码能力见 [Rust worker](modules/rust-worker.md) |

`docs/config.toml` 保留目标完整 schema 示例。schema 接受不等于字段已执行；query 默认、diff_spill_bytes、文本 backend、GC include_caches 尚未接入。auto GC 已在发布后调用，adapter 能力仍分别验收；doctor 与本页列出当前能力。真实 Java 8 的 BuildContext、框架、签名缓存和 native/compiler bridge 使用独立门禁，不能由 mock 代替；Java 25 仍未支持；真实 Rust 解析由 `tests/rust_language_e2e.py` 验证。

## 验证入口

| 验证 | 命令 / 证据 |
|---|---|
| Rust 单元/文档测试 | `cargo test --workspace --locked` |
| 格式与静态检查 | `cargo fmt --all -- --check`；`cargo clippy --workspace --all-targets -- -D warnings` |
| 真实进程闭环 | `python3 tests/rust_graph_e2e.py`、`tests/rust_upstream_text_search.py`；各用例独立 home/daemon，覆盖查询、增量/全量等价、历史、Git、分页、认证、故障、取消、恢复、重订阅和队列上限 |
| 本地演示 | `scripts/demo-rust.sh`，独立临时目录和进程，退出后清理 |
| Rust 分发 | `just test-rust-release`，构建 release 包、验证全部 SHA256SUMS，以包内二进制和 fixture 运行无故障注入的端到端测试；manifest 标出 mock-only |
| Java Hello | `scripts/smoke.sh`，需固定 GraalVM JDK 25 与有效正式构建回执；与 Rust 验收独立 |

fixture 原始输入和人工编写的查询预期见 `tests/fixtures/`；`build_mock.py` 仅生成固定测试数据，不是从任意源码提取语义的解析器。发布和报告故障点仅在 debug 构建的显式 mock home 下响应 `CODEANA_TEST_FAULT`；release 构建无此路径。

真实 Rust 语言入口：见 [Rust worker](modules/rust-worker.md)。分发包新增 `codeana-rust-worker` 和 `codeana-export-rust-inputs`（使用 `python3` 执行）。

## 多语言重构门禁

| 入口 | 验证范围 |
|---|---|
| `just test-multilang` | Java/Rust/Python 单语言、两两、三语言；普通/prepared、Full/Delta/Reuse、删除、重命名及一次发布 |
| `python3 tests/prepared_inputs_e2e.py --backends java,rust,python --evidence /absolute/new/evidence` | 全部 19 项真实准备场景，含同后端多独立上下文 |
| `just test-rust-release` | 包内 Rust 语义、更新、注释、共享预算及 mock 协议；显式排除开发专用故障钩子 |
| `just test-python-release /absolute/package` | 包内 Rust/Python、准备和组合语义；四项 Java 准备测试声明为范围排除 |

`tests/backend_test_support.py` 统一选择后端范围并记录排除项。已声明范围内出现 skip 必须失败；缺后端不能以 skip 认证通过。分发门禁校验全部包文件 SHA，显式包路径的 fixture/导出器缺失不得回退开发源码。Native SDK 需要独立安装与验证。
