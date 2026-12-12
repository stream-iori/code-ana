# Go 接入清单

| 阶段 | 交付与验收 |
|---|---|
| P0 | 语言、后端与 SDK 身份，worker 27，物理 21、逻辑 38、语义 30。检查生成 DDL 和版本表 |
| P1 | compare 声明差异。接收者、分组、别名、函数体及 Git 两端回归 |
| P2 | 离线准备、MAIN/TEST、输入失效及冻结描述符。新增、修改、删除和错误布局回归 |
| P3 | go/parser 与 go/types，测试绑定、变体、外部证据、注释与物理位置 |
| P4 | 独立 worker、C ABI、GOF1 校验和 GRA1 交付。损坏、取消和严格模式回归 |
| P5 | 单元复用、全量重算、断点恢复与五后端混合事务 |
| P6 | SDK、独立包、门禁与测量入口。以实际回执为准 |
| P7 暂缓 | go.work、replace、vendor、cgo、接口实现候选、SSA 和包级增量 |

见 [Go 设计](../design/go-integration.md) 和 [使用与限制](../docs/modules/go-worker.md)。
