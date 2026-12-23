# 版本、分支对比与源码

| 对象 | 生命周期 |
|---|---|
| 活动图库 | 每个应用 home 内，同一 Git 项目只有一个 `projects/<target-hash>/facts.db`。项目身份取 Git common dir 与项目在仓库内的前缀。独立非 Git 目录按规范路径识别。 |
| 活动检出目录 | 首次成功提交索引时登记。在同一目录切换分支后运行 `index`。要将另一 worktree 设为活动目录，从那里运行 `index activate`。 |
| 当前 revision | 同一事务提交事实、归属目录、清单和索引回执。分析、校验、取消或提交前掉电保留上次提交。 |
| 查询 | 普通图查询从活动目录发起。指定 `--revision` 会校验仍是当前版本。默认 `search text` 读取请求目录。冻结页和报告各自留存。 |
| 周期刷新 | 按活动目录配置。手动与周期任务按项目串行。旧目录的定时器在转移后跳过，需更新用户配置才能定期刷新新目录。 |

其他目录的普通索引或图查询返回 `INACTIVE_CHECKOUT`。在新目录用 `index activate --expected-revision REVISION` 可确保接替指定版本。转移总是全量重建，在原 SQLite 文件提交。落盘时项目图读者暂停，`INDEX_UPDATING` 后重试。

## 对比两个提交

```sh
codeana-cli compare main feature
codeana-cli compare --cursor "$CURSOR"
codeana-cli compare --verify-ref "$REF"
codeana-cli compare "$BEFORE_SHA" "$AFTER_SHA" --path src/p/App.java --patch
codeana-cli compare "$BEFORE_SHA" "$AFTER_SHA" --verify verify.json
```

CLI 通过 PATH 上的 Git 将 refs 分别解析为两个不可变 commit SHA，按这两个端点比较。PR 风格对比将 `git merge-base main feature` 的结果作为 BEFORE。默认精简，可用 `--detail` 展开。续页继承投影以及首屏的项目、SHA 和图版本。Git 文件清单按项目子路径比较，提供增删改、检测到的重命名、相似度和模式变化。

### 声明差异

只装 CLI 和 Git 就能取文件、重命名及补丁。检查声明头还需要同版的语言 worker。普通对比不要求索引、daemon、项目依赖或项目构建。路径过滤和分页先执行，源码和项目配置均从固定提交读取。对齐一侧的活动图观察独立保留。

| 语言 | 解析组件 | 版本选择 |
|---|---|---|
| Java | Java SDK 和目标 JDK 的 javac，仅 parse | 各端配置的 source_version 和 toolchain，自动版本默认 25 |
| Rust | ra_ap_syntax | 各端 edition，默认 2024 |
| Python | Ruff | Python worker 内置版本 |
| Go | Go SDK 的 go/parser | 1.26.2 |
| JS、TS | TypeScript SDK 的 typescript-go | 按扩展名区分 JS、JSX、TS、TSX 和声明文件 |

- `~` 表示声明头变化，`+` 和 `-` 表示增删。`--detail` 和 `--json` 展示作用域、种类、两端声明头、行号及解析器版本。同名重载先逐个抵消相同声明头，只剩一对才匹配。跨语言重命名按删除和新增分别报告。
- `unchanged_source` 要求相同 blob 和解析条件。`checked` 表示两侧检查完成。语法错误或组件缺失时查看 `syntax_unavailable` 的原因、端点和组件，安装或更新对应组件后重试，也可先用 `--patch` 核对。未支持的文件为 `unsupported_source`。
- 每侧最多 512 KiB、8192 条声明，单文件最多显示 24 条变化。`limited` 表示证据受限。读取或提取失败不会被当作空文件。要确认调用或引用目标，请使用定向核验。

精简文本每页输出一次 `patch-argv`。在 `git-root` 替换 BEFORE 和 AFTER 为固定 SHA，再按顺序附加旧路径和新路径。同路径只传一次，缺失侧省略。有 `git-prefix` 时给每个路径加上此前缀。双引号内的路径按字符串转义解码，每个路径作为独立参数传给 Git。`--patch` 可直接包含有界补丁。

`file-evidence-omitted` 汇总本页证据缺口。文件行分别记录来源不全、计算受限及省略的声明、图观察或补丁。用 `--path PATH` 精确读取一个文件，重命名前后的路径均可匹配。零个或多个匹配会报错。对同一活动图补查时附上 `--revision REV`。换代时 Git 证据仍可读取，图状态为 `unknown revision_changed`。

| 要确认的事 | 输出与下一步 |
|---|---|
| 文件、补丁、声明头变化 | `file` 记录给 Git 变化。Java、Rust、Python、Go、JS/TS 支持语法声明差异。只改方法体时声明头可以保持相同。无法解析或超限时看 Git 补丁。 |
| 一侧有哪些调用或引用 | `graph: observed_current` 给出匹配侧和 `revision`。文件可带改动声明的入边、文件出边及候选核验请求。关系有采样上限，未改文件的调用点也可能出现。 |
| 一个调用或引用是否换了目标 | 把回执的 `verify-ref` 传给 `--verify-ref`，或用源码坐标提交 `--verify` 请求。两侧均核实后给 `target_changed` 或 `same_target`。 |
| 两侧都需要任意语义遍历 | 按固定 SHA 逐次在活动目录重建并保存需要的查询结果，或者缩小问题后逐个核验。 |

活动图对齐使用索引时冻结的路径、字节和查找证据，与记录的 Git tree 核对。工具链和外部依赖由该图的 profile 约束。仅有 Git HEAD 或 `stale` 省略不足以对齐。目录或输入证明缺失、活动图对应第三个 SHA、写入窗口关闭查询时，图证据为 `unknown`，Git 部分继续返回。首屏没有近期图证据的 cursor 沿用该边界。首屏图版本被替换时，后续页仍可取 Git 记录，并披露版本已变。默认 `compare` 使用 Git 对象和只读图查询，不发起索引或创建历史库。

`compare` 的活动图读取按请求共用一份查询预算，使用 daemon 启动时冻结的用户 `[resources.query]`。配置修改在重启后生效。预算耗尽时交付 `COMPUTATION_LIMIT` 和 `resource_usage`，保留已经取得的图证据和 Git 文件差异。尚未绑定的活动图标为 `unknown`，原因是 `computation_limit`。

## 定向核验请求

回执中的 `verify-ref` 可在同一应用 home 和项目内使用 24 小时，核对保存的两个 Git SHA、活动图 revision/profile 及锚点范围。跨 home、跨项目、过期或换图都会返回明确错误。出现 `verify-ref: unavailable` 时，使用随回执交付的锚点提交手工请求。

`verify.json` 例子如下。坐标为原始源码中从 1 开始的行和 UTF-16 列。遇到多世界或模块时用 `world`、`module` 缩小范围。

```json
{
  "kind": "call",
  "after": {"path": "src/p/ReviewCaller.java", "line": 2, "column": 39}
}
```

| 字段 | 用法 |
|---|---|
| `kind` | `call` 静态调用目标，或 `reference` 位置明确的引用。 |
| `before` / `after` | 两侧均可指定。只提供一侧时，路径相同或 Git 匹配的重命名前后须指向同一个 blob。否则补另一侧的坐标。 |
| `basis` | `active_graph` 带 revision，`historical_worker` 带本次冻结的 profile。两侧都有 world 和 module。精简回执中 `active_graph` 端点复用回执头中相同的 revision 与 profile。 |
| `outcome` | `same_target`、`target_changed` 或 `unknown`。未知侧的 `reason` 说明缺口。 |

匹配当前活动图的端点使用该图。其他端点只在核验时将固定 Git tree 的普通文件放进私有临时目录。通过已有语言 worker 核实对应单元，再从 GRA1 行里提取目标位置和身份。有适用的声明式配置时可静态准备 Python/JS/TS。Java Maven、Rust 等外部输入由该版本提供，依赖、SDK、生成源码或源树不完整会留下明确缺口。临时树上限 512 MiB，行交付上限 128 MiB / 50 万行。结束或取消后清理临时文件。开放世界、推断目标、外部身份缺摘要、多重匹配或相关覆盖不足时保留未知。Rust 导出内容缺 sysroot 时，受影响的核验会返回 `partial_coverage`。结论覆盖选定的静态位置。

`--verify` 读取活动图时耗尽预算，已确认的端点照常返回，预算内未完成的端点标记 `computation_limit`。当前请求随即停止取证，待启动的历史 worker 跳过。

## 源码读取

`source` 默认从活动目录读取并校验索引记录的内容哈希。`search text` 默认搜索请求目录冻结捕获的正文。显式使用 `--source-mode archive` 读取活动图保留的正文。`--revision` 只校验当前活动图。看到 `stale` 时先用 `rg` 或 `search text` 找工作区现行定义，再用 `source --path FILE --lines START:END` 读当前行范围。配置、回归和分发检查见 [实施与验收](../delivery.md)。
