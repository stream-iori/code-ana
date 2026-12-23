set shell := ["bash", "-euo", "pipefail", "-c"]

default:
  @just --list

build:
  cargo build --workspace

java:
  ./scripts/build-java-jvm.sh

java-native:
  ./scripts/build-java-native.sh

daemon: build
  ./target/debug/codeana-daemon

daemon-start: build
  ./target/debug/codeana-cli daemon start

worker: build java-native
  ./target/debug/codeana-java-worker ./lang-java-adaptor/target/native/libcodeana_java.dylib

smoke:
  ./scripts/smoke.sh

check-docs:
  python3 scripts/check-docs.py
  python3 tests/documentation_contract_tests.py

test-preflight evidence:
  python3 tests/local_test_gate.py preflight {{quote(evidence)}}

test-local base="HEAD" evidence="":
  python3 tests/local_test_gate.py local {{quote(base)}} {{quote(evidence)}}

test-stability evidence:
  python3 tests/stability_soak.py {{quote(evidence)}} --mode stability

test-stress evidence:
  python3 tests/stability_soak.py {{quote(evidence)}} --mode stress

test-soak evidence:
  python3 tests/stability_soak.py {{quote(evidence)}} --mode soak

test-fast evidence:
  python3 tests/local_test_gate.py fast {{quote(evidence)}}

# CLI model E2E. Use --help for suites. Only --codex starts model sessions.
[positional-arguments]
test-cli-model-e2e *args:
  @PYTHONPATH=tests python3 -B -m e2e.cli_model "$@"

test-pr base evidence:
  python3 tests/local_test_gate.py pr {{quote(base)}} {{quote(evidence)}}

test-full evidence:
  python3 tests/local_test_gate.py full {{quote(evidence)}}

test-verify base evidence:
  python3 tests/local_test_gate.py verify {{quote(base)}} {{quote(evidence)}}

test-resume evidence:
  python3 tests/local_test_gate.py resume {{quote(evidence)}}

test-release evidence rust_package python_package ts_package java_sdk go_package java_package:
  python3 tests/local_test_gate.py release {{quote(evidence)}} {{quote(rust_package)}} {{quote(python_package)}} {{quote(ts_package)}} {{quote(java_sdk)}} {{quote(go_package)}} {{quote(java_package)}}

# Rust product checks; no JDK required.
check-style:
  just check-architecture
  cargo fmt --all -- --check
  cargo fmt --manifest-path lang-python-adaptor/Cargo.toml --all -- --check
  cargo clippy --workspace --all-targets --locked -- -D warnings -D clippy::undocumented_unsafe_blocks -D clippy::wildcard_imports
  cargo clippy --manifest-path lang-python-adaptor/Cargo.toml --workspace --all-targets --locked -- -D warnings -D clippy::undocumented_unsafe_blocks -D clippy::wildcard_imports

  cargo fmt --manifest-path lang-typescript-adaptor/probe/host/Cargo.toml -- --check
  cargo clippy --manifest-path lang-typescript-adaptor/probe/host/Cargo.toml --all-targets --locked -- -D warnings -D clippy::undocumented_unsafe_blocks -D clippy::wildcard_imports

check-architecture:
  python3 scripts/check-architecture.py
  python3 tests/architecture_boundary_tests.py
  python3 tests/backend_gate_tests.py

test-rust:
  just check-docs
  just check-architecture
  python3 scripts/generate-compact-schema.py --check
  cargo fmt --all -- --check
  cargo test --workspace --locked
  cargo build --workspace --locked
  python3 tests/rust_graph_e2e.py
  python3 tests/cli_contract_e2e.py
  python3 tests/query_batch_e2e.py
  python3 tests/live_index_e2e.py
  python3 tests/diagnostics_profile_tests.py
  python3 tests/rust_language_e2e.py
  python3 tests/rust_comment_e2e.py
  python3 tests/rust_dogfood_tests.py
  python3 tests/sdkman_java_tests.py
  python3 tests/java_bundle_manifest_tests.py
  python3 tests/sdk_manifest_tests.py
  python3 tests/java_package_tests.py
  python3 tests/java_reference_tests.py
  python3 tests/java_compact_single_tests.py
  python3 tests/rust_upstream_text_search.py
  cargo clippy --workspace --all-targets --locked -- -D warnings -D clippy::undocumented_unsafe_blocks -D clippy::wildcard_imports

test-rust-release:
  ./scripts/package-rust.sh
  python3 tests/release_fixture_gate.py --kind rust --package "dist/codeana-rust-$(uname -s)-$(uname -m)" --evidence "target/rust-release-$(date +%Y%m%d-%H%M%S)"

demo-rust:
  ./scripts/demo-rust.sh

package-rust:
  ./scripts/package-rust.sh

# Installed Native Java 8/17, Python and JS/TS SDKs are required.
test-git-worktree:
  cargo build --workspace --locked
  ./scripts/build-python.sh
  CODEANA_JAVA_BACKEND=native python3 tests/git_worktree_e2e.py

# Java bridge and model checks use SDKMAN Java 8 and the pinned GraalVM 25.
test-java:
  ./scripts/test-java.sh

# Static ownership audit runs separately and does not rebuild sealed bundles.
test-java-source-audit:
  JAVA_HOME="$HOME/.sdkman/candidates/java/25.3.4+1.r25-graal" mvn -q -f lang-java-adaptor/migration-audit/process-architecture/pom.xml test

# Original component tests run against an already accepted runner, without rebuilding it.
test-java-upstream-audit runner:
  JAVA_HOME="$HOME/.sdkman/candidates/java/25.3.4+1.r25-graal" mvn -q -f lang-java-adaptor/migration-audit/upstream-components/pom.xml -Dcodeana.audit.runner="{{runner}}" test

test-java-jvm-components evidence:
  python3 tests/acceptance_support_tests.py
  python3 tests/java_source_cases_tests.py
  python3 tests/java_coverage_acceptance_gate_tests.py
  python3 tests/java_native_build_gate_tests.py
  python3 tests/java_native_install_tests.py
  python3 tests/java_performance_monitor_v2_tests.py
  python3 tests/java_performance_stable_runtime_tests.py
  python3 tests/java_performance_upgrade_runtime_tests.py
  python3 tests/java_jvm_gate.py --evidence "{{evidence}}"
  python3 tests/java_jvm_bootstrap_tests.py

test-java-jvm-product evidence:
  cargo build --workspace --locked
  python3 tests/java_jvm_product_gate.py --backend jvm --group graph --evidence "{{evidence}}"

test-java-jvm-fixtures evidence:
  just test-java-jvm-components "{{evidence}}/components"
  just test-java-jvm-product "{{evidence}}/graph"

test-java-jvm-complete evidence:
  just test-java-jvm-fixtures "{{evidence}}"
  python3 tests/java_complete_gate.py --evidence {{quote(evidence)}}

# Build all five packages from one release workspace and the verified Native bundle.
package-release output:
  python3 scripts/check-java-jvm-acceptance.py
  cargo build --release --locked --workspace
  ./scripts/build-python.sh --release
  ./scripts/build-java-native.sh
  python3 scripts/install-java-native.py
  ./scripts/package-rust.sh --from-build --output "{{output}}/rust"
  python3 scripts/package-python.py --output "{{output}}/python"
  python3 scripts/package-go.py --output "{{output}}/go"
  python3 scripts/package-typescript.py --output "{{output}}/typescript"
  ./scripts/package-java.sh --from-build --output "{{output}}/java"

java-reference:
  python3 scripts/build-java-reference.py

test-java-maven:
  cargo build --locked -p codeana-cli
  ./scripts/build-java-maven.sh "$PWD/target/java-maven-fixture"
  CODEANA_TEST_MAVEN_WORKER="$PWD/target/java-maven-fixture/maven-input-worker.jar" python3 tests/java_maven_export.py
  CODEANA_TEST_MAVEN_WORKER="$PWD/target/java-maven-fixture/maven-input-worker.jar" python3 tests/java_maven_alignment.py

test-java-native:
  ./scripts/build-java-native.sh --build-only
  cargo build --workspace --locked
  python3 scripts/install-java-native.py
  python3 tests/java_native_manifest_tests.py
  python3 tests/java_native_lifecycle.py
  CODEANA_JAVA_BACKEND=native python3 tests/java_graph_storage.py
  CODEANA_JAVA_BACKEND=native python3 tests/comment_search_e2e.py
  CODEANA_JAVA_BACKEND=native python3 tests/java17_e2e.py
  CODEANA_JAVA_BACKEND=native python3 tests/java25_e2e.py
  CODEANA_JAVA_BACKEND=native python3 tests/comment_lifecycle_e2e.py
  CODEANA_JAVA_BACKEND=native python3 tests/comment_ownership_e2e.py
  CODEANA_JAVA_BACKEND=native python3 tests/java_native_environment.py
  python3 tests/java_native_crash_e2e.py
  CODEANA_JAVA_BACKEND=native python3 tests/index_checkpoint_e2e.py JavaBatchCheckpoint

# Run a freshly built native bundle with the same recorded Java fixture groups.
test-java-native-product evidence:
  cargo build --workspace --locked
  python3 scripts/install-java-native.py
  python3 tests/java_jvm_product_gate.py --backend native --group graph --evidence "{{evidence}}"

test-java-native-lifecycle evidence:
  cargo build --workspace --locked
  python3 scripts/install-java-native.py
  python3 tests/java_jvm_product_gate.py --backend native --group lifecycle --evidence "{{evidence}}"

# Check an installed Native SDK at another location without replacing active files.
test-java-native-relocation evidence:
  python3 scripts/test-java-sdk-relocation.py --evidence "{{evidence}}"

test-java-e2e:
  cargo build --workspace --locked
  CODEANA_JAVA_BACKEND=native python3 tests/java_graph_storage.py
  CODEANA_JAVA_BACKEND=native python3 tests/comment_search_e2e.py
  CODEANA_JAVA_BACKEND=native python3 tests/java17_e2e.py
  CODEANA_JAVA_BACKEND=native python3 tests/java25_e2e.py
  CODEANA_JAVA_BACKEND=native python3 tests/java_native_environment.py
  python3 tests/java_native_crash_e2e.py

package-java:
  ./scripts/package-java.sh

test-java-release:
  ./scripts/build-java-native.sh --build-only
  cargo build --workspace --locked
  cargo build --release --workspace --locked
  python3 scripts/install-java-native.py
  python3 tests/java_release.py --bin-root "$PWD/target/debug" --stage-release

# Separate Cargo workspace preserves rust-analyzer's Unicode dependency pin.
build-python:
  ./scripts/build-python.sh

test-python-core:
  python3 tests/python_inputs_test.py
  cargo fmt --manifest-path lang-python-adaptor/Cargo.toml --all -- --check
  cargo test --manifest-path lang-python-adaptor/Cargo.toml --workspace --locked
  cargo clippy --manifest-path lang-python-adaptor/Cargo.toml --workspace --all-targets --locked -- -D warnings -D clippy::undocumented_unsafe_blocks -D clippy::wildcard_imports

test-python:
  just test-java
  just test-python-core
  cargo build --workspace --locked
  ./scripts/build-python.sh
  python3 tests/python_language_e2e.py
  python3 tests/python_comment_e2e.py
  python3 tests/prepared_inputs_e2e.py --backends rust,python
  python3 tests/multilang_analysis_e2e.py --backends rust,python

package-python output:
  cargo build --release --workspace --locked
  ./scripts/build-python.sh --release
  python3 scripts/package-python.py --output '{{output}}'

test-python-release package:
  python3 tests/release_fixture_gate.py --kind python --package '{{package}}' --evidence "target/python-release-$(date +%Y%m%d-%H%M%S)"

# Java combinations require the matching installed Native SDK.
test-python-mixed:
  python3 tests/comment_mixed_e2e.py
  python3 tests/python_language_e2e.py PythonJava.test_java_python_and_three_language_publication
  CODEANA_TEST_REAL_JAVA=1 python3 tests/prepared_inputs_e2e.py --backends java,rust,python

# Matching Java SDK and frozen Rust inputs are required; no iopengw dependency.
test-comment-lifecycle:
  cargo build --workspace --locked
  CODEANA_JAVA_BACKEND=native python3 tests/comment_lifecycle_e2e.py
  CODEANA_JAVA_BACKEND=native python3 tests/comment_ownership_e2e.py

# Freeze binaries/SDK and exact generated inputs before validating then measuring once.
comment-fixture-prepare directory:
  python3 scripts/comment-feature-acceptance.py prepare --directory '{{directory}}'

comment-fixture-functional directory:
  python3 scripts/comment-feature-acceptance.py run --directory '{{directory}}' --mode functional

comment-fixture-measure directory:
  python3 scripts/comment-feature-acceptance.py measure --directory '{{directory}}'

# Matching JVM/Native bundles required; both use the same Java 17 public truth.
test-java17:
  CODEANA_JAVA_BACKEND=jvm python3 tests/java17_e2e.py
  CODEANA_JAVA_BACKEND=native python3 tests/java17_e2e.py

# Real single/pair/triple backends and per-unit Full/Delta/Reuse/Removed/FilesOnly.
test-multilang:
  cargo build --workspace --locked
  ./scripts/build-python.sh
  CODEANA_JAVA_BACKEND=native CODEANA_TEST_REAL_JAVA=1 python3 tests/multilang_analysis_e2e.py --backends java,rust,python

# Go SDK builds are explicit; normal Cargo builds never invoke Go.
build-typescript-native source go_home output evidence:
  python3 scripts/build-typescript-native.py --source '{{source}}' --go-home '{{go_home}}' --output '{{output}}' --evidence '{{evidence}}'

# Detached Checker truth from locked sources; no SDK or public product claim.
test-typescript-semantics source go_home evidence:
  python3 scripts/test-typescript-semantics.py --source '{{source}}' --go-home '{{go_home}}' --evidence '{{evidence}}'

test-typescript-core sdk fixture_sdk evidence:
  cargo test -p codeana-contracts -p codeana-worker-runtime -p codeana-typescript-worker --locked
  cargo build -p codeana-typescript-worker --locked
  cargo clippy -p codeana-contracts -p codeana-worker-runtime -p codeana-typescript-worker --all-targets --locked -- -D warnings -D clippy::undocumented_unsafe_blocks -D clippy::wildcard_imports
  python3 tests/typescript_abi_e2e.py --sdk '{{sdk}}' --fixture-sdk '{{fixture_sdk}}' --evidence '{{evidence}}'

# Real compiler inventory and the public Rust capture port; SDK is explicit.
test-typescript-inputs sdk evidence:
    cargo test -p codeana-config --locked
    cargo build -p codeana-typescript-worker --locked
    cargo clippy -p codeana-config --all-targets --locked -- -D warnings -D clippy::undocumented_unsafe_blocks -D clippy::wildcard_imports
    python3 tests/typescript_inputs_e2e.py --sdk '{{sdk}}' --evidence '{{evidence}}'

# Genuine preparation; neither gate claims public semantic indexing.
test-typescript-prepare sdk evidence:
    cargo build -p codeana-typescript-worker --locked
    python3 tests/typescript_prepare_e2e.py --sdk '{{sdk}}' --evidence '{{evidence}}'

# Actual C ABI archive -> public store/query; no product worker IPC claim.
test-typescript-graph sdk evidence:
    cargo build --workspace --locked
    CODEANA_TYPESCRIPT_SDK='{{sdk}}' CODEANA_TYPESCRIPT_GRAPH_EVIDENCE='{{evidence}}' cargo test -p codeana-application --test typescript_graph --locked actual_typescript_archive_publishes_and_queries_real_declarations_and_calls -- --ignored --exact --nocapture

test-typescript-provider sdk evidence:
    cargo build -p codeana-cli -p codeana-daemon -p codeana-typescript-worker --locked
    python3 tests/typescript_provider_e2e.py --sdk '{{sdk}}' --evidence '{{evidence}}'

# Same checked-in fixtures drive Go frozen replay and actual Rust capture.
test-typescript-resolution sdk evidence:
    cargo build -p codeana-typescript-worker --locked
    python3 tests/typescript_resolution_e2e.py --sdk '{{sdk}}' --evidence '{{evidence}}'

# Explicit target-volume truth; this gate requires a case-insensitive volume.
test-typescript-spelling sdk evidence:
    cargo build -p codeana-typescript-worker --locked
    python3 tests/typescript_spelling_e2e.py --sdk '{{sdk}}' --evidence '{{evidence}}'

# Actual public capture -> frozen Go VFS -> verified facts -> Rust graph rows.
test-typescript-handoff sdk evidence:
    cargo build -p codeana-typescript-worker --locked
    python3 tests/typescript_inputs_e2e.py --sdk '{{sdk}}' --evidence '{{evidence}}' --handoff

# Actual CLI graph/worktree/update checks; SDK must already be built.
test-typescript-product sdk evidence:
  cargo build -p codeana-cli -p codeana-daemon -p codeana-typescript-worker --locked
  CODEANA_TYPESCRIPT_SDK='{{sdk}}' python3 tests/typescript_product_e2e.py --evidence '{{evidence}}'

# All real backends must be installed; no silent scope skip.
test-typescript-multilang sdk evidence:
  cargo build --workspace --locked
  ./scripts/build-python.sh
  CODEANA_TYPESCRIPT_SDK='{{sdk}}' python3 tests/multilang_analysis_e2e.py --backends java,rust,python,typescript --evidence '{{evidence}}'

# Resource/foreign-runtime failures use isolated test SDKs.
test-typescript-resources sdk evidence:
  cargo build -p codeana-cli -p codeana-daemon -p codeana-typescript-worker --locked
  CODEANA_TYPESCRIPT_SDK='{{sdk}}' python3 tests/typescript_resources_e2e.py --evidence '{{evidence}}'

test-typescript-faults sdk evidence:
  cargo build -p codeana-cli -p codeana-daemon -p codeana-typescript-worker --locked
  CODEANA_TYPESCRIPT_SDK='{{sdk}}' python3 tests/typescript_faults_e2e.py --evidence '{{evidence}}'

install-typescript-native sdk:
  python3 scripts/install-typescript-native.py --sdk '{{sdk}}'

test-typescript-install sdk fixture_sdk evidence:
  cargo build -p codeana-typescript-worker --locked
  python3 tests/typescript_install_e2e.py --sdk '{{sdk}}' --fixture-sdk '{{fixture_sdk}}' --evidence '{{evidence}}'

package-typescript output:
  cargo build --release --workspace --locked
  ./scripts/build-python.sh --release
  python3 scripts/package-typescript.py --output '{{output}}'


test-typescript-release package:
  python3 tests/typescript_release_e2e.py --package '{{package}}' --evidence "target/typescript-c-abi/release-$(date +%Y%m%d-%H%M%S)"

# Run the actual package across all backends; Java SDK is installed separately.
test-typescript-package-matrix package java_sdk evidence:
  python3 tests/typescript_package_matrix.py --package '{{package}}' --java-sdk '{{java_sdk}}' --evidence '{{evidence}}'

# Exclusive sentinel: one measurement only; preserves failures without retry.
test-typescript-performance-once package evidence:
  python3 tests/typescript_performance_once.py --package '{{package}}' --evidence '{{evidence}}'

# First-version JS/TS product gate; every component requires a new evidence path.
test-typescript sdk evidence:
  cargo build -p codeana-cli -p codeana-daemon -p codeana-typescript-worker --locked
  python3 tests/typescript_provider_e2e.py --sdk '{{sdk}}' --evidence '{{evidence}}/provider'
  CODEANA_TYPESCRIPT_SDK='{{sdk}}' python3 tests/typescript_product_e2e.py --evidence '{{evidence}}/product'
  CODEANA_TYPESCRIPT_SDK='{{sdk}}' python3 tests/typescript_resources_e2e.py --evidence '{{evidence}}/resources'
  CODEANA_TYPESCRIPT_SDK='{{sdk}}' python3 tests/typescript_faults_e2e.py --evidence '{{evidence}}/faults'

# Go uses a separate pinned Go SDK. Cargo builds do not invoke Go.
build-go-native:
  python3 scripts/build-go-native.py

test-go-semantics:
  python3 scripts/test-go.py semantics

test-go-core:
  cargo test -p codeana-syntax -p codeana-go-worker --locked
  cargo test -p codeana-config -p codeana-model -p codeana-contracts -p codeana-storage --locked

build-go:
  cargo build -p codeana-cli -p codeana-daemon -p codeana-go-worker --locked

test-go-inputs: build-go
  python3 scripts/test-go.py inputs

test-go-graph: build-go
  python3 scripts/test-go.py graph

test-go-product: build-go
  python3 scripts/test-go.py product

test-go-faults: build-go
  python3 scripts/test-go.py faults

test-go-multilang:
  cargo build --workspace --locked
  python3 scripts/test-go.py multilang

package-go output:
  cargo build --release --locked -p codeana-cli -p codeana-daemon -p codeana-go-worker
  python3 scripts/package-go.py --output '{{output}}'

test-go-release package:
  python3 scripts/test-go.py release --package '{{package}}'

test-go-performance-once package evidence:
  python3 tests/go_performance_once.py --package '{{package}}' --evidence '{{evidence}}'
