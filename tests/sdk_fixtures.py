"""Valid current SDK metadata for installation and codec boundary fixtures."""
import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'scripts'))
from sdk_manifest import JAVA_COMPILER_BRIDGES, JAVA_TARGETS


def versions():
    """Fields returned by the Java worker runtime probe."""
    return {name:value for name,value in manifest_versions().items() if name != "graph_schema"}


def manifest_versions():
    text = (ROOT / 'crates/model/src/lib.rs').read_text()
    read = lambda name: int(re.search(r'pub const '+name+r': u32 = (\d+)', text)[1])
    return dict(worker_protocol=read('WORKER_PROTOCOL_VERSION'), graph_model_version=read('GRAPH_MODEL_VERSION'),
                analysis_request=read('JAVA_ANALYSIS_VERSION'),graph_schema=read('GRAPH_SCHEMA_VERSION'))


def java_sdk(files, runtime, adapter='fixture', gc='G1'):
    current = manifest_versions()
    return dict(version=6, worker_protocol=current['worker_protocol'], graph_model_version=current['graph_model_version'],
                graph_schema=current['graph_schema'], graph_encoding='GRA1-protobuf-row-v1', adapter=adapter,
                os='Darwin', arch='arm64', files=files,
                backend=dict(kind='java', analysis_request=current['analysis_request'],
                    compiler_batch_protocol=4, java_model='javac-model-v52', target_java=list(JAVA_TARGETS),
                    compiler_bridges=JAVA_COMPILER_BRIDGES,
                    runtime=dict(kind='native', abi=4, gc=gc, build_mode='fixture') if runtime == 'native' else dict(kind='jvm')))
