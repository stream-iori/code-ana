# 索引内存与断点续跑改造计划

**首轮已实现 Java Spring XML 逐文件提取、装配关系按目标查询，以及四后端共用的完整单元续跑。** Java 单元内部续跑按第 4 节取证，其他后端的容量与内核分批按第 5 节推进。

| 首轮验证 | 结果 |
|---|---|
| Java 8 Native/G1，48 份 XML、960 个 Bean | 独立空 home 各测一轮，规范化逻辑图一致。进程树峰值 RSS 从 351.6 MiB 到 340.0 MiB，观测总耗时从 13.01 秒到 18.17 秒。多模块容量、暂存盘峰值和装配扇出仍待取证。 |
| 公共续跑 | 四后端共用 `index --full --resume`。故障测试覆盖归档重命名前后、图库提交后与任务回执落盘前，验证旧图库、续跑逻辑图和发布次数。 |

验证范围和回执见 [当前实现](../docs/current-state.md#java-资源提取与完整单元续跑2026-12-08)。本仓代码可直接实施与验收。

```text
冻结输入 → 编译或求解 → 事实提取 → 校验完整单元 → 私有候选 → 原子发布
            ↑               ↑             ↑
      单独测内核峰值    按自然边界释放    公共续跑从这里复用
```

## 依据与改动范围

| 已核对的事实 | 实施含义 |
|---|---|
| code-ana 已有冻结输入、有界图行、`VerifiedEnd`、临时候选和活动库原子发布。单执行单元直接流式进候选，多单元使用主机归档。 | 完整单元续跑由 Rust 主机持久化归档，四个 adaptor 复用同一接入。单 Java 单元即使包含多个 Maven 模块，也可能只有一个公共执行单元。 [公共执行器](../crates/application/src/indexing/execution.rs) · [行交付](../docs/modules/graph-io.md) |
| Java XML 和装配关系存在已定位的全量集合。Rust 历史自索引曾在 256 MiB 限额下停在 `bindings`。Python、JS/TS 已有小 fixture 单轮数据。 | Java 先落地，Rust 优先补阶段测量。各语言的大输入收益按对应版本和 fixture 取证。 [当前实现与历史回执](../docs/current-state.md) |

下文保留设计伪代码、实施步骤与后续验收目标。检查点实际接口见 [持久化实现](../crates/storage/src/index_checkpoint.rs)。

| 顺序 | 交付 | 范围 |
|---|---|---|
| 1 | Java fixture 与分阶段基线 | 测量脚本、fixture、逻辑图对照。小，可单独提交。 |
| 2 | Java XML 提取、Java 装配关系查询 | 两项各自验证。XML 主要改 Java adaptor，装配关系主要改 Rust storage。小到中。 |
| 3 | 公共完整单元续跑 | `application`、`graph-io`、`storage` 和 CLI／daemon 路由。四后端产品回归，adaptor 直接使用现有行交付。中，独立提交。 |
| 4 | Java 单元内部续跑 | 仅在单 Java 单元中断的重算成本达到立项条件时启动。Java adaptor、Java worker 与主机检查点接口。大，独立实施。 |
| 后续 | Rust、Python、JS/TS 的容量与分批方案 | 从各后端测量开始，证实热点后按后端独立实施。 |

## 1 建立 Java 测量基线

- [ ] 用本仓自建 Java 8 fixture 覆盖两类负载。多模块 `MAIN/TEST`、跨模块调用和冻结 classpath/JAR 用来观察编译与求解。多 XML、跨文件 `ref`、同名 Bean、工厂 Bean、Spring/SOFA 和注入目标扇出用来观察资源提取与发布。包含零输出文件和至少一个可定位的诊断。
- [ ] 复用现有采样和逻辑图对照。回执保存输入、有效配置、JDK、SDK 和二进制摘要、预算、阶段耗时、同一采样时刻的进程树 RSS、各角色 RSS、私有暂存盘峰值及逻辑图摘要。阶段至少区分捕获、javac、Java 提取、资源提取、图行交付、候选、`promotion_wiring` 和事务提交。对重叠阶段记录区间。 [进程树采样](../scripts/java-performance-monitor-single-v2.py) · [图对照](../scripts/java-graph-storage-acceptance.py)
- [ ] 性能按基线和候选各一轮，使用相同冻结输入、预算与执行环境，各从独立空应用 home 出发，Native 采用同一测量口径。先做功能验证再测量，原始失败回执保留。对每笔改动同时核对目标阶段、端到端耗时和暂存盘增量，依据本仓结果决定是否合入。

## 2 降低 Java 索引内存

### Spring XML 分批产生事实

- [ ] 先测 `AnalysisSession.extractResources` 中的视图构造和 Spring 解析分别占用多少。按冻结文件的现有稳定顺序建立轻量 Bean 目录，保留跨文件的别名、同名歧义、工厂产物类型、模块和 scope。按文件读取并输出事实，文件处理完即释放完整 XML 结构。对 Bean 和符号走必要的点查，压缩重复复制的范围。 [Java 资源入口](../lang-java-adaptor/java-bridge/src/main/java/dev/codeana/adapter/AnalysisSession.java) · [Spring 分析器](../lang-java-adaptor/framework-spring/src/main/java/com/anatomist/framework/spring/SpringXmlAnalyzer.java)
- [ ] 先缩短解析结果寿命，再根据采样判断是否要拆 `ExtractionResult`。若事实仍是峰值，把批次交给 producer 私有暂存，成功后再接入 graph projection。扩展可恢复异常按现有策略丢弃对应 producer 的部分结果并保留诊断，资源硬失败沿原失败边界上抛。核对二次解析的 CPU 与输入开销，继续使用冻结字节和现有 XML 预算。 [扩展执行入口](../lang-java-adaptor/analysis-core/src/main/java/com/anatomist/framework/ProjectAnalysisRunner.java)
- [ ] 用 Java fixture 验证跨文件和跨模块引用、重复 Bean、工厂方法、继承属性、SOFA、坏 XML、取消和资源上限。固定 public ID、owner、world、坐标、诊断与 coverage。验证一次 XML 编辑后的增量图与同输入全量等价。

在 `SpringXmlAnalyzer.extractXmlBeans` 中按以下顺序组织数据。目录以当前资源视图为作用域，保留 Bean ID、可见名称、类型，以及工厂方法求解实际要读的参数摘要。每个文件的完整 `ParsedBean` 树在该轮处理结束后释放。

```text
files = 按现有相对路径顺序排列的冻结 XML
catalogue = 借用当前 ProjectFactView，建立本轮的名称覆盖表

for file in files:
    check_cancelled()
    document = parser.parseDocument(file)
    for bean in document.beans():
        id = beanNodeId(bean.name(), file.relative_path)
        catalogue.record_id(id)
        catalogue.register("bean:" + bean.name(), id, bean.class_or_unknown)
        catalogue.record_factory_signature_if_needed(bean)
    release(document)

catalogue.resolve_factory_products()
for file in files:
    check_cancelled()
    document = parser.parseDocument(file)
    facts = extract_with_lookups(document, catalogue, file.range)
    isolated_output.append(facts)
    release(document)

isolated_output.commit_to_projection()
```

`register` 的核心代码如下。`visibleBean` 只查询当前视图中同名的 Java Bean，`local` 和 `ambiguous` 只存本轮覆盖。名称进入 `ambiguous` 后，查询直接返回歧义，工厂产物也只回填唯一目标。

```java
static void registerBean(
        String name, BeanRefTarget candidate,
        Map<String, BeanRefTarget> local, Set<String> ambiguous,
        Function<String, BeanRefTarget> visibleBean) {
    if (ambiguous.contains(name)) return;
    BeanRefTarget prior = local.get(name);
    if (prior == null) prior = visibleBean.apply(name);
    if (prior == null || prior.equals(candidate)) {
        local.put(name, candidate);
    } else {
        local.remove(name);
        ambiguous.add(name);
    }
}
```

两遍解析使用同一冻结输入和任务账本，解析诊断按原语义计一次。第一笔可继续用现有 `ExtensionExecution.facts` 的隔离结果。只有结果集合也达到峰值时，才把 `isolated_output` 换成可丢弃的私有 spool，并在扩展成功后回放。

### Rust 存储按注入目标查询

- [ ] 把 `rebuild_wiring` 里的全库 `IMPLEMENTS` 集合替换为按目标查询或有界分组。先用 `EXPLAIN QUERY PLAN` 验证紧凑表的现有目标／关系索引，以及全量发布暂时卸载索引时的实际计划。若现有索引不可用，先比较复用暂存表与增加临时索引的代价。 [派生装配实现](../crates/storage/src/graph_candidate.rs) · [紧凑存储](../docs/modules/storage.md)
- [ ] 保持 `unit/world` 可见性、候选顺序、明确交付的 `WIRES` 优先级、置信度、metadata 和派生边差集。继续在原发布事务内处理取消与失败。覆盖跨单元同名、单实现／多实现、重复注入和删除实现。同步测查询次数、发布窗口、RSS 和写盘量，确认没有把一次全表扫描变成每个注入目标一次扫描。

全量发布期间 `suspend_bulk` 会卸下常规边索引。可用事务内的临时查找表做对照，发布连接已使用 `temp_store=FILE`。键使用紧凑库的整数引用，`PRIMARY KEY` 同时提供去重和按注入目标访问。按需比较现有索引可用时直接查询 `graph_edges` 的成本。 [全量索引卸载](../crates/storage/src/graph_store.rs) · [发布连接](../crates/storage/src/staged.rs)

```sql
CREATE TEMP TABLE wiring_implementations (
    target_pk INTEGER NOT NULL,
    source_pk INTEGER NOT NULL,
    PRIMARY KEY (target_pk, source_pk)
) WITHOUT ROWID;

INSERT OR IGNORE INTO wiring_implementations (target_pk, source_pk)
SELECT target_id, source_id
FROM graph_edges
WHERE relation = 'IMPLEMENTS' AND language = 'java' AND is_external = 0
  AND target_id IS NOT NULL AND source_id IS NOT NULL;
```

为当前 `INJECTS` 边取得物理 `target_id` 和 `unit_pk`，分别绑定 `?1`、`?2`。以下查询中的 `visible` 由本仓可见性规则生成。结果顺序按公开 ID，保持原代码使用 `BTreeSet<String>` 时的候选顺序。

```rust
let visible = graph_store::unit_nodes::visible_persisted("n", "?2");
let sql = format!(
    "SELECT p.id
       FROM wiring_implementations w
       JOIN graph_nodes p ON p.node_pk = w.source_pk
       JOIN nodes n ON n.id = p.id
      WHERE w.target_pk = ?1 AND {visible}
      ORDER BY p.id"
);
let mut visible_implementations = db.prepare(&sql)?;
```

语句在处理注入边前准备一次。对当前注入边取候选并依次执行显式 `WIRES` 去重、复用匹配的派生边、写入新派生边、登记 `wanted_wires`。处理完全部注入后按 `wanted_wires` 清掉过期派生边，并在成功路径删除临时查找表。索引语句的可取消性沿用现有 SQLite 连接。 [可见性规则](../crates/storage/src/graph_store/unit_nodes.rs)

## 3 公共完整单元续跑

首版使用 `index --full --resume`，适用同一 checkout 的手动全量和至少两个需要执行的 Ready 单元。普通输入和已准备好的输入都经现有捕获入口。恢复每次重新捕获并 Discover，所以首版节省已完成单元的 `Analyze` 和结果生成时间。单执行单元继续走正常流式入口。 [单元编排](../docs/modules/indexing.md) · [公共归档](../crates/graph-io/src/archive.rs)

| 工作 | 设计与验收 |
|---|---|
| 登记 | `application` 只在 `VerifiedEnd`、归档封存及输入复核通过后登记该单元。把归档与含格式版本、`AnalysisHeader`、行数、大小、SHA 的完成记录放入 home 内专用持久目录。先同步归档，再原子提交目录或完成记录并同步父目录。诊断、coverage 和零输出 owner 随单元证据回放。 |
| 核验 | 用 project、checkout、target、expected revision、单元归属、冻结输入身份、解析观察、工具链／SDK／规则指纹绑定检查点。确认候选前核对 host 所有权、大小、原字节 SHA、EOF 和行范围，继续走现有合并校验。输入或基线漂移、格式不兼容、归档损坏均给出原因并要求新建全量。 [单元身份](../crates/application/src/indexing/unit_plan.rs) · [行读取](../crates/graph-io/src/records.rs) |
| 执行与发布 | 区分本次 `Analyze`、活动图库 `Reuse` 和检查点恢复，回执给出命中单元、重算单元与重算原因。只有本次完成 worker 会话的单元需要对应发布确认。恢复后仍重新生成 Host 行、验证全部单元与 strict 门禁，再走 `publish_candidate` 并核对活动 revision。 [发布入口](../crates/application/src/indexing.rs) |
| 崩溃恢复 | 发布前登记当次 task ID。重启时先按该 ID 核对持久提交回执，再决定继续或清理。图库提交后继续保留检查点，等任务终态落盘后清理。 [终态裁决](../crates/application/src/task_runner.rs) |
| 留存 | 复用现有项目写入准入，设检查点磁盘上限和过期清理，纳入 recover／GC。活动检查点由租约保护。成功、放弃或过期后回收，磁盘耗尽时受控失败。分别测试启动清理、并发恢复和 GC。 [现有恢复入口](../crates/storage/src/maintenance.rs) |

### 落盘与回放流程

检查点目录位于应用 home。目录键由项目、目标和 checkout 身份派生，避免把路径或单元名直接作为文件名。任务先取得项目写入准入，归档的临时目录和最终目录位于同一文件系统。

```text
index-checkpoints/<target-key>/
  plan.json                        格式、project/checkout/target、基线、冻结计划摘要
  <unit-key>/
    graph.rows                     已通过 VerifiedEnd 的主机 GRA1 归档
    complete.json                  单元身份、AnalysisHeader、字节数、行数、SHA-256
  publish.json                     已进入发布尝试的 task ID
```

`complete.json` 和归档写在同一个私有临时目录，只有目录原子重命名成功才记为完成。`graph.rows` 可以由现有 `Worker::analyze` 的封存归档流式复制或在同一文件系统移交，续跑读端按实际归档字节重新验证。零行结果仍有完整的 GRA1 和完成记录。 [主机归档入口](../crates/application/src/worker.rs)

Rust 落盘核心如下。调用方已完成归档校验、路径准入并持有该目标的写入许可，传入同一 `units_dir` 下的私有临时目录。文件 IO 由主机在阻塞任务处理。

```rust
use std::{fs, io, io::Write, path::Path};

fn commit_unit(temporary: &Path, destination: &Path, complete: &[u8]) -> io::Result<()> {
    let parent = destination.parent().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "unit checkpoint has no parent")
    })?;
    if destination.try_exists()? {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, "unit checkpoint exists"));
    }
    fs::File::open(temporary.join("graph.rows"))?.sync_all()?;
    let mut record = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(temporary.join("complete.json"))?;
    record.write_all(complete)?;
    record.sync_all()?;
    fs::File::open(temporary)?.sync_all()?;
    fs::rename(temporary, destination)?;
    fs::File::open(parent)?.sync_all()
}
```

项目写入许可覆盖检测目标、重命名及同步。若重命名后父目录同步失败，本次返回失败，下一次在读路径上重新核对实际目录和归档字节。维护扫描只认合法单元键对应的最终目录。

```text
if prior_publish_task_has_durable_receipt():
    return committed_result_and_reclaim_checkpoint()

capture = recapture_frozen_inputs()
plan = discover_and_plan(capture)
validate_plan_and_expected_revision(plan, current_head)

archives = []
for unit in plan.ready_units_in_stable_order:
    saved = read_complete_unit(unit.key)
    if saved exists:
        archive = verify_identity_and_open_verified_archive(saved, unit)
        record_checkpoint_hit(unit)
    else:
        result = worker.analyze(unit)
        unit.input.verify()
        write_archive_and_complete_record_to_temporary_directory(result)
        sync_files_and_temporary_directory()
        rename_directory_to_unit_key()
        sync_parent_directory()
        archive = open_completed_archive(unit)
        record_analysis_completed(unit)
    archives.append(archive.with_origin_from(plan, unit))

candidate = stage_outcomes(archives, build_host_rows(plan), plan.baseline)
durably_record_publish_task_id()
result = publish_candidate(candidate, plan.baseline)
persist_task_receipt(result)
reclaim_checkpoint()
```

恢复使用本次 Discover 已确认的单元来源。任务和回执还要记录本次真正执行 `Analyze` 的会话，用它驱动 `PublishAck`；从检查点回放的单元只结束本次 Discover 会话并释放租约。查到不兼容或坏归档时给出失败原因。普通 `index --full` 可开始新一轮全量，过期检查点由维护入口回收。

### 故障验收流程

- [ ] 故障注入以完成记录为触发点。覆盖写入一半强杀、完整单元后强杀 daemon 并重启、提交后交付中断、输入／工具链／基线变化、归档损坏、取消和磁盘耗尽。验收要求旧图可查、明确命中的单元没有重新执行 `Analyze`、最终只发布一次且与独立全量逻辑图一致。用真实四后端 fixture 验证公共路径。

```text
old_revision = fixture.publish_initial_graph()
baseline = fixture.full_build_in_separate_home(updated_frozen_inputs)
attempt = fixture.start_resumable_build(updated_frozen_inputs)

first_unit = fixture.wait_for_durable_checkpoint(attempt, timeout)
fixture.kill_owned_daemon(attempt, SIGKILL)
fixture.await_process_tree_exit(attempt, timeout)
fixture.restart_daemon_using_same_home()
assert fixture.overview_revision() == old_revision

result = fixture.resume_same_request()
assert first_unit in result.checkpoint_hits
assert first_unit not in result.analyzed_units
assert fixture.published_revisions_since(old_revision) == {result.revision}
assert canonical_graph(result.revision) == canonical_graph(baseline.revision)
```

测试从持久化完成点触发强杀，用 fixture 控制的进程与私有 home。使用测试屏障暂停在第一个检查点提交和下一个单元开始之间，避免依赖 sleep 时长。中断与恢复的 stderr、退出码、各阶段耗时和回执分别保存。 [现有多语言用例](../tests/multilang_analysis_e2e.py) · [逻辑图断言](../tests/graph_product_support.py)

## 4 Java 单元内部续跑立项条件

用多模块 Java fixture 记录单次中断时已完成的编译上下文、重跑耗时和持久化开销。只有中断前已完成的工作可观、保存和重验的成本低于重算，才进入实现。若耗时集中在一个巨大编译上下文，先测该上下文内部的模型／事实释放和语义依赖，再决定边界。 [现有编译上下文](../lang-java-adaptor/java-bridge/src/main/java/dev/codeana/adapter/CapturedProject.java) · [Java worker](../docs/modules/java-worker.md)

- [ ] 以物理模块 × `MAIN/TEST` 的依赖图为边界。验证一个上下文的可重放产物同时包含下游需要的声明／已验证签名、模型提取事实、诊断和 coverage。按依赖顺序恢复，再统一重建资源视图、运行 Spring/SOFA，并封存完整单元 GRA1。
- [ ] 先做两个依赖模块和 `TEST` 可读 `MAIN` 的验证，覆盖同名类型、泛型绑定、工厂 Bean 与资源可见性。强杀后证实对应上下文跳过 javac 工作，同时保持调用绑定和最终逻辑图。G1 进程故障由 supervisor 回收，新进程从已封存数据恢复。

Java 上下文的键至少包含 `module/scope`、源码与生成源码、依赖上下文签名、按顺序排列的 classpath、目标 JDK、桥／模型版本和规则身份。检查点记录随后重放所需的事实和声明载荷。恢复按依赖拓扑顺序进行，只有记录和依赖都核对成功的上下文才能跳过 javac。跨上下文的资源解析在声明目录完整后执行，最后由原有单元封存入口统一输出一个可验证的 GRA1。

## 5 其他后端分析方案

已完成五组自建 fixture 的 Release 基线。Rust 提交前复核把整树峰值缩小到图库完整性与汇总检查，并确认提取结果在 worker 发出 End 前释放。下一项分别定位图库检查与 worker 堆驻留，再按证据做对象释放对照。Python 下一项验证逐 world 释放，JS/TS 下一项先核对单 Program 的 Rust 投影副本和背压。 [当前基线与证据](../docs/current-state.md#rustpython-与-jsts-容量基线2026-12-08)

| 后端 | 自建 fixture 与取证点 | 可验证的改造假设 |
|---|---|---|
| **Rust，Java 后优先** | 多 crate、共享辅助源码、不同 cfg/world、跨 crate trait 调用。分别采样冻结输入、数据库构造、声明、`bindings` 和行投影，结合历史 256 MiB 失败定位峰值。 | 保留完整 crate 依赖视图，验证按文件或按 owner 释放语法树引用和提取结果。若主要成本来自 HIR，再查输入范围和缓存。用 `Full/Delta` 对照核对绑定、失败查找与增量依赖。 [Rust 分析](../lang-rust-adaptor/src/extract.rs) · [Rust 诊断](../docs/modules/rust-worker.md) |
| **Python** | 分别造多个独立 world 和单个大 world，覆盖跨模块 import、类型存根、循环依赖与诊断归因。分开测冻结读取、Pyrefly 求解、事实提取和图投影。 | 多 world 先验证每个完整 `WorldAnalysis` 交付后释放，保留单元的最终 End。单大 world 保留 Pyrefly 的求解上下文，比较逐模块提取及缩减副本的收益。 [world 封存与映射](../lang-python-adaptor/src/frozen.rs) · [Pyrefly 求解与提取](../lang-python-adaptor/src/facade.rs) |
| **JS/TS** | 造多 `tsconfig`／project references 和单个大 Program，覆盖 JS/TS 互引、重导出、合并声明和 `.d.ts`。分测 Go Program、绑定、事实驻留、TSF1 写盘及 Rust 投影。 | 先保留同一 Program 与跨文件声明目录，验证引用、调用、注释的按文件写出。已有独立配置单元可用公共续跑。核对 TSF1 校验、符号组、稳定调用位置和 coverage。 [Go 语义提取](../lang-typescript-adaptor/overlay/engine/semantics.go) · [TSF1 写入](../lang-typescript-adaptor/overlay/engine/facts.go) |

## 6 验收与合入

| 项目 | 完成标准 |
|---|---|
| 语义 | 固定输入下对照规范化逻辑图，包括声明、调用点及目标、依赖、装配边、注释、coverage 和诊断。保留重复事实语义，排除任务 ID、时间和 SQLite 内部行号。运行完整性、外键和代表性查询。 |
| 资源 | 每笔优化附可复查的原始单轮回执，报告阶段耗时、同一时点进程树 RSS、暂存盘、最终图，以及完整索引是否成功。续跑额外记录命中数量、实际省下的 Analyze 时间与检查点大小。 |
| 回归 | Java fixture 优先跑 `just test-java`，再跑对应 Native/G1 和图产品用例。Rust 侧先跑定向存储／应用测试，再跑 `just test-rust`。公共续跑加真实四后端组合与故障矩阵。日常合入走 `just test-pr BASE EVIDENCE`。 [验证入口](../docs/delivery.md) · [命令定义](../justfile) |
| 文档 | 每笔实现同步相关现行模块、配置和公共契约。提交实测后在 `docs/current-state.md` 登记执行范围、版本与回执，开发构建、fixture、分发和正式性能放行分别标明。 |
