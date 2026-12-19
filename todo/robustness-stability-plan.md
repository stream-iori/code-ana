# 稳定性实施与验证

**升级需要空应用 home。** 保留原数据和旧版程序，CLI 和 daemon 配套切换。catalog 13、daemon 20。worker 28、图库物理 22、逻辑 38 保持不变。

| 项 | 实施和验证 | 入口 |
|---|---|---|
| R01–R02 | 有图库失联时后台、跨项目和手动 GC 都保留共享正文。读清单和扫描目录移到锁外，删除前复核版本、在途引用和故障。 | `missing_graph_blocks_background_cleanup_until_verified`、`test_missing_graph_preserves_commit_and_blobs` |
| R03–R05 | 提交前持久化意图。终态未知时保留原任务和检查点。恢复后按任务回执核实一次。首次空项目仍可索引，坏库只隔离单项目。 | `test_commit_intent_crash`、`test_confirmation_failure_preserves_success_and_blocks_new_writers`、`test_corrupt_graph_isolated` |
| R06–R07 | Git 受任务截止和取消控制。观察流限时发送，终态写失败时停机唤醒等待者。 | `test_git_deadline_returns_capture_slot`、`test_foreground_terminal_failure_with_watcher` |
| R08–R09 | 仅显式完整构建可从同摘要的冻结输入修复损坏副本。覆盖原文、zstd、并发和拒绝错误输入。 | `repair_is_explicit_atomic_and_rejects_different_frozen_bytes`、`test_full_build_repairs_archived_body` |
| R10–R12 | 整组 FIFO 申请全局进程名额。回收确认后归还。按任务汇总一次快照中的进程组 RSS，超限或连续三次无法采样只取消该任务。 | `test_process_limit_rejects_whole_multi_unit_request`、`process_reservations_are_atomic_fifo_and_cancelable`、`test_rss_limit_keeps_previous_graph`、`samples_are_simultaneous_and_scoped` |
| R13 | 移除磁盘余量预检，保留实际写满错误、事务回滚与留存上限。 | `sqlite_full_during_commit_preparation_rolls_back_the_graph`、`enospc_preserves_its_storage_failure_code` |
| R14 | 重查、短查和批次分支均计入读压力。 | `heavy_work_leaves_one_read_slot_and_has_a_cancelable_queue` |
| R15 | 用仓库 Java Native fixture 在独立 home 连续执行两小时。包括定时刷新、完整构建、观察、取消、查询、GC、复用、文件描述符和停机后数据库校验。 | `python3 tests/stability_soak.py target/soak-new`，输出 `samples.jsonl`、`receipt.json` 与日志 |

运行前准备对应的 Java SDK 和 JDK。长测输出目录必须新建。构建路径被综合门禁暂时替换时，长测使用已冻结的独立二进制和 SDK 副本。以回执中的摘要、时长和最终状态判断本轮结果。短测不作为两小时验收。
