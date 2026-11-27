# 版本、源码与回收

| 操作 | 固定的证据 |
|---|---|
| 图查询 | 固定开始时已提交的 revision。跨命令用 `--revision R` 校验当前版本 |
| 增量索引 | 根据捕获 manifest 与当前归属计算范围，应用到同一 worktree 的活动库 |
| 源码读取 | 默认校验当前文件的 hash。带当前 revision 守卫时读取归档正文 |
| 查询续页 | 保留首屏绑定的 revision、结果、证据与顺序，续页使用已保存记录 |
| 历史 commit | 通过 detached worktree 检出固定提交，准备其分析输入，再用常规全量入口建库 |

图记录的引用与归档保护随 SQLite 事务提交。捕获确认变化后，旧图的 `stale` 只表明当前输入有变化。开始落盘时本工作区的图查询返回 `INDEX_UPDATING`。读者排空和失败恢复见 [存储与原子发布](storage.md)。

## 按 commit 重建和对照

```sh
git worktree add --detach "$CHECKOUT_A" "$SHA_A"
git worktree add --detach "$CHECKOUT_B" "$SHA_B"
codeana-cli --home "$HOME_A" --project "$CHECKOUT_A" index --full
codeana-cli --home "$HOME_B" --project "$CHECKOUT_B" index --full
git diff "$SHA_A" "$SHA_B"
```

先在各检出目录准备相应提交的语言配置、外部 manifest 和工具链。声明式配置可用 `index --prepare --full`。各临时 home 使用匹配的 SDK。查历史声明或调用时，在相应检出目录使用普通查询命令。Git 固定提交中的源码。可复现的绑定还依赖该版本的构建输入和依赖内容。

## 回收

`gc` 报告本项目的活动图体积及可回收对象。`gc --execute` 分批释放空页、过期结果和活动图已不引用的归档正文。`recover` 检查未使用的任务暂存和待删除结果，`--execute` 清理。daemon 在开始查询前由 SQLite 恢复已登记的图库。

真实后端回归入口是 `just test-git-worktree`。旧 catalog 使用新的应用 home 初始化，再运行索引。见 [实施与验收](../delivery.md)。
