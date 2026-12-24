# codeana Java 分发

Native 默认采用 G1，worker 进程内复用一个 isolate；显式 `CODEANA_NATIVE_GC=serial` 可构建 Serial。

当前 bundle 使用逻辑 schema 38、物理 schema 22 和 adapter `anatomist-4a903272-codeana-graph7-analysis20`。GRA1、C ABI、worker 与 Java analysis 版本见[公共契约](contracts.md#现行版本)。旧 adapter bundle 要求成套重建。

包内包含 CLI、daemon、Java host worker、Rust 语言 worker、GraalVM 共享库、Java 8／17／25 编译器桥、Maven 输入 worker 和 C header。目标 JDK 由本机 SDKMAN 提供，不随包分发。混合语言使用同包 Rust worker 与 `codeana-export-rust-inputs`；Rust 输入导出需要 Python 3.11+，Java 包提供 `codeana-export-java-inputs` 及其同前缀的 Maven 扩展。

开发验收可用 `scripts/package-java.sh --from-build --output /new/package/path` 从已冻结产物打包，先检查 Native 与三个目标桥的 SHA，不重新编译；指定输出目录必须尚不存在。`python3 tests/java_release.py` 检查完整包校验清单，并从包内 bin/lib 执行真实 CLI、daemon、Java worker 的类型化图、增量/删除、XML、取消/崩溃/OOM 恢复及错误 JDK 用例；当前测试组和回执决定实际执行范围。该门禁不替代全部能力差分和独占容量验收。

正式分发使用[同批构建和验收流程](delivery.md#macos-arm64-同批分发)。保留完整 JVM 回执、Native 清单与对应摘要。单独的开发包检查只覆盖该包的测试范围。

## 验证并运行 fixture

在解压目录执行；示例复制到独立临时工作区：

```sh
shasum -a 256 -c SHA256SUMS
demo_workspace=$(mktemp -d "${TMPDIR:-/tmp}/codeana-demo.XXXXXX")
cp -R fixtures/base "$demo_workspace/project"
mkdir -m 700 "$demo_workspace/home"
cat > "$demo_workspace/home/config.toml" <<CONFIG
schema_version = 1
kind = "user"
[limits]
max_workers = 1
[toolchains.java8]
language = "java"
home = "$HOME/.sdkman/candidates/java/8.0.492-zulu"
CONFIG
./bin/codeana-cli --home "$demo_workspace/home" --project "$demo_workspace/project" index
./bin/codeana-cli --home "$demo_workspace/home" --project "$demo_workspace/project" calls main
./bin/codeana-cli --home "$demo_workspace/home" --project "$demo_workspace/project" source main
./bin/codeana-cli --home "$demo_workspace/home" daemon stop
```

若已安装其他 SDKMAN Java 8，请将 `home` 改为对应绝对路径。默认 CLI 自动启动同目录 daemon。Linux、Gradle、完整框架推断与大型项目容量仍待验收。

Maven 项目先由用户显式准备 metadata：

```sh
./bin/codeana-export-java-inputs --project /absolute/project --output /absolute/project/.code-ana/java-inputs.json
```

导出器需要 Maven 和 SDKMAN Java 8。`--output` 写 schema 5 清单，`--export` 可另存运行回执。两者使用不同的新路径。一次 Maven 会话通过 core extension 导出有效模型和已调解依赖，并在生命周期前退出；可能下载依赖。索引只消费已有输入，不调用 Maven、不运行处理器、不生成业务 class。项目配置与能力范围见 [现行配置](configuration.md)，实际验证见 [当前验证范围](current-state.md)。

开发回归使用 `just test-java-native` / `just test-java-release`；开发构建不替代完整迁移验收。测试需保留原执行路径时，可使用 `python3 tests/java_release.py --bin-root "$PWD/target/debug" --stage-release`；先校验包与原路径二进制/SDK 字节完全一致，再运行用例，执行路径会进入回执。`--stage-release` 要求原路径无活跃进程，归档并临时原子安装 release 字节，测试后恢复原二进制。

分发回归校验并暂存 CLI、daemon、Java 导出器和两个语言 worker，使用同包的 Maven 扩展验证导出。

## 目标工具链

构建脚本通过 SDKMAN 匹配 Java 17 与 25，合并指向同一安装的别名。使用 `CODEANA_JAVA17_HOME` 或 `CODEANA_JAVA25_HOME` 指定 SDKMAN 别名或绝对路径。运行 `python3 scripts/resolve-sdkman-java.py 25` 查看实际目标 JDK 路径。

产品仍要求在用户配置的 toolchains 中显式登记该路径，在项目 languages.java.analysis 中设置 source_version 和对应 toolchain 别名；实际主版本不匹配会在分析前拒绝。Java 8 的配置保持可用，混合目标版本拒绝。schema 5 SDK 的 Java 后端身份登记 8／17／25 桥及摘要，Native 的 ABI/GC/build_mode 位于 backend.runtime，缺桥、旧协议、摘要错误或混装包拒绝；Rust 和三语言 worker 应成套更新，旧图库使用 index build --full。
