# 六语言直接调用归属

| 阶段 | 实施与验收 |
|---|---|
| S0 | 基线 `3481db2b`。固定六个源文件、五个后端、CRLF、非 BMP 字符和 24 个调用点。保留原始失败、工具链和测量记录 |
| S1 | Maven XML 从字节流读取。统一左闭右开位置，拆分名称、声明、区域、现场和各类关系端点。新应用 home 全量重建 |
| S2 | 各前端按执行区域建图。外层声明只统计直接调用，嵌套区域可独立查询 |
| S3 | 按显式类型归属派发。核对 world、调用方和单元，缺失证据保留原因。验证结构、调用、源码、批量、流水线、重用、删除和全量等价 |

[公共字段与版本](../docs/contracts.md#直接调用归属) · [六语言样例](../tests/support/execution_regions.py) · [用例登记](../tests/scenarios.toml)

同一工作区下用 `target/multilang-call-ownership/` 保存本机证据。S0 下的 matrix2、go-failure、maven-failure 保留改造前结果。旧 home 和旧协议回执不参与本轮判定。

## 2026-12-28 本机核对

| 同一输入，显式 JVM 开发后端 | S0 | S3 |
|---|---:|---:|
| 调用点总数 | 24 | 24 |
| 建库，秒 | 5.767 | 6.659 |
| search code leaf，毫秒 | 32.45 | 44.54 |
| 查询返回，字节 | 21,984 | 23,302 |
| 图库文件，字节 | 679,936 | 692,224 |
| 可见子进程树 RSS 采样峰值，KiB | 377,280 | 396,672 |

每版仅一轮，使用自建六文件输入、独立空 home、同一查询和 1 MiB 输出上限。文件内容摘要一致。采样可能遗漏脱离进程树的 daemon。保留 S0/perf 与 S3/perf。此轮用时和体积均增加，单次测量无法区分运行波动和稳定成本。

本机定向验证覆盖 Java XML 资源、Spring 装配、编码、声明与调用，Go 初始化、TS/JS 解构和嵌套、Python 默认参数和 lambda、Rust 闭包和 async。六语言混合用例分别在 JVM 与 Native 开发后端运行。正式发布与跨平台测试另行验收。

## 验证回执与限制

| 回执位置 | 结果 |
|---|---|
| `pr/6/attempts/rust-coverage-tests` | Rust workspace 669 通过，6 个环境相关用例忽略。8 个有可执行改动行的 Rust 模块覆盖率为 90%–100% |
| `pr/6/receipt.json` | 135 个 fast、24 个 smoke、6 个检查点用例实跑通过，另 2 项复用。PR 随后停在 Python worker 启动测试，整体未通过 |
| `S3/final-oracle`、`S3/product2` | Native 开发包的六语言调用点矩阵与定向产品回归通过。Rust 匿名注释作用域修正后又复跑了矩阵 |
| `S3/java-supplement/coverage/java-cases.json`、`S3/java-coverage` | 751 个 Java fixture 通过。Java 桥接层 JaCoCo 改动行 14/15。analysis-core 的常量没有可执行行 |
| `S3/go-coverage.out`、`S3/ts-cov/go-coverage.out` | 单独测得 Go 适配器 35/35、TS 引擎 31/33 个改动语句命中 |
| `S3/python-cov/python.lcov`、`S3/launch-after-fixtures`、`S3/fd-direct` | Python 适配器补充样本覆盖 99/100 个改动行。Rust 启动测试的子进程在 fd=0 收到 SIGKILL，stderr 为空。直接启动三个产物，fd 0、1、2 均按期望拒绝 |
| `S3/style7` | `just check-style` 通过 |

Python 覆盖率构建的 jemalloc 配置探针连续被终止。通过依赖提供的 `JEMALLOC_OVERRIDE` 复用本仓相同构建指纹的 `libjemalloc_pic.a`，摘要见 `S3/jemalloc`。保留原构建和测试路径。最后一次失败后仅补充了启动断言的退出状态与 stderr 诊断，未降低断言要求。单独的覆盖率报告不替代整体 PR 回执。

本轮 S3 单次测量早于最后的 Rust 匿名注释投影修正和测试补充，未重复计时。

## 安全放行后复测

2026-12-28，沿用原路径和文件名，普通版及覆盖率版 Python worker 启动测试均通过。单独重跑 `coverage-python`，40 项通过，改动行覆盖 99/100。回执见 `S3/recheck-20261228-125656/python-coverage`。保留 `pr/6` 的原始失败记录，未重跑整体 PR 门禁。
