# Go 静态分析

当前 SDK 运行在 macOS ARM64，固定 Go 1.26.2。每个入口对应一个纯 Go 模块。不同目录的独立模块可分别配置，和其他语言共享一次发布。

## 快速使用

将以下内容放在项目根目录的 `.code-ana/config.toml`。根目录需有 `go.mod`。

```toml
schema_version = 1
kind = "project"

[languages.go]
enabled = true

[[inputs.entries]]
id = "backend"
language = "go"
root = "."

[inputs.entries.go]
goos = "darwin"
goarch = "arm64"
tags = []
cgo_enabled = false

[scan]
scopes = ["MAIN", "TEST"]
```

省略平台时使用 SDK 的宿主平台。默认只发布 MAIN。依赖应事先保存在模块缓存中，可显式设置绝对路径 `GOMODCACHE`。分发包的命令在 `bin/` 下。

```sh
codeana-cli doctor
codeana-cli index build --prepare
codeana-cli resolve Run
codeana-cli call-sites Run
codeana-cli references Run
codeana-cli index
```

`index prepare` 可单独生成清单。修改源码、增删文件、修改模块控制文件、选包配置或更换 SDK 后重新准备。普通索引和查询不会补跑 Go 工具。按[现行协议](../contracts.md#现行版本)更新 worker 和 SDK 后，使用空应用 home 建库，保留原 home。

## 输入和发布

```text
compare A B       Git 两端源码 → Rust worker → CodeanaGoDeclarations → go/parser → 声明差异
index build --prepare   离线 go list → 包变体、导入映射、清单和依赖源码
index             复核清单 → 冻结包图和源码 → 独立 Rust worker
                    └─ C ABI → go/parser + go/types → GOF1
                       → Rust 校验、转换坐标、生成 GRA1 → 公共事务发布
```

- 显式准备使用 `-deps -mod=readonly -buildvcs=false` 和限定的 JSON 字段，TEST 另加 `-test`。关闭用户 Go 配置、联网取包、工作区、cgo、自动换工具链和 VCS 查询。隔离写缓存。目标 build、test、generate 均不执行。
- 记录包路径、变体 ID、ForTest、ImportMap、模块语言版本、目标平台、tags、源码摘要和候选文件清单。标准库和外部依赖只为类型检查提供输入。TEST 变体不重复发布生产声明，合成测试 main 不入图。
- 普通索引复查清单、文件摘要和 SDK 身份。相同输入可复用，变化时整单元重算。多单元支持在完整单元提交后续跑。单个 Go 单元没有包级断点。
- 共享库只读冻结输入。GOF1 每条记录为大端 u32 长度和 protobuf Fact，交付包含条数、字节数、SHA-256。worker 校验边界、来源、端点、摘要、完整 EOF，按 LF 与 UTF-16 转换物理位置，忽略 `//line` 对逻辑文件名的重写。取消、超时、超限或损坏的候选不能发布。

| 证据 | 处理 |
|---|---|
| 包函数、具体方法、泛型实例 | 关联原始声明，保留选择路径、类型实参、go 或 defer |
| 接口、函数值 | 保留调用点和原因。可确认时给出静态接口方法，不推测运行时实现 |
| 转换、内建操作 | 不计作普通函数调用 |
| 辅助包 | 外部符号携带冻结包图的来源摘要，不在项目中发布依赖声明 |
| 语法或类型缺口 | 可分析时记录诊断及 partial，严格索引拒绝不完整候选。选包失败需修复输入 |

当前不支持 go.work、vendor/modules.txt、replace、嵌套模块和 cgo 模式。源码单文件上限 8 MiB，包图含依赖源码上限 32 MiB，私有事实总量上限 512 MiB。超过限制会失败。未提供 SSA、接口实现枚举或运行时分派推断。

## 开发与验证

构建工具链默认位于 `target/ts-facts-tools/go`，可用 `CODEANA_TEST_GO_HOME` 指定匹配锁文件的 Go 目录。测试生成绑定需要固定 protoc 和已缓存的 protobuf Go 模块。生产运行可用 `CODEANA_GO_SDK` 指定绝对路径，默认加载二进制同级目录的上一级下的 `lib/go/current`。

```sh
just test-java
just test-go-semantics
just build-go-native
just test-go-core
just test-go-product
just test-go-faults
just test-go-multilang
just package-go /absolute/new/go-package
just test-go-release /absolute/new/go-package
```

混合测试还需要本协议的 Java、Rust、Python 和 JS/TS 后端。单轮测量使用 `just test-go-performance-once PACKAGE EVIDENCE`，固定输入和空 home，成功或失败均保留回执。不能据此推断稳定容量或其他平台的表现。

## 直接调用归属

包级一一对应的 RHS 归各变量。多返回值和空标识符使用独立执行区域，INITIALIZES 指向非空变量。函数文字和多个 init 各有自己的 ID。分析协议 3 单独传输标识符字节范围，Rust 核验文本后换算位置。方法的 DECLARES 与文件的 CONTAINS 分开。
