#!/usr/bin/env python3
"""Package a JVM-only bundle; runtime never reads a native manifest."""
import hashlib
import json
import pathlib
import platform
import re
import shutil
import sys
from sdk_manifest import JAVA_COMPILER_BRIDGES, JAVA_TARGETS, JAVA_WORKER_JARS, VERSION, validate_manifest

project = pathlib.Path(sys.argv[1]).resolve()
output = project / 'target/jvm'
output.mkdir(parents=True, exist_ok=True)
shutil.copy2(project/'jvm-runner/target/jvm-runner-0.1.0.jar', output/'runner.jar')
embedded = project/'analysis-core/target/classes/META-INF/anatomist'
for release, name in JAVA_COMPILER_BRIDGES.items():
    shutil.copy2(embedded/JAVA_WORKER_JARS[int(release)], output/name)
adapter = project / 'java-bridge/src/main/java/dev/codeana/adapter/AnalysisSession.java'
protocol_source = (project.parent / 'crates/model/src/lib.rs').read_text()
protocol = int(re.search(r'WORKER_PROTOCOL_VERSION: u32 = (\d+)', protocol_source)[1])
graph_model=int(re.search(r'pub const GRAPH_MODEL_VERSION: u32 = (\d+)',protocol_source)[1])
analysis = int(re.search(r'JAVA_ANALYSIS_VERSION: u32 = (\d+)', protocol_source)[1])
manifest = dict(version=VERSION, worker_protocol=protocol, graph_model_version=graph_model,
                adapter=re.search(r'IDENTITY\s*=\s*"([^"]+)"', adapter.read_text())[1],
                graph_schema=int(re.search(r'pub const GRAPH_SCHEMA_VERSION: u32 = (\d+)', protocol_source)[1]), graph_encoding='GRA1-protobuf-row-v1',
                backend=dict(kind='java',analysis_request=analysis,compiler_batch_protocol=4,java_model='javac-model-v52',
                    target_java=list(JAVA_TARGETS), compiler_bridges=JAVA_COMPILER_BRIDGES, runtime=dict(kind='jvm')),
                os=platform.system(), arch={'aarch64':'arm64', 'AMD64':'x86_64'}.get(platform.machine(), platform.machine()),
                files={name: hashlib.sha256((output / name).read_bytes()).hexdigest()
                       for name in ['runner.jar', *JAVA_COMPILER_BRIDGES.values(), 'maven-input-worker.jar']})
validate_manifest(manifest)
(output / 'manifest.json').write_text(json.dumps(manifest, indent=2) + '\n')
print(json.dumps(manifest))
