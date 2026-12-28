#!/usr/bin/env python3
"""Adversarial fixtures prove architecture checks reject regressions, not just today's tree."""
import importlib.util
import pathlib
import unittest
import tempfile

spec=importlib.util.spec_from_file_location('architecture', pathlib.Path(__file__).resolve().parents[1]/'scripts/check-architecture.py')
architecture=importlib.util.module_from_spec(spec);spec.loader.exec_module(architecture)

class Boundaries(unittest.TestCase):
    def test_dispatch_requires_explicit_membership(self):
        for path in ['crates/query/src/java_dispatch.rs', 'crates/query/src/java_dispatch/wiring.rs']:
            self.assertTrue(architecture.rust_violations(path, "let owner = signature.rsplit_once('#');"))
            self.assertFalse(architecture.rust_violations(path, "let owner = member.declaring_owner;"))

    def test_panic_and_poison_rules(self):
        for snippet in ('m.lock().unwrap_or_else(|err| err.into_inner())',
                        'm.lock().unwrap_or_else(PoisonError::into_inner)',
                        'use std::panic::catch_unwind as recover;'):
            self.assertTrue(architecture.style_violations('src/lib.rs', snippet))
        self.assertFalse(architecture.style_violations('src/lib.rs', 'm.lock().ok()?'))
        self.assertTrue(architecture.style_violations('crates/storage/src/index_db.rs',
                                                       'fn unrelated() { catch_unwind(f); }'))

    def test_source_scan_dispatches_configuration_and_all_backends(self):
        with tempfile.TemporaryDirectory() as temp:
            root = pathlib.Path(temp)
            (root/'Cargo.toml').write_text('[workspace]\nmembers=["crates/*"]\n')
            graph = {}
            for name in ('config', 'application'):
                package = 'codeana-' + name
                folder = root/'crates'/name
                (folder/'src').mkdir(parents=True)
                (folder/'Cargo.toml').write_text(f'[package]\nname="{package}"\n')
                graph[package] = set()
            config = root/'crates/config/src/capture.rs'
            config.write_text('fn capture(_: &codeana_model::TaskInput) {}')
            modules = ('java', 'rust_inputs', 'python_inputs', 'go_inputs', 'typescript_inputs')
            files = []
            for index, name in enumerate(modules):
                other = modules[(index + 1) % len(modules)]
                file = root/'crates/application/src'/name/'nested.rs'
                file.parent.mkdir()
                file.write_text(f'fn bad() {{ crate::{other}::prepare(); }}')
                files.append(file)
            errors = architecture.check_rust_sources(root, graph)
            for file in [config, *files]:
                self.assertTrue(any(str(file.relative_to(root)) in e for e in errors), errors)
            config.write_text('fn capture(_: &CaptureOptions) {}')
            for file in files:
                file.write_text('fn ok() { crate::inputs::prepare(); }')
            self.assertEqual(architecture.check_rust_sources(root, graph), [])

    def test_execution_uses_worker_sessions_without_owning_capacity(self):
        for name in ('indexing.rs', 'indexing/execution.rs', 'compare/historical.rs',
                     'index_plan.rs', 'task_execution.rs'):
            path = 'crates/application/src/' + name
            for bad in ('workers.reserve(2, token)', 'use tokio::sync::Semaphore as Slots;',
                        'worker_budget::Sampler::default()', 'workers.check_budget()',
                        'limits.max_task_rss_bytes', 'limits.max_worker_processes'):
                self.assertTrue(architecture.rust_violations(path, bad), (name, bad))
            self.assertFalse(architecture.rust_violations(path, 'workers.run_index(&ready, control, cancel, work)'))

    def test_daemon_factory_and_store_cannot_keep_per_operation_authority(self):
        path = 'crates/application/src/worker_service.rs'
        for field in ('reservation: Arc<Mutex<Option<OwnedSemaphorePermit>>>',
                      'rss: Option<Arc<worker_budget::Budget>>', 'isolated: bool'):
            self.assertTrue(architecture.rust_violations(path, 'struct WorkerService {'+field+'}'))
        self.assertFalse(architecture.rust_violations(path, 'struct WorkerService { capacity: WorkerCapacity }'))
        path = 'crates/storage/src/lib.rs'
        for field in ('policy: BlobInstallPolicy', 'repair_project: Option<String>'):
            self.assertTrue(architecture.storage_rust_violations(path, 'struct Store {'+field+'}'))
        self.assertFalse(architecture.storage_rust_violations(path, 'struct Store { coord: Coordination }'))

    def test_pending_recovery_has_a_narrow_owner(self):
        path = 'crates/application/src/maintenance.rs'
        for service in ('Engine', 'task_runner::TaskService'):
            self.assertTrue(architecture.rust_violations(path, 'struct Maintenance { runtime: Arc<'+service+'> }'))
        self.assertFalse(architecture.rust_violations(path, 'struct Maintenance { recovery: TaskReconciler }'))
        path = 'crates/application/src/task_runner/terminal.rs'
        for name in ('persist', 'notify', 'record_outcome'):
            self.assertTrue(architecture.rust_violations(path, 'fn '+name+'() { code == ErrorCode::RecoveryPending }'))
        self.assertFalse(architecture.rust_violations(path,
            'fn prepare_terminal() { code == ErrorCode::RecoveryPending } fn persist() { TerminalDecision::RecoveryPending }'))

    def test_recovery_commands_only_appear_in_presentation(self):
        for path, check in [('crates/application/src/query_service.rs', architecture.rust_violations),
                            ('crates/storage/src/live.rs', architecture.storage_rust_violations),
                            ('crates/storage/src/graph_recovery.rs', architecture.storage_rust_violations),
                            ('crates/storage/src/blobs.rs', architecture.storage_rust_violations)]:
            for command in ('storage recover --apply', 'index build --full'):
                message = 'format!("run '+command+'")'
                self.assertTrue(check(path, message))
                self.assertFalse(check(path, '// '+command+'\n#[cfg(test)] mod tests { '+message+' }'))
                self.assertFalse(architecture.rust_violations('crates/application/src/presentation/recovery.rs', message))

    def test_configuration_and_runtime_cannot_import_dispatch_responsibilities(self):
        for field in ('TaskInput', 'OperationArgs'):
            self.assertTrue(architecture.config_violations(
                'crates/config/src/capture.rs', f'fn capture(request: &{field}) {{}}'))
        self.assertFalse(architecture.config_violations(
            'crates/config/src/capture.rs', 'fn capture(options: &CaptureOptions) {}'))
        for name in ('query_store', 'comparison_store'):
            self.assertTrue(architecture.rust_violations(
                'crates/application/src/task_runner/lifecycle.rs', f'fn {name}(&self) {{}}'))

    def test_services_cannot_regain_a_concrete_store(self):
        for path in ('task_runner/lifecycle', 'paging', 'reports', 'query_service', 'operation_router',
                     'compare/reference', 'maintenance', 'query_batch'):
            source = 'crates/application/src/' + path + '.rs'
            self.assertTrue(architecture.rust_violations(source, 'struct Service { store: codeana_storage::Store }'))
            self.assertFalse(architecture.rust_violations(source, 'struct Service { pages: Arc<dyn PageRepository> }'))

    def test_recovery_components_cannot_capture_the_orchestrator(self):
        for path in ('ModeledInference.java', 'ModeledCandidates.java', 'ModeledSelection.java'):
            self.assertTrue(architecture.java_violations(path, 'private final JavaModeledCallRecovery owner;'))
            self.assertFalse(architecture.java_violations(path, 'private final RecoveryState state;'))

    def test_task_context_stays_narrow_after_module_split(self):
        for name in ['task_runner.rs', 'task_runner/terminal.rs']:
            self.assertTrue(architecture.rust_violations('crates/application/src/' + name,
                'struct TaskContext { repo: TaskRepository }'))

    def test_index_checkpoint_is_an_adapter_detail(self):
        for path in ['indexing.rs', 'indexing/execution/delivery.rs']:
            path = 'crates/application/src/' + path
            self.assertTrue(architecture.rust_violations(path, 'use codeana_storage::IndexCheckpoint as Handle;'))
            self.assertFalse(architecture.rust_violations(path, 'use crate::ports::Checkpoint;'))

    def test_tree_sitter_is_rejected_everywhere(self):
        graph, _ = architecture.dependency_graph(architecture.ROOT)
        graph['codeana-application'].add('tree-sitter-java')
        graph['codeana-syntax'].add('tree_sitter')
        violations = architecture.dependency_violations(graph)
        self.assertIn('codeana-application: tree-sitter dependencies are forbidden', violations)
        self.assertIn('codeana-syntax: tree-sitter dependencies are forbidden', violations)
        graph['codeana-syntax'].add('codeana-config')
        self.assertTrue(any('codeana-syntax -> codeana-config' in failure
                            for failure in architecture.dependency_violations(graph)))

    def test_candidate_sql_cannot_bypass_its_task_scope_after_a_move_or_alias(self):
        for path in ['crates/storage/src/graph_candidate.rs', 'crates/storage/src/sql_budget.rs',
                     'crates/storage/src/nested/helper.rs',
                     'crates/storage/src/nested/lib.rs']:
            for source in ['Connection::open(path);', 'rusqlite::Connection::open_with_flags(path, flags);',
                           'let open=Connection::open;', 'use rusqlite::Connection as Db; Db::open(path);',
                           'type Db=rusqlite::Connection; Db::open(path);']:
                self.assertTrue(architecture.storage_rust_violations(path, source), (path,source))
            self.assertFalse(architecture.storage_rust_violations(path,'let db=scope.open(path)?;'))
        self.assertFalse(architecture.storage_rust_violations('crates/storage/src/index_db.rs','Connection::open_with_flags(path, flags);'))

    def test_language_combinations_cannot_restore_separate_index_executors(self):
        for source in ['enum ExecutionPolicy { Java, Prepared }', 'self.index_rust(request)',
                       'self.index_python(request)', 'self.index_prepared(request)',
                       'struct JavaAttempt {}', 'struct RustAttempt {}']:
            self.assertTrue(architecture.rust_violations('crates/application/src/indexing/execution.rs', source), source)
        self.assertFalse(architecture.rust_violations('crates/application/src/indexing/execution.rs', 'self.index_units(request);'))

    def test_production_delivery_cannot_drop_or_forge_unit_provenance(self):
        path='crates/application/src/indexing.rs'
        for source in ['store.stage_graph_records_with_context(request);',
                       'let callback=Adapter::stage_graph_records_with_context;',
                       'let origin=Origin::Unit(unit);', 'let origin=Origin::Fixture;']:
            self.assertTrue(architecture.rust_violations(path,source),source)
        self.assertFalse(architecture.rust_violations('crates/application/src/worker.rs','let origin=Origin::Unit(unit);'))
        self.assertTrue(architecture.rust_violations('crates/application/src/nested/worker.rs','let origin=Origin::Fixture;'))
        self.assertFalse(architecture.rust_violations(path,'let origin=worker.record_origin()?;'))

    def test_storage_dependency_is_detected_through_an_intermediate_crate_and_cycle(self):
        graph={'query':{'helper'},'helper':{'storage'},'storage':{'query'}}
        self.assertEqual(architecture.dependency_path(graph,'query',{'storage'}),['query','helper','storage'])
        self.assertIsNone(architecture.dependency_path({'query':{'model'}},'query',{'storage'}))

    def test_engine_cannot_reacquire_runtime_state_or_be_reexported_by_deref(self):
        app = 'crates/application/src/'
        self.assertTrue(architecture.rust_violations(app+'lib.rs', 'impl Engine {}'))
        self.assertFalse(architecture.rust_violations(app+'engine.rs', 'impl Engine {}'))
        for capability in ('TaskReader', 'TaskRegistration', 'TaskCompletion', 'TaskService'):
            self.assertTrue(architecture.rust_violations(
                app+'task_runner.rs', 'struct TaskContext { repo: Arc<dyn '+capability+'> }'))
            self.assertTrue(architecture.rust_violations(
                app+'task_runner/recovery.rs', 'struct TaskReconciler { tasks: Arc<dyn '+capability+'> }'))
        self.assertTrue(architecture.rust_violations('lib.rs','pub struct Engine { jobs: Mutex<BTreeMap<TaskId, Job>> }'))
        self.assertFalse(architecture.rust_violations('lib.rs','pub struct Engine { tasks: Arc<TaskService>, execution: TaskExecution, generation: String }'))
        self.assertTrue(architecture.rust_violations('paging.rs','impl Deref for PagingService { type Target = Engine; }'))
        self.assertTrue(architecture.rust_violations('reports.rs','impl Engine { fn report(&self) {} }'))

    def test_index_and_service_cannot_reach_other_tasks_or_the_raw_store(self):
        for path in ['indexing.rs', 'indexing/execution.rs', 'indexing/nested/helper.rs', 'rust_inputs.rs']:
            path = 'crates/application/src/' + path
            for source in ['self.jobs.lock()', 'let store: Store;', 'let repository: Arc<dyn TaskRepository>;']:
                self.assertTrue(architecture.rust_violations(path, source), (path, source))
            self.assertFalse(architecture.rust_violations(path, 'self.task.event(event); self.index.publish(candidate);'))
        self.assertTrue(architecture.rust_violations('ports.rs','trait IndexBaselineReader: SourceContext { fn rust_baseline_summary(); }'))

    def test_a_language_unit_cannot_start_or_prepare_another_language(self):
        self.assertTrue(architecture.rust_violations('java.rs','crate::python_inputs::prepare_inputs(capture);'))
        self.assertTrue(architecture.rust_violations('java.rs','Worker::start_python(config);'))
        self.assertTrue(architecture.rust_violations('rust_inputs.rs','Worker::start(config);'))
        self.assertFalse(architecture.rust_violations('java.rs','prepare_captured_inputs(capture);'))

    def test_only_the_real_factory_launches_workers_and_only_the_owner_calls_it(self):
        for path in ['crates/application/src/indexing/execution.rs', 'crates/application/src/nested/worker_service.rs']:
            for source in ['Alias::start_language(spec).await;', 'worker.rediscover(input).await;', 'let launch = Alias::start_language; launch(spec).await;']:
                self.assertTrue(architecture.rust_violations(path,source), (path,source))
        for source in ['Alias::start_language(spec).await;', 'worker.rediscover(input).await;', 'let launch = Alias::start_language; launch(spec).await;']:
            self.assertFalse(architecture.rust_violations('crates/application/src/worker_service.rs',source))
        self.assertTrue(architecture.rust_violations('crates/application/src/indexing.rs','service.launch(request).await;'))
        self.assertFalse(architecture.rust_violations('crates/application/src/analysis_unit.rs','service.launch(request).await;'))
        self.assertFalse(architecture.rust_violations('crates/application/src/indexing.rs','// Alias::start_language(spec);\n#[cfg(test)] mod tests { fn helper() { worker.rediscover(input); } }'))

    def test_compiler_types_stay_in_the_worker_source_set(self):
        main='lang-java-adaptor/analysis-core/src/main/java/Leak.java'
        for source in ['import com.sun.tools.javac.code.Type;', 'class Leak { javax.tools.JavaCompiler compiler; }']:
            self.assertTrue(architecture.java_violations(main,source))
        self.assertFalse(architecture.java_violations('lang-java-adaptor/analysis-core/src/worker/java/Compiler.java','import com.sun.tools.javac.code.Type;'))
        self.assertFalse(architecture.java_violations(main,'String flags="jdk.compiler/com.sun.tools.javac.parser"; // com.sun.tools.javac.code.Type'))

    def test_core_cannot_reintroduce_a_framework_or_a_parser_backend(self):
        main='lang-java-adaptor/analysis-core/src/main/java/Leak.java'
        self.assertTrue(architecture.java_violations(main,'new com.anatomist.framework.lombok.LombokJavaModelExtension();'))
        self.assertTrue(architecture.java_violations(main,'import com.github.javaparser.JavaParser;'))

    def test_budget_callback_is_abstract_and_production_never_uses_diagnostic_account(self):
        path='lang-java-adaptor/analysis-core/src/main/java/JavaModelExtension.java'
        required='JavaAnalysisContext augment(JavaAnalysisContext context, JavaBinaryRepository binaries, AnalysisContext resources);'
        self.assertFalse(architecture.java_violations(path,required))
        old='default JavaAnalysisContext augment(JavaAnalysisContext context, JavaBinaryRepository binaries, AnalysisContext resources) { return augment(context,binaries); }'
        self.assertTrue(architecture.java_violations(path,old))
        self.assertTrue(architecture.java_violations('lang-java-adaptor/java-bridge/src/main/java/Runtime.java','registry.overlays();'))
        self.assertFalse(architecture.java_violations('lang-java-adaptor/java-bridge/src/main/java/Runtime.java','registry.overlays(context.analysisContext());'))

    def test_nested_production_modules_cannot_hide_compilers_or_graph_backend_code(self):
        with tempfile.TemporaryDirectory() as temp:
            root=pathlib.Path(temp)
            (root/'Cargo.toml').write_text('[workspace]\nmembers=["crates/application","crates/graph-io","crates/contracts"]\n')
            graph={}
            for folder in ['application','graph-io','contracts']:
                directory=root/'crates'/folder
                (directory/'src/nested').mkdir(parents=True)
                package='codeana-'+folder
                (directory/'Cargo.toml').write_text('[package]\nname="'+package+'"\nversion="0.1.0"\n')
                graph[package]=set()
            files={
                'application':'use pyrefly_types::types::Type;',
                'graph-io':'use codeana_contracts::java as backend;',
                'contracts':'use tokio::sync::mpsc;',
            }
            for folder,source in files.items():
                (root/'crates'/folder/'src/nested/escape.rs').write_text(source)
            errors=architecture.check_rust_sources(root,graph)
            self.assertEqual(len(errors),3,errors)
            self.assertTrue(all('src/nested/escape.rs' in error for error in errors))
            for folder in files:
                (root/'crates'/folder/'src/nested/escape.rs').write_text('// pyrefly is only documentation\nconst NOTE: &str="use pyrefly_types::Type;";')
            self.assertEqual(architecture.check_rust_sources(root,graph),[])

    def test_production_code_after_a_test_module_is_not_hidden(self):
        harmless='#[cfg(test)] mod tests { fn helper() { let note="use pyrefly_types::Type; }"; } }'
        self.assertFalse(architecture.shared_rust_violations('codeana-application',harmless))
        self.assertTrue(architecture.shared_rust_violations('codeana-application',harmless+'\nuse pyrefly_types::Type;'))
        self.assertTrue(architecture.rust_violations('nested/reports.rs','#[cfg(test)] mod tests {}\nimpl Engine { fn report(&self) {} }'))

    def test_aliases_and_intermediate_packages_cannot_hide_a_compiler_dependency(self):
        with tempfile.TemporaryDirectory() as temp:
            root=pathlib.Path(temp)
            (root/'Cargo.toml').write_text('[workspace]\nmembers=["app","bridge"]\n')
            for directory,manifest in {
                'app':'[package]\nname="codeana-application"\nversion="0.1.0"\n[dependencies]\nrenamed={package="helper",path="../bridge"}\n',
                'bridge':'[package]\nname="helper"\nversion="0.1.0"\n[dependencies]\nparser_alias={package="pyrefly",version="1"}\n',
                'lang-python-adaptor':'[workspace]\nmembers=["worker"]\n',
                'lang-python-adaptor/worker':'[package]\nname="codeana-python-worker"\nversion="0.1.0"\n',
            }.items():
                path=root/directory;path.mkdir(parents=True,exist_ok=True);(path/'Cargo.toml').write_text(manifest)
            graph,_=architecture.dependency_graph(root)
            self.assertEqual(graph['codeana-application'],{'helper'})
            self.assertTrue(any('codeana-application -> helper -> pyrefly' in error for error in architecture.dependency_violations(graph)))

    def test_graph_io_and_runtime_boundaries_reject_transitive_storage_or_sdk_loading(self):
        for target in ['codeana-storage','libloading','codeana-rust-adaptor']:
            graph={'codeana-graph-io':{'middle'},'middle':{target}}
            self.assertTrue(any('codeana-graph-io -> middle -> '+target in error for error in architecture.dependency_violations(graph)))
        self.assertTrue(architecture.shared_rust_violations('codeana-graph-io','let child: std::process::Child;'))
        self.assertFalse(architecture.shared_rust_violations('codeana-graph-io','use codeana_contracts::graph_delivery::OutputLimits;'))

    def test_contracts_cannot_reacquire_java_codec_or_ipc_progress(self):
        for source in ['pub struct FrameReader { offset: usize }','pub struct EngineRequest { version: u32 }','use tokio::io::AsyncRead;']:
            self.assertTrue(architecture.shared_rust_violations('codeana-contracts',source))
        self.assertFalse(architecture.shared_rust_violations('codeana-contracts','pub struct Allocation { bytes: u64 }'))
        graph={'codeana-worker-runtime':{'middle'},'middle':{'libloading'}}
        self.assertTrue(any('codeana-worker-runtime -> middle -> libloading' in error for error in architecture.dependency_violations(graph)))

    def test_read_only_input_io_cannot_acquire_a_domain_or_compiler_through_a_helper(self):
        for target in ['codeana-model','codeana-config','codeana-typescript-worker','libloading']:
            graph={'codeana-input-io':{'middle'},'middle':{target}}
            self.assertTrue(any('codeana-input-io -> middle -> '+target in error for error in architecture.dependency_violations(graph)))

if __name__=='__main__': unittest.main(verbosity=2)
