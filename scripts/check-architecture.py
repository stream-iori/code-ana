#!/usr/bin/env python3
"""Enforce ownership and language dependency boundaries without a JDK or a parser SDK."""
import argparse
import json
import pathlib
import re
import tomllib
import xml.etree.ElementTree as ET

ROOT = pathlib.Path(__file__).resolve().parents[1]


def scrub(source):
    # Java/Rust policy checks examine code, not examples in comments/string literals.
    return re.sub(r'"""[\s\S]*?"""|"(?:\\.|[^"\\])*"|//[^\n]*|/\*[\s\S]*?\*/', ' ', source)


def production(source, *, keep_strings=False):
    # Blank only the test module itself. Production code placed after it must still be checked.
    tokens = re.compile(r'"""[\s\S]*?"""|"(?:\\.|[^"\\])*"|//[^\n]*|/\*[\s\S]*?\*/')
    masked = tokens.sub(lambda match: ' '*len(match.group()), source)
    output = list(masked)
    if keep_strings:
        for token in tokens.finditer(source):
            if token.group().startswith('"'):
                output[token.start():token.end()] = token.group()
    pattern = r'#\[\s*cfg\s*\(\s*test\s*\)\s*\]\s*(?:#\[[^\]]*\]\s*)*(?:pub(?:\([^)]*\))?\s+)?mod\s+\w+\s*([;{])'
    for match in re.finditer(pattern, masked):
        end = match.end()
        if match.group(1) == '{':
            depth = 1
            while end < len(masked) and depth:
                depth += (masked[end] == '{') - (masked[end] == '}')
                end += 1
        output[match.start():end] = ' '*(end-match.start())
    return ''.join(output)


def dependency_path(graph, start, forbidden):
    pending = [(start, [start])]
    seen = set()
    while pending:
        name, path = pending.pop()
        if name in seen:
            continue
        seen.add(name)
        if name != start and name in forbidden:
            return path
        pending.extend((child, path+[child]) for child in sorted(graph.get(name, ()), reverse=True))
    return None


def workspace_manifests(root):
    workspace = tomllib.loads((root/'Cargo.toml').read_text())['workspace']
    manifests = set()
    for pattern in workspace['members']:
        for member in root.glob(pattern):
            manifests.add(member/'Cargo.toml')
    manifests |= {root/'lang-python-adaptor/Cargo.toml', root/'lang-python-adaptor/worker/Cargo.toml'}
    return manifests


def dependency_graph(root):
    workspace = tomllib.loads((root/'Cargo.toml').read_text())['workspace']
    manifests = workspace_manifests(root)
    data = {p: tomllib.loads(p.read_text()) for p in sorted(manifests)}
    graph = {}
    def sections(value):
        for key, item in value.items():
            if key in ('dependencies', 'dev-dependencies', 'build-dependencies'):
                yield item
            elif key == 'target':
                for target in item.values():
                    yield from sections(target)
    for path, value in data.items():
        if 'package' not in value:
            continue
        dependencies = set()
        for section in sections(value):
            for name, settings in section.items():
                if isinstance(settings, dict) and settings.get('workspace'):
                    settings = workspace.get('dependencies', {}).get(name, {})
                actual = settings.get('package', name) if isinstance(settings, dict) else name
                dependencies.add(actual)
        graph[value['package']['name']] = dependencies
    return graph, len(manifests)


def runtime_boundaries(path, source, code):
    """Keep task policy behind the service APIs even after moving a module."""
    failures = []
    path = pathlib.Path(path).as_posix()
    app = 'crates/application/src/'
    storage = 'crates/storage/src/'
    if path.startswith(app):
        name = path[len(app):]
        module = name.split('/')[0].removesuffix('.rs')
        if module in {'indexing', 'compare', 'task_execution', 'index_plan'} and re.search(
                r'\b(?:worker_budget|worker_capacity|WorkerCapacity|Semaphore|OwnedSemaphorePermit|'
                r'max_worker_processes|max_task_rss_bytes|check_budget)\b|\b(?:workers|capacity)\s*\.\s*reserve\b', code):
            failures.append('resource admission and RSS accounting belong to worker sessions')
        if module == 'maintenance' and re.search(r'\b(?:TaskService|Engine)\b', code):
            failures.append('maintenance receives only the pending-task reconciler')
        fields = re.search(r'\bstruct\s+WorkerService\s*\{([^}]*)\}', code)
        if fields and re.search(r'\b(?:Budget|WorkerSession|OwnedSemaphorePermit|reservation|isolated)\b', fields[1]):
            failures.append('the daemon worker factory cannot hold per-session state')
        if name.startswith('task_runner/terminal'):
            for function in re.split(r'\bfn\s+', code)[1:]:
                if not function.startswith('prepare_terminal(') and re.search(r'\bErrorCode\s*::\s*RecoveryPending\b', function):
                    failures.append('only terminal preparation decides whether publication is pending')
    if path.startswith(storage):
        fields = re.search(r'\bstruct\s+Store\s*\{([^}]*)\}', code)
        if fields and re.search(r'\b(?:repair_project|repair_blobs|BlobInstallPolicy|BlobInstaller)\b', fields[1]):
            failures.append('archive repair authority must be local to the installation')
    if (path.startswith(app+'query_service') or
            any(path.startswith(storage+module) for module in ('live', 'blobs', 'graph_recovery'))):
        if re.search(r'\b(?:storage\s+recover\s+--apply|index\s+build\s+--full)\b',
                     production(source, keep_strings=True)):
            failures.append('recovery commands belong in application presentation')
    return failures


def config_violations(path, source):
    if re.search(r'\b(?:TaskInput|OperationArgs)\b', production(source)):
        return ['configuration consumes capture options, independent of task and query arguments']
    return []


INPUT_MODULES = {'java': 'java', 'rust_inputs': 'rust', 'python_inputs': 'python',
                 'typescript_inputs': 'typescript', 'go_inputs': 'go'}


def rust_violations(path, source):
    code = scrub(production(source))
    failures = runtime_boundaries(path, source, code)
    if str(path).startswith('crates/query/src/java_dispatch') and re.search(
            r"\.r?split_once\(\s*'#'\s*\)", code):
        failures.append('dispatch must follow the declaring owner, never split a symbol ID')
    filename = pathlib.Path(path).name
    factory = pathlib.Path(path).as_posix() == 'crates/application/src/worker_service.rs'
    owner = pathlib.Path(path).as_posix() == 'crates/application/src/analysis_unit.rs'
    application = pathlib.Path(path).as_posix().startswith('crates/application/src/')
    service = pathlib.Path(path).relative_to('crates/application/src') if application else None
    if service and service.parts[0] == 'task_runner' and re.search(r'\bfn\s+(?:query_store|comparison_store)\b', code):
        failures.append('the composition root supplies read capabilities directly')
    if service and service.parts[0].split('.')[0] in {
            'reports', 'operation_router', 'maintenance', 'paging', 'compare', 'query_service',
            'query_batch', 'task_runner', 'foreground_query'} and re.search(r'\bStore\b', code):
        failures.append('application services must request a repository capability')
    if application and re.search(r'(?:::|\.)\s*stage_graph_records_with_context\b', code):
        failures.append('production index delivery must preserve host-assigned record provenance')
    if application and pathlib.Path(path).as_posix() != 'crates/application/src/worker.rs' and re.search(r'\bOrigin\s*::\s*(?:Fixture|Unit)\b', code):
        failures.append('unit and fixture record origins come from the verified worker owner')
    if not factory and re.search(r'(?:::|\.)\s*(?:start_language|rediscover)\b', code):
        failures.append('worker launch and rediscovery belong in the unit factory')
    if not owner and re.search(r'(?:::|\.)\s*launch\b', code):
        failures.append('the running unit must own factory launches')
    if pathlib.Path(path).as_posix() != 'crates/application/src/engine.rs' and re.search(r'\bimpl\s+Engine\s*\{', code):
        failures.append('service implementation cannot depend on Engine')
    if application and re.search(r'\b(?:ExecutionPolicy|index_rust|index_python|index_prepared|JavaAttempt|RustAttempt)\b', code):
        failures.append('language combinations cannot select a separate index executor')
    path = pathlib.Path(path).as_posix()
    index_sources = {'crates/application/src/indexing.rs', 'crates/application/src/rust_inputs.rs'}
    if path in index_sources or path.startswith('crates/application/src/indexing/'):
        if re.search(r'\bIndexCheckpoint\b', code):
            failures.append('index checkpoint I/O belongs in the storage adapter')
        if re.search(r'\b(?:Engine|Store|TaskRepository|TaskReader|TaskCompletion|TaskRegistration|TaskRecovery|TaskFinalizer)\b|\.\s*jobs\b', code):
            failures.append('index receives task context and index ports, not the global runtime/store')
    if filename in ('paging.rs', 'reports.rs', 'worker_service.rs', 'query_service.rs', 'query_batch.rs', 'index_refresh.rs'):
        if re.search(r'\bEngine\b|\.\s*jobs\b', code):
            failures.append('service cannot access the Engine or global jobs')
    if re.search(r'Target\s*=\s*Engine\b', code):
        failures.append('Deref to Engine bypasses ownership')
    if filename in ('lib.rs', 'engine.rs'):
        match = re.search(r'pub\s+struct\s+Engine\s*\{([^}]+)\}', code)
        if match and re.search(r'\b(?:Store|Mutex|BTreeMap|HashMap|Semaphore|AtomicBool|TaskRepository|ResourceBudget)\b', match[1]):
            failures.append('Engine must assemble services, not own runtime state')
    if filename == 'task_runner.rs' or '/task_runner/' in path:
        context = re.search(r'struct\s+TaskContext\s*\{([^}]+)\}', code)
        if context and re.search(r'\b(?:TaskRepository|TaskReader|TaskCompletion|TaskRegistration|TaskRecovery|TaskFinalizer|TaskService)\b', context[1]):
            failures.append('TaskContext depends on the progress event writer')
        if path.endswith('/task_runner/recovery.rs') and re.search(
                r'\b(?:TaskService|TaskReader|TaskRegistration|TaskRepository|TaskCompletion|TaskEventWriter|Store|Job)\b', code):
            failures.append('recovery receives only TaskRecovery')
    if filename == 'ports.rs':
        match = re.search(r'trait\s+IndexBaselineReader\b[^\{]*\{([^}]+)\}', code)
        if match and 'rust_' in match[1]:
            failures.append('Rust baseline is a separate capability')
    module = (service.parts[0] if service else filename).removesuffix('.rs')
    language = INPUT_MODULES.get(module)
    if language:
        if language != 'java' and re.search(r'\bWorker\s*::\s*start\s*\(', code):
            failures.append(f'{language} input unit cannot start the Java worker')
        for foreign, other in INPUT_MODULES.items():
            if language == other:
                continue
            if re.search(rf'\b{foreign}\s*::|\bprepare_{other}_(?:unit|inputs)\s*\('
                         rf'|\bWorker\s*::\s*start_{other}\s*\(', code):
                failures.append(f'{language} input unit cannot orchestrate {other}')
    return failures


def java_violations(path, source):
    code = scrub(source)
    failures = []
    if pathlib.Path(path).stem in {'ModeledInference', 'ModeledCandidates', 'ModeledSelection'}:
        if re.search(r'\bJavaModeledCallRecovery\s+\w+', code):
            failures.append('modeled-call components must receive state and narrow callbacks')
    if '/analysis-core/src/main/java/' in '/'+str(path):
        if re.search(r'\b(?:com\.sun\.(?:tools\.javac|source)|jdk\.internal|javax\.lang\.model|javax\.tools)\.', code):
            failures.append('compiler types belong only in the versioned javac worker source set')
        if re.search(r'\bcom\.anatomist\.framework\.lombok\.', code):
            failures.append('core cannot depend on a framework implementation')
    if '/src/main/java/' in '/'+str(path) and re.search(r'\bcom\.github\.javaparser\.', code):
        failures.append('Java backend is javac only')
    if '/src/main/java/' in '/'+str(path) and re.search(r'\.overlays\s*\(\s*\)', code):
        failures.append('production overlays must receive the existing analysis account')
    if pathlib.Path(path).name == 'JavaModelExtension.java':
        required = r'\bJavaAnalysisContext\s+augment\s*\(\s*[\w.]+\s+\w+\s*,\s*[\w.]+\s+\w+\s*,\s*(?:\w+\.)*AnalysisContext\s+\w+\s*\)\s*;'
        if not re.search(required, code):
            failures.append('model extension must implement the budget callback; no default legacy adapter')
    if pathlib.Path(path).name == 'JavaModelExtensions.java':
        if not re.search(r'this\.resources\s*=\s*Objects\.requireNonNull\(\s*resources\b', code):
            failures.append('production extension account must be non-null')
    return failures


def maven_dependencies(path):
    pom = ET.parse(path).getroot()
    ns = {'p':'http://maven.apache.org/POM/4.0.0'}
    return {item.findtext('p:artifactId', namespaces=ns) for item in pom.findall('./p:dependencies/p:dependency', ns)}


def dependency_violations(graph):
    failures = []
    compilers = {name for names in graph.values() for name in names
                 if name.startswith(('ra_ap_', 'ra-ap-', 'pyrefly'))}
    compilers |= {'codeana-java-worker', 'codeana-rust-worker', 'codeana-python-worker',
                  'codeana-go-worker', 'codeana-typescript-worker', 'codeana-rust-adaptor', 'codeana-python-adaptor',
                  'jni', 'jni-sys'}
    constraints = {
        'codeana-query': {'codeana-storage', 'codeana-application', 'rusqlite', 'sqlx', 'diesel'} | compilers,
        'codeana-java-worker': {'codeana-storage', 'codeana-rust-adaptor', 'codeana-python-adaptor', 'jni', 'jni-sys'},
        'codeana-model': {'codeana-storage', 'codeana-application', 'codeana-query', 'codeana-contracts', 'codeana-graph-io', 'codeana-worker-runtime'} | compilers,
        'codeana-contracts': {'codeana-storage', 'codeana-application', 'codeana-query', 'codeana-graph-io', 'codeana-worker-runtime', 'rusqlite', 'sqlx', 'diesel', 'libloading'} | compilers,
        'codeana-graph-io': {'codeana-storage', 'codeana-application', 'codeana-worker-runtime', 'rusqlite', 'sqlx', 'diesel', 'libloading'} | compilers,
        'codeana-config': {'codeana-storage', 'codeana-application', 'codeana-contracts', 'codeana-graph-io', 'codeana-worker-runtime'} | compilers,
        'codeana-application': compilers | {'libloading'},
        'codeana-storage': {'codeana-worker-runtime'} | compilers,
        'codeana-rust-worker': {'codeana-java-worker', 'codeana-python-adaptor'},
        'codeana-python-worker': {'codeana-java-worker', 'codeana-rust-adaptor'},
    }
    constraints['codeana-input-io'] = {'codeana-model', 'codeana-contracts', 'codeana-config', 'codeana-storage', 'codeana-application', 'codeana-query', 'codeana-graph-io', 'codeana-worker-runtime', 'libloading'} | compilers
    constraints['codeana-syntax'] = set(graph) - {'codeana-syntax'}
    grammars = {name for dependencies in graph.values() for name in dependencies
                if name.startswith(('tree-sitter', 'tree_sitter'))}
    for name, dependencies in graph.items():
        if dependencies & grammars:
            failures.append(f'{name}: tree-sitter dependencies are forbidden')
    if 'codeana-worker-runtime' in graph:
        constraints['codeana-worker-runtime'] = {'codeana-application', 'codeana-storage', 'libloading'} | compilers
    for missing in sorted(constraints.keys()-graph.keys()):
        failures.append('Missing boundary package: '+missing)
    for start, forbidden in constraints.items():
        path = dependency_path(graph, start, forbidden)
        if path:
            failures.append('Cargo dependency boundary: '+' -> '.join(path))
    return failures


def style_violations(path, code):
    failures = []
    if re.search(r'\bPoisonError\s*::\s*into_inner\b|\bunwrap_or_else\s*\(\s*\|(\w+)\|\s*\1\s*\.\s*into_inner\s*\(', code):
        failures.append('do not reuse state from a poisoned lock')
    if re.search(r'\bcatch_unwind\b', code):
        callback = r'unsafe\s+extern\s+fn\s+progress\s*\([^{}]*\)\s*[^{}]*\{[^;]+;\s*std::panic::catch_unwind\b'
        if (str(path) != 'crates/storage/src/index_db.rs'
                or not re.search(callback, code) or code.count('catch_unwind') != 1):
            failures.append('panic recovery is reserved for the SQLite progress callback')
    return failures


def shared_rust_violations(package, source):
    code = scrub(production(source))
    failures = []
    if package in {'codeana-application', 'codeana-contracts', 'codeana-graph-io', 'codeana-worker-runtime', 'codeana-config', 'codeana-model', 'codeana-storage', 'codeana-query'}:
        if re.search(r'\b(?:ra_ap_\w*|pyrefly\w*|codeana_(?:rust|python)_adaptor|codeana_(?:java|rust|python|typescript|go)_worker)\b', code):
            failures.append('compiler implementation belongs in its independent worker')
    if package == 'codeana-contracts' and re.search(r'\b(?:mpsc|Semaphore|Condvar)\b', code):
        failures.append('contracts cannot own runtime queues')
    if package == 'codeana-contracts' and re.search(r'\b(?:FrameReader|AsyncRead|AsyncWrite|EngineRequest|EngineContext|EngineSource|EngineResource|EngineAnalysisReceipt)\b', code):
        failures.append('contracts cannot own IPC progress or Java engine JSON DTOs')
    if package == 'codeana-graph-io':
        if re.search(r'\b(?:JavaConfig|RustConfig|PythonConfig|TypeScriptConfig|JavaContext|EngineRequest)\b|\bcodeana_contracts\s*::\s*(?:java|engine_request)\b', code):
            failures.append('graph IO cannot interpret backend envelopes or configurations')
        if re.search(r'\b(?:Command|Child|UnixStream|TcpStream|Library|dlopen|dlsym|dlclose|LoadLibrary|fork|execve|posix_spawn|waitpid|waitid|kill)\b', code):
            failures.append('graph IO cannot launch processes, own IPC or load SDKs')
    return failures


def storage_rust_violations(path, source):
    # Catalog/active readers, query spools and text search have separate
    # admission. Every other production SQL opener must use the task scope.
    path = pathlib.Path(path).as_posix()
    allowed = {'crates/storage/src/'+name for name in
               ('lib.rs', 'live.rs', 'pages.rs', 'text_search.rs', 'index_db.rs')}
    code = scrub(production(source))
    failures = runtime_boundaries(path, source, code)
    if str(path).startswith('crates/query/src/java_dispatch') and re.search(
            r"\.r?split_once\(\s*'#'\s*\)", code):
        failures.append('dispatch must follow the declaring owner, never split a symbol ID')
    if path in allowed or path.endswith('_tests.rs'):
        return failures
    aliases = ['Connection']
    aliases += re.findall(r'use\s+rusqlite\s*::[^;]*?\bConnection\s+as\s+(\w+)', code)
    aliases += re.findall(r'type\s+(\w+)\s*=\s*(?:rusqlite\s*::\s*)?Connection\b', code)
    if any(re.search(r'\b'+re.escape(alias)+r'\s*::\s*open(?:_\w+)?\b', code) for alias in aliases):
        failures.append('candidate SQL files must use the task-owned cancellation scope')
    return failures


SOURCE_RULES = {
    'codeana-application': rust_violations,
    'codeana-storage': storage_rust_violations,
    'codeana-config': config_violations,
}


def check_rust_sources(root, graph):
    failures = []
    # Every production source subtree is scanned; file moves and nested modules cannot evade policy.
    manifests = workspace_manifests(root)
    for manifest in manifests:
        if not manifest.is_file():
            continue
        package = tomllib.loads(manifest.read_text()).get('package', {}).get('name')
        if package not in graph:
            continue
        for path in sorted((manifest.parent/'src').rglob('*.rs')):
            source = path.read_text()
            messages = shared_rust_violations(package, source)
            messages += style_violations(path.relative_to(root), production(source))
            if rule := SOURCE_RULES.get(package):
                messages += rule(path.relative_to(root), source)
            failures.extend(f'{path.relative_to(root)}: {message}' for message in messages)
    return failures


def check(root):
    graph, manifest_count = dependency_graph(root)
    failures = dependency_violations(graph) + check_rust_sources(root, graph)
    for lock in (root/'Cargo.lock', root/'lang-python-adaptor/Cargo.lock'):
        for package in tomllib.loads(lock.read_text())['package']:
            if package['name'].startswith(('tree-sitter', 'tree_sitter')):
                failures.append(f"{lock.relative_to(root)}: forbidden dependency {package['name']}")
    java_files = list((root/'lang-java-adaptor').glob('*/src/main/java/**/*.java'))
    for path in sorted(java_files):
        failures.extend(f'{path.relative_to(root)}: {message}' for message in java_violations(path.relative_to(root), path.read_text()))
    java = root/'lang-java-adaptor'
    if (java/'analysis-core/src/main/java/com/anatomist/framework/lombok').exists() or (java/'analysis-core/src/main/resources/lombok').exists():
        failures.append('Lombok implementation/resources must be outside core')
    if not (java/'framework-lombok/src/main/resources/lombok/annotation-copy-candidates.txt').is_file():
        failures.append('Lombok resource is part of its module')
    for pom in java.glob('*/pom.xml'):
        if any('javaparser' in name.lower() or 'symbolsolver' in name.lower() for name in maven_dependencies(pom)):
            failures.append(f'Java backend is javac only: {pom.relative_to(root)}')
    pom = ET.parse(java/'analysis-core/pom.xml').getroot()
    workers=[node for node in pom.iter() if node.tag.split('}')[-1]=='javac' and node.get('srcdir','').endswith('/src/worker/java')]
    releases = ('8', '17', '25')
    for release in releases:
        property_name = f'java{release}.home'
        selected = [node for node in workers if node.get('source') == release and node.get('target') == release
                    and '${' + property_name + '}/bin/javac' == node.get('executable')]
        if len(selected) != 1:
            failures.append(f'Compiler worker must be separately compiled by Java {release}')
    if len(workers) != len(releases):
        failures.append('Exactly three versioned compiler workers are required')
    dependencies = {name:maven_dependencies(java/name/'pom.xml') for name in ['analysis-core','framework-lombok','framework-spring','framework-sofa','java-bridge']}
    for name in ['framework-lombok','framework-spring','framework-sofa']:
        if 'analysis-core' not in dependencies[name] or 'java-bridge' in dependencies[name]:
            failures.append(f'Maven dependency direction: {name} -> core')
    if 'framework-spring' not in dependencies['framework-sofa']:
        failures.append('SOFA keeps its real Spring dependency')
    if not {'framework-lombok','framework-spring','framework-sofa'} <= dependencies['java-bridge']:
        failures.append('Java bridge must compose the three framework modules')
    if dependencies['analysis-core'] & {'framework-lombok','framework-spring','framework-sofa','java-bridge'}:
        failures.append('core cannot depend on framework/assembly modules')
    return dict(status='failed' if failures else 'passed', manifests=manifest_count, java_files=len(java_files), violations=failures)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--root', type=pathlib.Path, default=ROOT)
    parser.add_argument('--evidence', type=pathlib.Path)
    args = parser.parse_args()
    result = check(args.root.resolve())
    if args.evidence:
        args.evidence.parent.mkdir(parents=True, exist_ok=True)
        args.evidence.write_text(json.dumps(result, indent=2)+'\n')
    print(json.dumps(result, ensure_ascii=False))
    return 0 if result['status']=='passed' else 1


if __name__ == '__main__':
    raise SystemExit(main())
