#!/usr/bin/env python3
"""Describe the migrated ABI bundle using version constants from the compiled source tree."""
import hashlib, json, os, pathlib, platform, re, sys, tempfile
from sdk_manifest import JAVA_COMPILER_BRIDGES, JAVA_TARGETS, VERSION, validate_manifest
root=pathlib.Path(sys.argv[1]).resolve()
project=root.parent
javac=project/'analysis-core/src/main/java/com/anatomist/core/javac'
model=re.search(r'MODEL_VERSION = "([^"]+)"', (javac/'JavacBackend.java').read_text())[1]
batch=int(re.search(r'VERSION = (\d+)',(javac/'JavacBatchProtocol.java').read_text())[1])
adapter=re.search(r'IDENTITY\s*=\s*"([^"]+)"',(project/'java-bridge/src/main/java/dev/codeana/adapter/AnalysisSession.java').read_text())[1]
worker=int(re.search(r'WORKER_PROTOCOL_VERSION: u32 = (\d+)',(project.parent/'crates/model/src/lib.rs').read_text())[1])
graph_model=int(re.search(r'pub const GRAPH_MODEL_VERSION: u32 = (\d+)',(project.parent/'crates/model/src/lib.rs').read_text())[1])
analysis=int(re.search(r'JAVA_ANALYSIS_VERSION: u32 = (\d+)',(project.parent/'crates/model/src/lib.rs').read_text())[1])
suffix='dylib' if sys.platform=='darwin' else 'so'
names = [f'native/libcodeana_java.{suffix}', *JAVA_COMPILER_BRIDGES.values(), 'maven-input-worker.jar']
manifest=dict(version=VERSION,worker_protocol=worker,graph_model_version=graph_model,
              adapter=adapter,graph_schema=int(re.search(r'pub const GRAPH_SCHEMA_VERSION: u32 = (\d+)', (project.parent/'crates/model/src/lib.rs').read_text())[1]),graph_encoding="GRA1-protobuf-row-v1",
              backend=dict(kind='java',analysis_request=analysis,compiler_batch_protocol=batch,java_model=model,
                  target_java=list(JAVA_TARGETS), compiler_bridges=JAVA_COMPILER_BRIDGES,
                  runtime=dict(kind='native',abi=4,gc=(os.environ.get('CODEANA_NATIVE_GC') or 'G1'),
                      build_mode=os.environ.get('CODEANA_NATIVE_BUILD_MODE','unspecified'))),
              os=platform.system(),arch={'aarch64':'arm64','AMD64':'x86_64'}.get(platform.machine(),platform.machine()),
              files={name:hashlib.sha256((root/name).read_bytes()).hexdigest() for name in names})
validate_manifest(manifest)
with tempfile.NamedTemporaryFile(mode='w',dir=root/'native',prefix='.manifest-',delete=False) as output:
    json.dump(manifest,output,indent=2)
    output.write('\n')
    output.flush()
    os.fsync(output.fileno())
    staged=pathlib.Path(output.name)
try:
    os.replace(staged,root/'native/manifest.json')
finally:
    staged.unlink(missing_ok=True)
