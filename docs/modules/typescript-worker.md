# TypeScript worker

macOS arm64 的兼容性要求以[原工具链记录](../../lang-typescript-adaptor/upstream.lock.json)为下限。Apple clang 须为 `21.0.0 (clang-2100.4.1.1)` 或更高版本，macOS SDK 须为 `27.2` 或更高版本。保留原版本和摘要。现有构建脚本仍执行精确校验，新版工具链可能在构建前被拦截。

Go 先排除错误和动态表达式，再选择签名、核实唯一实现。TSF1 保留选中的声明与实际目标。Rust 校验目标、外部证据和原因组合。动态属性和动态被调用方保留未解析现场，只有 `call_type_error`、`unresolved_signature` 两种调用原因直接降低 CALLS 与 AGGREGATE 覆盖。

JS/TS 使用独立 Rust worker 装载固定 typescript-go 共享库。普通与 prepared 索引已经接入公共单元执行器；输入或 profile 改变时全量分析。相同输入可复用已发布的图事实。JS/TS worker 能接收 `Reuse`，宿主当前仅对 Java 使用 `Reuse/Reused`。JS/TS 无需执行时由宿主发送 `Cancel` 并等待退出，每次任务启动新进程。

```text
CLI / daemon → 单元 capture / supervisor → Rust TypeScript worker
                                                │ C ABI
                                        Go Program / Checker
                                                │ 封存 TSF1 事实
                         candidate ← 公共行交付 ← Rust 校验、算坐标和组图
                             │
                         一次 catalog CAS → Ack → close / 退出
```

事实行的分配前准入使用从 protobuf 描述符生成的字段规则，按同一声明校验字段类型、重复性和嵌套，并计数后再交给生成的解码器。


| 契约 | 当前版本 / 边界 |
|---|---|
| 版本 | 见 [公共契约](../contracts.md#现行版本) |
| TS SDK | 固定 upstream.lock.json 与 production.lock.json；普通 Cargo 不调用 Go |
| C ABI | 整数句柄、调用方缓冲、一次非阻塞完成通知后 EOF，不返回 Go 指针 |
| 私有分析 | Go/Rust 从同源生成；Analyze 必填 publication_root |
| 原生输入 / 冻结描述符 | FrozenInputs 包含整个项目的 publication_root |
| SDK 身份 | worker/graph、ABI/analysis、上游与 TS 提交、Go、标准库、库/header/两份 proto SHA 严格核对；fixture SDK 不进入产品模式 |

BuildContext 的 adapter 字段封入完整 CompilerIdentity 摘要。主机独立核对当前捕获的 compiler 身份，SDK 安装位置不参与该摘要。Go 的配置根可以是子目录，公开 source 路径始终相对于 capture 项目根，避免子项目的 `a.ts` 与全局 `nested/a.ts` 混淆。单元 ID 接受最多 128 字节的有界安全字符。

| 输入 / 发布 | 行为 |
|---|---|
| 显式语言 | javascript、typescript 分别 enabled；同一配置上下文只建一个 Program；未启用来源保留辅助角色 |
| 准备 | index build --prepare 的 CLI provider 启动独立 worker，读取真实配置/解析观察；不安装依赖、不运行目标构建、处理器、业务代码或插件 |
| 上下文 | 多 tsconfig、references、空根 solution、paths/extends、NodeNext、exports/imports、typesVersions、pnpm 文件型链接；根外依赖须显式声明 |
| 封存 | 目录/缺失查找、大小写、链接、文件 SHA 先验证；分析只读捕获 spool，缺失内容不能回退活源码或全局缓存 |
| 私有状态 | 所有声明根的 .code-ana 都不属于编译器视图；嵌套 Program 不观察父项目的准备 generation |
| 所有权 | RunningUnit 持有 capture 与描述符/scratch；确认进程树停止后释放；首版不加入 Java 健康池 |

| 语义 | 支持与限制 |
|---|---|
| 声明 | 21 种声明、6 种可见性；值/类型/namespace 合并组保留每份声明与重载来源；参数属性分开 lexical parameter / instance property |
| 引用 / 模块 | 编译器符号、读写/类型/namespace/typeof 角色、别名与真实 module export 表；JS JSDoc typedef/callback/import、CommonJS、重导出 |
| 调用 | 有证据的实现、声明、辅助/标准库 external、unknown 分开；参数/接口/.d.ts/any/union/错误恢复不凭名字补实现；隐式构造器仅保留 class 声明证据 |
| 关系 | extends/implements、静态调用；JSX 只有组件引用，不补运行时调用；不提供 Java CHA/runtime implementations |
| 注释 | AST/JSDoc 与内核 token 共同确定归属；正文映射保留原 UTF-8；BOM、CRLF、emoji、U+2028/U+2029 使用 JS/TS UTF-16 坐标规则 |
| 质量 | SOURCE_DEFS / REFERENCES / CALLS / COMMENTS / AGGREGATE 分别按 Program、诊断和缺口判定；普通类型错误不使注释不可用；tagged template 等明确不支持项保持 partial |

Go 封存 TSF1，文件由魔数和带四字节大端长度的类型化 protobuf 事实组成。C ABI 回传含条数、大小和摘要的小描述符。Rust 核实文件、EOF、条数、SHA 和发布来源，使用捕获源码将 UTF-8 字节范围转为 UTF-16 行列，并由已验证的来源与范围生成公开注释 ID，由类型化图行构造器组图，再通过公共 Encoder 交付。事实校验和图行交付分别认证，失败保留原 head。组件 GRA1 导出使用同一 Rust 转换器，旧 revision 的源码、注释和续页使用捕获内容。

Go 分析执行检查 context 取消与期限。TSF1 验证单条记录长度、文件大小、条数和摘要。Rust 通过公共 worker 协议通知停止，supervisor 在原生分析未退出时回收进程组。

| 验证入口 | 范围 |
|---|---|
| build-typescript-native | 固定来源、标准库、同源绑定、当前 62 项 Go 测试、c-shared、header/符号/SHA |
| test-typescript-semantics | 强制核对当前 31 项 Go 语义/资源/隔离真值，坐标与覆盖率由 Rust 回归覆盖；SDK 构建同轮日志可核对执行名单，不算第二次执行 |
| test-typescript-core | Rust 聚焦检查、实际普通/fixture ABI、取消/生命周期组件 |
| test-typescript-inputs / handoff | 公共 capture；删除活输入后真实 Go 重放并由 Rust 组图 |
| test-typescript-prepare / provider / resolution / spelling | 准备、普通/prepared 产品、多上下文与解析观察 |
| test-typescript-graph | 独立实际 SDK 事实经 Rust 转换后通过 Store/query；不能替代 CLI 产品门禁 |
| test-typescript-product | 真实 CLI 子目录/JS↔TS 调用、源码/注释、历史/续页、strict、复用、删除 |
| tests/multilang_analysis_e2e.py | TS 与 Java/Rust/Python 的实际组合；公共单候选/一次 CAS，与最后全量对照 |

本机阶段证据见 [当前实现](../current-state.md)。任务故障/资源与控制断连已取得本机证据；实际包多语言、安装和分发已通过本机门禁；analysis 2 的固定 fixture 单轮测量因 payload 上限失败；analysis 4 的切换以当前实现回执为准；组件、build-only、历史回执不代表当前正式 Native、跨平台或性能放行。


源文件和记录长度由协议校验。故障验证覆盖取消、控制断连、归档损坏及提交后 Ack 失败。安装与包入口见 [JS/TS 分发](../typescript-package.md)。


| 后续门禁入口 | 覆盖 |
|---|---|
| `tests/typescript_resources_e2e.py` | 捕获文件与 GRA1 单行边界 |
| `tests/typescript_faults_e2e.py` | 9 项：原生故障、真实取消、归档损坏、RSS/scratch、超时/断连与提交后 Ack |
| `tests/typescript_install_e2e.py` | 9 项：不可变安装、旧 inode、协议/平台/文件身份拒绝 |
| `tests/typescript_release_e2e.py` | 实际包 35 条 CLI 命令，隐藏开发路径、空 PATH、恢复与 SHA 核对 |
| `tests/typescript_package_matrix.py` | 实际包组合/资源/故障共 26 项；Java SDK 独立安装 |
| `tests/typescript_performance_once.py` | 固定输入、空状态、全进程同快照 RSS；排他 sentinel 防止重复挑选轮次；原失败保留 |

## 直接调用归属

JS 和 TS 共用最近执行区域规则。函数、箭头函数、类字段、静态块、装饰器、默认参数、枚举项和模块变量各自接收直接调用。解构初始化值只求值一次。生产锁文件额外登记 Apple clang 2100.5.3.3 与 macOS SDK 27.3 配对及 SDK 摘要，构建回执记录实测工具链。
