# 查询与 typed pipeline

daemon 绑定新查询时编译一次，独立批次每支编译一次。pipeline 先校验阶段和端点，再为每阶段生成执行计划，共享已编译的路径规则。前台和排队任务都从同一计划选择工作区文本、工作区文件或固定图版本。冻结续页只恢复请求和结果，不编译和捕获。

精确 ID 查询保留声明分支，其他事实按公开前缀选择。只有规范的小写调用点哈希才直接查二进制索引。内部目标匹配走目标列，混合外部目标仍按公开标识匹配。覆盖证据只读取未完成行，完整覆盖报告沿用原投影。

工作区文本搜索将单文件至多 64 KiB、单次合计至多 8 MiB 的小文件留在内存，超额写入私有临时目录。两条路径都核对文件身份和字节预算。已归档文本的派生索引按清单和归档键单独校验与读取，发布时仍核对缓存总额度。

> 对齐 2026-10-15。现行版本与支持范围见 [当前实现](../current-state.md)；以下验收表是需保持的行为约束，未完成能力单独注明。

调用与声明遍历按相邻 ID 分批查询 SQLite，最多保留 10,000 条查询记录并披露工作／深度截断。完整结果能放入一页时直接交付，任务事件仍可重放。search-code 在一次有序查询中按公开 ID 每批交付最多 500 条，search-text 按文件和行顺序输出，两者先保留有界记录，超出后写入私有 SQLite spool。只有实际发出 cursor 才持久化冻结页和 revision 引用。续页固定原 page ID、参数和 revision，页大小可调。

**查询从固定版本取事实，输出关系及其证据边界。下游成功不能洗掉上游缺口。**

当前 query 经 `GraphAccess` 等窄接口读取 Anatomist 逻辑投影；CLI/pipeline 使用本项目输出契约。类型/方法关系与 CHA 已有固定图回归，不在查询时重跑 javac。

`OperationArgs` 与 `Record` 是核心参数/结果；pipeline 使用枚举端点取输入，转移上阶段记录集，不复制完整向量或按 JSON 键取字段。`Record` 区分事实、调用、派发、路径、源码、文本和聚合。稳定属性由 `FactAttributes` 表达，Map 保留索引/分组用途；冻结页契约见 [公共契约](../contracts.md)。

读能力分为 `SourceContext`、`GraphAccess`、`AnnotationReader`、`OverviewReader` 和 `DependencyReader`。CommentReader、类型化注释事实、上下文归一化及存储/CLI/RPC/pipeline 路由已在 C1 源码接入，当前产品验收状态见文末和当前实现。扫描方法必须显式实现，生产读取使用有界 SQL；FILES 文本/源码只需 `SourceContext`，不实现语义图能力。

C1 的共享内核位于 `crates/comment-search`，固定 jieba-rs 0.11.0、内置词典 SHA-256 和规则摘要；索引用 search、查询用 default，HMM 开启。英文标识符保留全词并拆分驼峰、缩写、下划线及数字，统一 Unicode 小写；查询词去重且全部匹配，空词查询明确报错。调用方必须接入既有账本/取消回调，在分词临时分配前准入，不另建账户。正文复核使用原 UTF-8 字节位置；body_map 校验完整、顺序与字符边界，转义段整体映射，去除标记的间隙不高亮。公开行列从捕获源码一次顺序扫描计算 UTF-16 坐标。词典是进程内只读固定状态，无运行时替换入口；具体来源见该 crate 的 `provenance.json`。三语言生产查询、独立注释表/FTS、CLI/RPC/pipeline 和冻结分页已接通；C4 证据见当前实现。

## 语言策略

公共能力注册在 `model::LanguagePolicy`，按事实中显式 `attributes.language` 选择；缺失、null 或未知值不会按文件名、provider 或 Java 风格字段猜测。

| 语言 | dispatch | CHA / runtime-implementations | annotations |
|---|---|---|---|
| Java | `java_dispatch` 保留接收者、override、默认方法及开放世界证据 | 原 Java 策略；可实例化判断在 `java_policy` | Java annotation / meta 路径 |
| Rust | 已发布静态目标，`rust-analyzer-static`；partial 证据与 exact 过滤 | 明确 `RUST_*_UNSUPPORTED` | 明确未支持 |
| Python | 已发布静态目标，`pyrefly-static`；原 partial 证据与 exact 过滤 | 保留 `PYTHON_*_UNSUPPORTED` | 明确未支持 |
| 缺失 / 未知语言 | `LANGUAGE_QUERY_CAPABILITY_UNSUPPORTED` | 同左 | 同左 |

resolve、源码、注释检索和已记录关系的遍历继续使用公共事实与窄读端口，不要求 Java 策略。Rust 旧派发误入 Java CHA 是单独修正的既有缺陷，不能把该行为变化说成纯文件移动。公共层继续负责批量读取、预算、分页与证据传播；查询不调用编译器补结果。

`stale` 确认实际读取的图与工作区输入有差异，变更范围未知。标记省略表示目前没有已确认的过期信号。过期图上的空匹配仅说明当前索引中无匹配。理解当前实现时读工作区的完整声明，用 `rg` 或 `search text` 定位。判断变更范围时，即使省略 `stale`，也要核对 Git 状态、两类 diff、项目扫描范围和 prepared 输入。验证当前调用、引用或实现关系时，用本次索引 `published` 或 `unchanged` 回执的 revision 守卫重查。`unchanged` 后核对同一 revision 已省略标记。字段位置和续页行为见 [公共契约](../contracts.md#6-输出证据与续页)，具体取证步骤见 [code-ana skill](../skills/code-ana/SKILL.md)。

已绑定图库的默认文本回执在头部显示一次 `revision`。跨命令组合证据时，把首条响应的版本传给后续的 `--revision`。发生 `REVISION_CHANGED` 时，响应给出期望和当前活动版本，重新执行有依赖的查询。一个批次或 pipeline 可以直接固定所有查询的版本。见 [设计原则](../principles.md#已发布证据版本与新鲜度)。

## 1. 查询上下文

```text
单条查询 / pipeline / 独立批次
          |
      类型与能力预检
          |
      ReadContext（固定 revision / profile / world）
          |
      selector -> query plan -> 定向存储读取
                        |
                   语言查询策略
                        |
                   typed records
                        |
          有界阶段帧 + 证据 -> 下一阶段
                        |
                终止证据 + 本项目文本输出
```

| ReadContext 字段 | 作用 |
|---|---|
| project / revision / profile / world / scope | 隔离事实身份与选择范围 |
| read handle / reader reference | 固定数据库和源码清单，生命周期内保护对象 |
| query/stage/subject/page identity | 分页与阶段证据归属 |
| deadline / work / output budgets | 有界计算与输出，耗尽原因互相独立 |
| capability registry / policy version | 确定操作是否可用、语言派发如何解释 |

跨请求续页固定原 page 对象、revision 和查询参数；活动入口变化不切换版本。过期明确失败，不自动重算。单条 pipeline 固定一次活动图。落盘期间该 worktree 的新图查询返回 `INDEX_UPDATING`，续页继续读取已保存结果。

## 2. 模块与端口

| 组件 | 输入 | 输出 / 约束 |
|---|---|---|
| SelectorResolver | 本项目 selector、公共 key、entity/关系记录 | 精确实体或候选；`--unique` 歧义失败 |
| OperationRegistry | 命令、记录类型、能力 | explain/check；缺事实明确不可用 |
| QueryPlanner | 选择范围、预算 | 有序读取与遍历计划 |
| GraphTraversal | 批量邻接、深度/状态预算 | 路径、调用关系及实际截断原因 |
| LanguageQueryPolicy | 已发布公共事实和语言 facets | dispatch、type/callable relations、proof |
| EvidenceAccumulator | 各阶段 page/semantic/output | 保留缺口并按归属合并 |
| SourceReader | declaration/site、捕获范围 | 校验后的源码片段，见 versioning |
| OutputRenderer | typed records、证据、最终字节预算 | 规范公开投影、text/JSON、实际 cursor 与终止标记；不生成 Next |

Rust 中的 Java 策略负责解释已解析类型关系和静态派发规则，不重新运行 javac 或 Java 名称解析。P0 若发现现有 Java 查询需要 worker 未输出的信息，先补事实契约；若仍无法表达，应重新评审 D06，不能隐式启动分析弥补。

## 3. 操作族

| 操作 | 核心语义 | 特别边界 |
|---|---|---|
| search-code / resolve | 候选发现与身份确定 | 外部符号可以命中但没有可读源码 |
| structure | 声明树与范围 | 公共大纲可压缩，内部声明不可裁掉 |
| calls | 调用点投影成去重方法关系 | 不代表每次出现；方向与 scope 规则由本项目契约定义 |
| call-sites | 每次源码调用及目标/缺口 | 无目标也可读调用现场 |
| dispatch | 有依据的静态可能目标 | 开放世界、算法和预算必须披露 |
| references / annotations | 引用、读写、注解、配置关系 | 配置绑定不能伪装成源码调用 |
| type-relations / callable-relations / runtime-implementations | 语言关系与可实例化候选 | 命令名称不代表运行观察 |
| trace | 有界路径与依据 | 深度耗尽不能证明更长路径不存在 |
| source | 调用点/声明对应源码 | 调用点 ID 读取调用现场，声明 ID 读取声明正文 |
| overview | 聚合视图 | 样例不是全部关系；项目摘要不支持否定结论 |
| search-text | 配置范围文本搜索 | 独立能力，不自动补语义索引或扩张历史捕获 |

## Agent 批量查询

将计划保存为文件，用 `codeana-cli query batch PLAN.json` 执行。若要求完整结果，用 `codeana-cli query batch PLAN.json --strict`。计划文件只描述查询，不接受 `strict`。

```json
{
  "scope": "MAIN",
  "branches": [
    {"name": "relations", "operation": "calls", "selector": "greet", "direction": "in"},
    {"name": "sites", "operation": "call-sites", "selector": "greet", "direction": "in"}
  ],
  "join": {"calls": "relations", "call_sites": "sites"}
}
```


| 项目 | 约束 |
|---|---|
| 分支 | 1–8 个唯一名称，支持 `resolve`、一跳 `calls`、`call-sites`、`dispatch`、`references`、`source`。单批最多两个分支并发，共享重查执行槽、截止时间和预分配的 work／payload。默认一次执行一支，至少三个查询槽时可同时执行两支。 |
| 交付 | 文本头共享 revision、world 和 stale，分支按声明顺序列出记录、证据及状态。单分支超时、失败或受限时，仍交付其他已完成分支，并标记批次 partial。 |
| 部分结果 | 默认退出 0。指定 `--strict` 时，分支失败、证据不全或最终交付截断都退出 3，保留可用分支。检查 `partial` 及各分支的 `result`、`evidence`、`delivery`、`next`。无 cursor。 |
| 根级失败 | 活动图不存在或版本换代时，CLI 退出 1，文本给出错误和可用的版本冲突详情。 |
| 组合 | 如 `link: relations[1] -> sites[2]`，关联两端均为所在分支的已交付行。行号从 1 开始，同一关系的不同源码位置各有一条链接。调用行可用 `sites[n]` 指向当前批次已交付的完整现场 ID。未交付现场的 ID 在调用行原位输出。 |
| 限额 | `max_records` 默认且最多每分支 100 条。整体 `max_output_bytes` 默认 32 KiB，包含终态和关联。超限按声明顺序保留可交付前缀，`delivery-limit` 区分记录数和字节限制。计算或交付受限时显示 `next`。用同一 revision 缩小分支、范围或关联后重发。 |

批次不创建可重连任务。客户端断连会取消在途分支。依赖上一步查询结果的场景继续使用下面的 typed pipeline。

前台 `call-sites SELECTOR` 默认按 world、文件和 caller 分组，并合并现场及绑定中值相同的已知字段。组头 `site-fields` 共享连续现场中的完全同值字段。每次调用仍有独立 ID、位置和绑定状态。`--detail` 展开证明。续页恢复初始投影，可按页导出。

## 4. pipeline 与证据

| 读取方式 | 证据与边界 |
|---|---|
| `source SITE --before 10 --after 5` | 从调用首行向前、末行向后取整行。每侧 0–100，缺省为 0，到文件边界停止 |
| `source SITE --owner` | 取同一 world 和文件中已记录的所属声明范围。部分 Python 声明只含名称，需查看正文时用行窗口。与窗口互斥，缺少精确范围时报告缺口 |
| `source --path FILE --lines 1:8` | 读取当前工作区，不绑定图版本 |
| `call-sites` → `dispatch` → `source --from target` | 按 revision、包含 world 和摘要的源码身份、范围、模式自动合并相同片段。正文和来源通过 `fragment` 对应，长正文仍可分块 |

现场与候选记录的 `site_evidence` 分开列出静态绑定、绑定证据是否完整、候选枚举状态和原因。只查现场时枚举为 `not_requested`。派发的 `complete` 仅表示所选策略内枚举完成。开放世界、动态目标和计算受限仍可能存在未知候选。

来源行记录从 1 开始的各阶段 `input_rows`、`call_site` 和 `target`。未解析或无法读取时查看 `reason` 和 `next`。派发结果为空时，现场记录 `no_candidates` 或 `computation_limit`。其他文件覆盖不全的原因留在汇总里。正文与来源共同冻结，读完所有页再关联。交付是否完整看 delivery，计算限制看 evidence。单查和批次也接受调用点窗口与所属声明选项。图上读取工作区正文始终校验整文件哈希，显式 archive 缺失时返回缺口。

Java 的 `wiring` 按接收者字段关联注入点、装配边和匹配的 Bean。限定符只提供支持证据，CHA 仍枚举其他合法实现。匿名创建保留构造目标，`anonymous_implementation` 与 `anonymous_overrides` 提供导航线索，不能据此判断回调执行。

`calls main` 返回调用关系。下一行 `source --from site` 展开关系上的现场。`call-sites main` 已逐条返回现场，下一行直接写 `source`。单独查询派发时，把现场 ID 传给 `dispatch SITE_ID`。工作区文本和概览没有可供下游导航的端点，只能单独成行使用。

把下面两行保存到 `query.txt`。

```text
resolve main --unique
source --from entity
```

用 `codeana-cli query pipeline query.txt` 执行。查询帮助的 `Stage options` 列出阶段可用选项。把 `--revision`、范围和交付限额写在外层命令。trace 的 `--target` 与正文操作的 `--source-mode` 写在对应阶段。下一页使用 `codeana-cli query pipeline --cursor CURSOR`。它继承原请求和冻结记录，继续使用原版本。

```text
search-code ---- entity ----> resolve ---- entity ----> source
   缺口 A                        缺口 B                    读取成功
                                                         |
                                  最终证据 = A + B + source 证据

call-sites ---- call_site ----> source        读取现场
calls -------- call_relation -> resolve       导航到另一端方法
```

| 约束 | 实现要求 |
|---|---|
| 类型组合 | 执行前按记录形状校验端点。overview、source、search-text 为终止阶段。trace 可选 caller 或 callee，及各自的 parent 或 target 别名 |
| 有界帧 | 达到中间记录预算就终止并披露；不靠无限列表连接阶段 |
| cursor 生命周期 | 先关闭本阶段 cursor，再交付有界帧；异常与取消也关闭 |
| 证据传播 | 阶段分别披露枚举、语义和计算缺口。上游没有可用端点时，正文阶段显示 `skipped` |
| 稳定排序 | 使用公共身份与明确位置排序，不依赖 rowid / hash map 遍历顺序 |
| 部分输出 | returned 只计实际完整输出；元数据超预算返回明确的本项目错误 |
| 续页 | 仅从 cursor 读取原请求和冻结记录。原 pipeline 文件可移除 |

Rust 和 Python 的声明、调用点和注释由原始 UTF-8 字节换算为一基 UTF-16 行列。查询使用同一换行规则处理 LF、CRLF 和裸 CR。

非流式结果使用 `Record::query_cmp` 比较各记录族的业务键，不使用展示 JSON 排序。具体键和冻结页 `order_policy` 见 [公共契约](../contracts.md#6-输出证据与续页)。实体身份与 world 使用不同 newtype；producer 未知状态原样保留，不按未知字符串猜测已解析。

当枚举完成、语义充分、计算和输出未限制且操作允许时，空结果才支持所选静态模型内的否定结论。不能将其升级为运行时行为不存在。

## 5. 验收

| 场景 | 期望 |
|---|---|
| 同一方法对两个调用点 | calls 一个关系，call-sites 两次出现 |
| 上游解析缺口，下游 source 完整 | 上游限制仍存在 |
| 发布发生在两个 stage 之间 | 整条 pipeline 保持原 revision |
| 阶段/源码/输出预算耗尽 | 分别记录计算、枚举、输出边界，不混成一个 truncated |
| 阶段参数错误 | stderr 给物理行号、操作和涉及的选项，退出 2 |
| 调用关系翻页 | 每页重建 caller 和文件头，保留完整关系及现场，按最终编码计量 |
| Java 派发回放 | 按 Java fixture 的预期候选、proof、开放世界和预算行为断言 |
| 外部目标无源码 / 未展开宏 | 返回具体不可用原因，不报告完整空结果 |

公开布局、默认限制和退出码由本项目 fixture/golden 验证，见 [公共契约](../contracts.md)。Anatomist 的历史输出设计仅供参考，无协议兼容验收要求。

### 当前新增查询选项

`search code` 的名称模式可只用声明筛选，例如 `search code --path 'src/**' --kind method`。省略搜索词时至少提供一个有效筛选。`--in comments` 和 `--in names,comments` 均要求搜索词。pipeline 首阶段遵循同一规则，筛选写在外层命令。

`search text PATTERN --regex --ignore-case --path GLOB --context N` 在捕获 UTF-8 字节上匹配，默认仍为区分大小写的字面量；正则采用 Rust regex 语法，模式最多 16 KiB、上下文最多 100 行。匹配和取消按有界批次执行，结果流入 SQLite 固定页；续页不重新捕获工作区。字面量至少 3 个字符时可使用内容校验的 FTS5 trigram 派生缓存，随后逐行复核捕获字节；短词、正则、忽略大小写及超过 16 MiB 的捕获走扫描路径。缓存最多占用现有派生缓存的 256 MiB 磁盘配额，任务内索引上限约 128 MiB；缓存不可用不会改变匹配语义，取消与源码 hash 漂移仍拒绝。无效 UTF-8 文件始终保留在候选中，避免丢失编码缺口。

单查和 pipeline 在正文操作上使用 `--source-mode worktree|archive`，批次在正文分支中使用 `source_mode`。默认 `source` 验证工作区字节是否匹配索引哈希，默认 `search text` 搜索请求目录的冻结捕获。`--revision` 只检查当前活动图。显式读取归档时，`source` 对未留存正文返回 `SOURCE_UNAVAILABLE`，`search text` 对缺失正文返回 `enumeration=false` 和 `body_not_archived`。

工作区 `search text` 可在缺少项目配置时按默认范围扫描。要细读文本命中的行，单独运行 `source --path src/App.java --lines 8:16`。行从 1 起算并包含两端。原文保留换行，续页固定捕获时的字节。读取明确点名的工作区文件可绕过扫描和 Git ignore；路径须在项目内且各段不经过符号链接。

`search comments` 和按注释检索的 `search code` 用工作区原文计算高亮。已编辑的文件与索引哈希不符时，即使 `--revision` 匹配也返回 `SOURCE_HASH_MISMATCH`。可用 `source FILE --source-mode archive --revision R` 读取该版本留存的正文。

外部符号使用稳定的 `external:` ID。`resolve`、调用关系、调用点的目标，以及普通关系在有外部目标时返回 `target_kind` 和 `target_origin`。来源包括 Java 的 JAR 和 JDK、Rust crate、Python 模块和桩、JS/TS 包和声明。Java JAR 来源带原始 SHA-256，有唯一 Maven 坐标时也返回坐标。限定 world 或 module 时，解析汇总该范围内的证据。证据缺失或互相冲突的字段返回 `unknown`。

`overview` 直接查询项目摘要或用 `--section modules|packages|dependencies` 聚合索引。所有视图可用 scope、world、module。分组视图可用 `--package` 或 `--package-prefix`，其中 packages 和 dependencies 可用 `--package-depth`。packages 的默认文本将包名和声明数放在同一行，例如 `package app.storage declarations 12`。包依赖按已发布的引用、调用目标和关系 occurrence 计数，支持 `--direction in|out|both`、`--package-depth N`，以及逗号分隔的 `--relation`：type/reads/writes/config/all/calls、原关系名或 Fact IR 名。all 合并普通引用、type、reads、writes 和 config，排除调用与继承。复合读写同时命中 reads 和 writes，组合筛选只计一次；未知组或空项报错。最多 10000 个聚合组，超限明确拒绝，不把部分计数冒充完整。当前 dependency 的 module/scope/world 选择约束事实来源；包方向过滤选择源包/目标包。

`references` 默认按 all 读取 incoming occurrence；`--direction out|in` 显式选择方向，`--relation` 支持 `type,reads,writes,config,all` 等引用分组，不接受调用和继承关系。用 `calls` 查调用，用 `relations type` 查继承。显式 config 查询同时读取 Reference 与 StructuralRelation，保留配置关系 occurrence；incoming 不裁掉其他模块的调用方。CLI 通过 `reference-options-v1` 检查服务端能力。

Bean、Spring/SOFA XML、MVC 和 handler 的公开配置节点保留 Facet 类型，可按名字/签名定位、search-code、structure 和 source 读取。语法、绑定、类型辅助 facet 不参与实体发现或结构树。配置节点的选择范围和属性从当前 Anatomist 逻辑投影读取；旧物理 schema 需要空 home 重建。raw type/binding/syntax 图查询不支持。

`annotations ENTITY --meta` 在直接注解 occurrence 上展开元注解，保留 `direct`、`meta_depth` 和 `via`。同一 occurrence 的不同路径分别返回；路径内防环，固定最多 16 层，达到深度或工作预算明确披露枚举缺口。元注解先由直接 occurrence 的公开 hash/ordinal 定位主机记录的分析单元，再在该单元内按 annotation/meta 对合并跨 producer 重复记录；缓存按单元/world/producer 隔离，不按全项目同名 FQN 借用定义。直接注解未精确绑定时保留 possible 现场，不按名字扩展；任一元注解路径经过不确定边，后续精确边也不能恢复完整证据。属性值为 null，来源位置仍是直接注解现场。pipeline 对应阶段使用 `--meta`；其他操作设置 meta 拒绝。gRPC ReadCommand 字段 25、Stage 字段 8，以及 `annotations-meta-v1` 能力检查确保选项被传递。


### Java 层级和静态派发

| 命令 | 参数与结果 | 边界 |
|---|---|---|
| runtime-implementations | 反向遍历 extends/implements；默认只返回可实例化的 entity，`--instantiability yes|unknown|all`。`runtime_implementation` 保存理由、深度和原关系 ID 的 proof。 | 不返回种子；穿过抽象类/接口；module/scope/world 选种子，不删除其他模块的后代。未知类型不能猜成 class。 |
| type-relations / callable-relations | 默认一跳。指定 `--depth N` 时须同时启用 `--transitive`，逐层返回去重关系。 | 保留环边；边未枚举完时披露 depth，不能把已访问端点误当作所有边已返回。incoming 不过滤其他模块来源。 |
| dispatch | `--algorithm auto|exact|cha`；CHA 根据接收者类型、运行时具体类型和继承路径选择方法，最近的类声明优先，抽象声明遮蔽默认方法，子接口默认方法遮蔽父接口。 | 原确认绑定与 possible 候选分开；`proof` 是 callable 路径，`type_proof` 是类型路径。static/private/final/constructor/super 保留精确派发。 |
| dispatch | `--analysis-world workspace-open|workspace-closed|classpath-open`；默认 workspace-open。 | 与捕获 world 的 `--world ID` 分开；closed 是显式的工作区穷尽假设，不是运行时观测。覆盖缺口和预算仍保留。 |

层级邻接、声明和方法按最多 500 端点批读；CHA 的相关类型闭包预读后，各运行时类型的方法优先级在任务内缓存中计算。1200 个实现的独立固定图用例断言 1201 条结果及少于 60 次读取，避免按每个类型查询 SQL。最大 depth 为 32；工作/结果限制分别披露。pipeline stage 接受 instantiability/transitive/algorithm/analysis_world，非法命令组合预检失败。

对应协议字段为 ReadCommand 26/27/28/29 和 Stage 9/10/11/12。CLI 检查 runtime-implementations-v1、relation-transitive-v1、java-dispatch-v1、java-analysis-world-v1；旧 daemon 缺能力时明确拒绝。

## 紧凑图库与 FTS

当前 `nodes` 是视图，没有可用于 FTS 联接的 rowid。`search code` 先用 node_names 的 rowid 定位 `graph_nodes.node_pk`，再映射公开 id；读者只返回逻辑字符串列。FTS 仅为候选筛选，最终字面子串语义不变。公开 FTS 回归与同库六项查询已验证；内部整数主键不成为输出或分页身份。

## Python 查询边界

Python 导航/结构/调用使用已发布声明、包含、引用和直接继承事实。dispatch 保留 Pyrefly 静态目标和未知分支，不使用 Java CHA；显式 `cha` 和运行时实现枚举返回不支持。构造调用绑定类声明，不声称穷尽运行时 `__new__` / 元类行为。

## 累计资源与直接递归

生产查询使用根操作持有的 `ResourceBudget`，子查询和 pipeline 共用。扫描提供 `BoundedRead`，区分完整读取、已解码记录和资源停止；计费、配置及退出语义见配置文档“查询累计预算”。聚合在读取未完成时不返回中间计数，selector 需要读取完整候选集才能断言唯一。受限结果可冻结，但每页保留原 `resource_usage`，不重新读取配置或恢复计算。

新生成的调用关系（含 trace/pipeline/impact）在完整非空 caller/callee 方法 ID 相同时携带可选 `recursion: "direct"`。关系身份、排序和导航不变；旧页缺字段仍可读。该字段只表示静态直接自调用，不证明运行时执行或退出条件；字段缺失不能排除间接递归。

## 源码注释查询（C1 已交付）

```sh
codeana-cli search comments "库存不足"
codeana-cli search code "库存不足" --in comments
codeana-cli search code "库存不足" --in names,comments
```

search-code 默认 names，沿用公开 ID 顺序和流式冻结；comments 路径目前有界计算后冻结，最多 10,000 条并披露截断。search-comments 返回类型化 CommentMatch，包含 comment、原源码命中范围、links；不附带 source 窗口；按文件、字节起止、world、comment ID 排序。公共分词模块固定词典，关键词 AND，FTS 候选必须经原正文复核。孤立注释可检索；代码投影只采用 documents/enclosing_callable 中实际存在的公开声明，保留所有注释证据。不计算前置／行尾语句关联。

CommentReader 只负责当前 revision 的有界事实/关联读取；源码读取继续校验 manifest hash。[query.comments] 与注释专用上下文参数已删除；旧配置／参数明确拒绝。按 symbol 和同一 revision 使用 source 按需读取完整声明，长声明需读取全部分块。旧注释分页游标拒绝并提示重新查询。pipeline 的 search-comments 可作为首阶段，以语言提供的声明链接进入后续阶段，不能给孤立注释猜测声明。COMMENTS 覆盖独立于绑定覆盖；Java/Rust/Python/JS/TS 均已接入。

prepared 输入降为 files_only 时，纯注释查询也必须披露 `comment_inputs_unavailable:模块:scope`。CommentReader 从当前 revision 的 `inputs.unit.*` 元数据读取冻结 roots，再结合 `codeana-inputs/AGGREGATE` 回执判断所选路径、模块、scope 与 world；不读取现行 inputs.json，不把模块名猜成目录。健康子目录保持完整，失败目录的零命中不能宣称语义穷尽；已保存的查询页保留原来的缺口。读取/解码/比较接续原预算及取消。

## CLI 投影 v2

查询模块声明输入字段，应用组合执行和交付参数。CLI 将可写入类型化 Stage 的字段与各操作的查询字段取交集，同一结果用于帮助和本地校验。用 `-h` 看常用选项，用 `--help` 看完整限制和阶段选项。Git 核对和刷新指导见 [code-ana Skill](../skills/code-ana/SKILL.md)。

查询批量补充调用现场的源码范围。`calls` 和返回调用关系的 pipeline 在 text 页中为连续且同 caller、同文件的关系共享文件头。混合文件或位置缺失时按关系展开。现场 ID、次序、次数、坐标和递归标记随记录保留。call-sites 附带同 world 的既有绑定事实，未知不猜目标，不额外执行 CHA。原文按 UTF-8 边界分块，公开范围为 UTF-16 行列，text 合并连续块。最终编码计量完整页，每条关系整体交付，过大的单条关系可用 call-sites 查询现场。枚举状态随原始计算结果冻结。


`source` 在一次读取中完成原文哈希校验、位置换算和片段输出。默认先校验当前工作区路径和内容哈希。按需显式选择 `--source-mode archive` 或在批次分支设置 `source_mode`。版本守卫独立检查当前图库。单次查询或单个批次分支可复用最近一份已校验源码及位置表，原文缓存最多 8 MiB。坐标检查点缺失或损坏时，查询按预算扫描原文。命中缓存也要检查来源和取消状态，并为位置查找和输出计费。


JS/TS 使用静态 LanguagePolicy，支持声明/引用、导入导出、继承/实现、calls 的 in/out 方向、逐次 call-sites、源码和注释。实现、声明、外部和 unknown 保留各自证据；JS↔TS 关系不按标签裁掉。JSX 组件引用不表示运行时调用，CHA/runtime implementations 明确不支持；质量按单元实际 coverage 披露。

前台、后台和单段 pipeline 的工作区文本搜索先校验指定的活动图版本，再冻结工作区文件。捕获与搜索共用预算。版本冲突在捕获之前返回，已绑定版本的预算回执保留版本与 stale 状态。

图查询和 batch 分支在读图前把请求转换为对应操作的参数。pipeline 在第一段读图前编译所有阶段，每段只替换前一段产出的选择器。范围过滤和分页预算共用同一套类型。游标继续序列化原请求。

## 声明可见性

`search code --visibility` 和允许声明过滤的 pipeline 按已入库字段精确匹配。`package-private` 等价于 `package`。通用值包括 `public`、`protected`、`private`。Rust 支持 `crate`、`restricted`，JS/TS 支持 `module`、`namespace`、`local`。后五个值需要 daemon 声明 `visibility-rust-js-ts-v1` 能力。

范围内无匹配声明时返回空记录并保留覆盖证据，例如仅含 Java 的图按 `crate` 过滤。未知值返回 `INVALID_VISIBILITY`，不接受声明过滤的操作仍拒绝该参数。

## 直接调用归属

`call-sites`、`calls` 和 trace 只走直接调用。先用 `structure` 找到闭包、初始化块或参数，再按它的 ID 查询。`source SITE --owner` 返回该区域，单查、批量和流水线共用定位逻辑。批量查询必须选定 world。Java 虚调用保留已解析绑定，声明所属类型不明时停止扩展并报告 `owner_unresolved` 或 `owner_ambiguous`。空分支保留调用点的 `missing_binding`、`partial_binding` 或资源限制。

## CLI 投影 14

默认文本用于定位和下一步查询。声明行按文件及 world 分组，展示名称或真实签名、范围、可复用的引用。摘要 JSON 的声明和调用现场使用项目相对 `path`、完整 `id`、`world` 和 `range`。结构查询保留直接父节点。调用现场保留直接调用方、现场证据和目标绑定。端点缺失、partial、stale 和分页状态始终需要核验。

| 输入 | 用途 |
|---|---|
| `search code Stock --ids` | 只看身份和证据。适用 search code、resolve、structure、call-sites |
| `search code Stock --count` | 统计分页前的逻辑记录。证据不完整时文本带 >=，JSON 给出 exact=false。source、overview、pipeline 和 search text 不提供计数 |
| `resolve @51683cea --revision REV` | 按当前项目固定图的短引用查完整身份。示例引用仅演示格式 |
| `resolve src/Stock.java:42:8 --unique` | 一基 UTF-16 位置，优先最内层声明。省略列时列出该行候选 |
| `query 'resolve main --unique \| structure'` | 引号外的管道符分段，遵循文件版阶段规则，不运行 shell |
| `query pipeline -` / `query batch -` | 标准输入，分别限 1 MiB 和 128 KiB |
| `--detail` / `--debug` | 完整业务视图 / 前台查询诊断视图。显式脚本可叠加 --json |

批次根级 `selector` 为缺少选择器的分支提供默认值，分支显式值优先。仍使用同一个 revision，分支数量、合并和失败语义不变。内联查询在一个命令行参数中写完整阶段，续页仍用 `query pipeline --cursor CURSOR`。

短引用由 @ 加至少八位小写十六进制组成。它与 trace 的局部行号 [1] 分开。不同 revision 的公开身份和可用前缀长度可能变化，跨命令调查传递完整 revision。若前缀冲突，使用更长引用或完整 ID。未建立导航索引的记录保留全称。

输出视图由初始查询固定，续页省略视图选项。计数、仅身份和诊断模式只用于前台，计数与仅身份不能叠加 detail。search code 在要求计数或仅身份时按相同过滤器有序读取 ID，预算仍逐行计入。其余视图沿用类型化语义结果，流水线中间阶段不会因最终展示省略字段。
