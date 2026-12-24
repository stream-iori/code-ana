# 多语言语义准确性与源码取证优化计划

**待实施。索引负责定位符号、调用和跨文件关系，`source` 按需返回可核验的源码片段，Agent 结合上下文判断局部业务逻辑。** 六种语言共用 Rust 查询实现，仅在已有语义或坐标有误时修改对应适配器。

```text
call-sites ─┬─ source                         调用表达式
            ├─ source --before 10 --after 5    前后文
            ├─ source --owner                  所属声明
            └─ dispatch → source --from target --deduplicate
                                               候选实现及全部来源
```

不建方法体或局部变量索引，不新增专用 GRA1 行、图库表、覆盖类别或配置。实参、赋值和前序退出通过源码阅读判断。查询期间不解析 AST、不启动编译器。允许破坏性变更，只升级实际受影响的协议和语义版本。

## 实施清单

### S0 固定基线与失败样例

- [ ] 固定代码、工具链、SDK、协议、配置和输入摘要。六种语言分别准备本仓最小样例，标明预期调用点、引用、源码范围及已知缺口。
- [ ] 通过真实 worker → SQLite → CLI 复现引用漏查、同一行注入点合并、逐调用点证据丢失和重复源码交付。保留原始失败回执。

| 调研线索 | 产品回归要验证的结果 |
|---|---|
| [关系筛选](../crates/query/src/lib.rs)与[存储映射](../crates/storage/src/graph_query.rs)的独立探针显示显式筛选遗漏部分关系 | S1 单查、组合筛选和聚合均保留正确的出现次数 |
| [装配派生 SQL](../crates/storage/src/graph_candidate/derivation.rs) 在内存样例中只保留 8 条候选中的 4 条 | S2 四个注入点各保留两个候选，全量与增量一致 |

### S1 修复引用与调用证据

- [ ] 统一 `references`、`overview`、pipeline 和 [compare 定向核验](../crates/application/src/compare/binding.rs) 的引用分类。普通 Git 声明对比继续由 [compare 计划](compare-declaration-refactor-plan.md)负责。
- [ ] JS/TS 的 `READS_WRITES` 同时命中 `reads` 和 `writes`，组合查询按一次出现计数。核对已有引用中的复合赋值、自增自减、字段和索引访问，修正错误分类。
- [ ] Go 与 JS/TS 的 `USES_TYPE` 命中 `type`。按生产者和语义角色区分 `REFERENCES` 中的类型、反射与普通引用。`all` 包含普通引用，排除调用和继承。
- [ ] 保留原始关系、world、坐标与真实次数。逐调用点区分绑定、候选枚举、计算限制和交付截断。未知、动态和零候选现场都保留原因。

### S2 修复 Java 与框架证据

- [ ] 区分字段、构造参数和方法参数的注入点身份。派生与复用 `WIRES` 时保留注入点 ID、参数序号、限定符、资源名、文件、完整范围和出现序号。
- [ ] 关联接收者字段和注入点。限定符命中作为支持证据，保留其他合法 CHA 候选。XML 属性引用定位所属元素并核验原始文件摘要及范围。
- [ ] 用同一行两个字段、同一方法两个同类型参数和两个实现，核对 **4 个注入点、8 条候选**。更换限定符后对照全量和增量，另测 Spring、SOFA 单独及组合开启。
- [ ] 从创建现场导航到匿名实现和编译器确认的覆写，保留原构造目标与次数，不据此推断回调执行。绑定、声明常量、构造器委托、Maven、诊断和内存优化由 [javac P0–P6](javac-optimization-plan.md)跟踪。

### S3 增强 source 局部读取

| 命令 | 状态 | 读取范围 |
|---|---|---|
| `source <ID>` | 已有 | 声明或调用现场 |
| `source --path FILE --lines 10:30` | 已有 | 当前工作区指定行 |
| `source <SITE_ID> --before 10 --after 5` | 计划新增 | 多行调用起止行及前后整行 |
| `source <SITE_ID> --owner` | 计划新增 | 通过现有 caller/parent 关系读取所属声明 |
| `source --from target --deduplicate` | 计划新增去重选项 | 在 pipeline 中合并相同目标片段，保留全部来源 |

- [ ] 复用[现有范围和位置换算](../crates/query/src/source.rs)。前后行数分别取 0–100，未指定的一侧为 0，文件边界自动裁剪。行窗口与 `--owner` 互斥，均仅用于调用现场。缺少请求所需的精确范围时报告缺口，不能静默扩成整文件。
- [ ] 保留整文件哈希校验、显式归档、累计预算和冻结分页。局部读取只缩小返回范围，本期不改磁盘读取方式。工作区正文与索引不符时拒绝拼接，归档缺失时不替换成当前文件。
- [ ] 启用 `--deduplicate` 时按 revision、world、源码身份与摘要、范围、读取模式合并相同片段。保留所有输入位置、调用点和目标声明，来源随正文冻结。

### S4 扩展批量查询与证据追踪

- [ ] 为 `query batch` 增加 `dispatch`、`references`。单查、batch 和 pipeline 共用适用的 source 参数及校验。保留 8 分支上限、单 world、共享预算、失败隔离、请求顺序和严格模式。
- [ ] 在 [pipeline](../crates/query/src/pipeline.rs) 合并选择器前保存来源。个别目标未解析、无源码或受限时继续交付其他可用结果，逐现场保留原因和后续动作。根级版本冲突、取消和无效计划沿用现有错误处理。
- [ ] 验证 A、B、C 指向同一实现，D 指向另一实现，E 未解析。启用去重后应交付两份正文、四个可追溯来源和 E 的缺口，跨页不丢失。Java 保留 CHA，其他语言沿用各自静态策略。
- [ ] 同步 CLI、gRPC、公开投影、帮助和 [Agent 查询指南](../docs/skills/code-ana/SKILL.md)，区分按图版本读取和按路径读取当前工作区。

### S5 只读核验新鲜度与综合验收

- [ ] 增加 `doctor --verify-inventory` 和 `doctor --verify-content`，可单独或组合使用。固定已发布 revision，按[输入证明](../crates/config/src/capture/freshness.rs)核对增删、配置、环境及已索引文件摘要。不得修改活动图、隐式准备输入或运行目标构建。
- [ ] 分项返回总数、前 20 个路径和截断标记。确认变化返回 `stale` 并保留其他缺口，无法核验返回 `unverified`，全部请求项一致才返回 `verified`。未执行、读取失败、超时和取消均不得算作一致。
- [ ] 先验 Java，再逐语言验证下表，最后跑五后端混合工程。共测引用、逐现场证据、局部源码、去重、批量、分页和新鲜度。按后端已有边界对照全量、增量、复用、删除与续跑。
- [ ] 覆盖 CRLF、BOM、中文、emoji、Unicode 换行、长方法、多行调用、同路径多 world、哈希不符、归档缺失、预算耗尽和版本切换。

| 语言 | 专项验证 | 新鲜度输入 |
|---|---|---|
| Java | JDK 8/17/25 绑定、匿名实现、Spring/SOFA 和 XML | 源码根、资源、Maven 清单、classpath、工具链 |
| Rust | HIR 引用、trait 未知派发、多 world | crate、feature、cfg 和冻结输入 |
| Python | 动态目标、普通引用、定义与读取 | 包根、`.py`、`.pyi`、`py.typed` 和解析环境 |
| Go | 类型引用、复合读写、接口、go/defer | 模块文件、候选源码、标签、平台和测试变体 |
| JavaScript | 复合读写、动态属性、JS↔TS 调用 | 配置、目录枚举、缺失查找和链接 |
| TypeScript | 类型引用、重载、声明与实现 | tsconfig、项目引用和依赖声明 |

## 验收与回填

- [ ] 固定自建输入、预算、工具链与产物，基线和候选各用独立空 home 测一轮。记录查询耗时、源码读取次数、交付字节、进程树峰值内存和索引耗时。按[性能计划](performance-optimization-plan.md)调查回退。
- [ ] 同步实际受影响的架构规则、用例登记、覆盖映射、[契约](../docs/contracts.md)和模块说明。定向测试后运行 `just check-style`、`just check-docs`、`just test-preflight EVIDENCE`、`just test-pr BASE EVIDENCE`，最终按[实施与验收](../docs/delivery.md)运行 `just test-verify BASE EVIDENCE`。
- [ ] 每批在 `target/multilang-semantic-evidence/<阶段>/<批次>/` 保留原始失败和复测回执，按实际结果勾选任务。六语言和混合工程分别登记，开发验证不代表正式放行。

| 阶段与提交 | 输入与产物 | 预期与实际 | 回执与剩余风险 |
|---|---|---|---|
| 待实施 | — | — | — |

## 参考来源

2026-12-24 调研基于 code-ana `a5dca92` 和 Anatomist `5a0b191..dcb4e83`，排除 ATC。仓库参考基线仍为 `4a903272c22083585107e982f2899ed03a280aa2`。移植时逐文件核对提交、SHA 和本地改动，维护[来源清单](../lang-java-adaptor/upstream-sources.json)。

| Anatomist 提交 | 取舍 |
|---|---|
| `0a365aa`、`1b2ae9f` | 诊断、资源及故障边界归 javac 专项 |
| `4b11a1e`、`2f1c92b` | 借鉴逐现场完整性、框架证据、匿名实现导航和清单核验 |
| `09c4385`、`719f894`、`2c1cf14` | 借鉴来源追踪、批量查询和失败隔离 |
| `eaaccc9`、`dcb4e83` | 取局部阅读场景与行窗口，实参和控制结构按需读源码 |
