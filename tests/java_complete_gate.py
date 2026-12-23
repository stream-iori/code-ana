"""Seal current repository fixtures for the Native build. No external projects or historical receipts."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import sys
import unittest

from acceptance_support import atomic_json, identities, iter_tests, run_with_receipt, sha256, summarize
from java_jvm_gate import source_cases, source_paths
from java_product_runtime import ROOT

# A group is a reproducible projection of the complete test run. Each selector must match.
GROUPS = {
    'models': ('components', ['.JavacSemanticModelIT#', '.JavacDeclarationInventoryIT#']),
    'semantics': ('components', ['.JavaBindingEvidenceIT#', '.JavaCallEvidenceIT#', '.JavacSignaturePlanIT#']),
    'classification': ('components', ['.ProcessFailureEvidenceTest#', '.ProcessRunnerTest#']),
    'publication': ('product', ['.test_graph_full_delta_delete_and_rebuild_in_place',
                                '.test_maven_fallback_transitions_preserve_source_and_strict_head']),
    'queries': ('product', ['.test_search_calls_source_and_external_resolution']),
    'representative': ('product', ['.test_javac_constants_and_invocation_evidence',
                                   '.test_xml_resource_identity_and_incremental_equivalence']),
    'query_matrix': ('product', ['comment_search_e2e.', 'comment_ownership_e2e.']),
    'lifecycle': ('product', ['comment_lifecycle_e2e.', '.test_worker_cancel_crash_and_restart_preserves_graph']),
}


def require(ok, detail):
    if not ok:
        raise ValueError(detail)


def seal(root, directory=None):
    project = ROOT/'lang-java-adaptor'
    bundle = project/'target/jvm'
    os.environ.update(CODEANA_JAVA_BACKEND='jvm', CODEANA_TEST_BIN=str(ROOT/'target/debug'),
                      CODEANA_TEST_JAVA_BUNDLE=str(bundle))
    directory = directory.resolve() if directory else root/'seal'
    directory.mkdir()
    receipts = {}
    inputs = identities([*source_paths(), Path(__file__).resolve(), ROOT/'scripts/check-java-jvm-acceptance.py',
                         ROOT/'scripts/check-java-package.py', ROOT/'scripts/check-java-migration.py',
                         ROOT/'scripts/build-lang-java-adaptor.sh', ROOT/'scripts/build-java-maven.sh',
                         ROOT/'scripts/java-adaptor-manifest.py', ROOT/'crates/model/src/lib.rs',
                         ROOT/'proto/codeana/v1/worker.proto', ROOT/'scripts/sdk_manifest.py'])
    reports = {}
    for group, name in [('components','components'), ('product','graph')]:
        folder = root/name
        path = folder/'receipt.json'
        expected = folder/'expected-cases.json'
        doc = json.loads(path.read_text())
        ids = json.loads(expected.read_text())
        require(doc['backend']=='jvm' and doc['status']=='passed'
                and summarize(ids,doc['cases'],{},{})['status']=='passed'
                and not doc['artifact_drift'], group)
        if group=='components':
            require(sorted(source_cases())==sorted(ids) and doc['execution']['exit_code']==0, 'COMPONENT_INVENTORY')
            require(doc['artifacts']==json.loads((bundle/'manifest.json').read_text()), 'JVM_BUILD_CHANGED')
            inputs.update(doc['sources'])
        else:
            require(doc['complete_group_gate'] and doc['complete_group_suite'] and doc['group']=='graph'
                    and doc['total_group_cases']==len(ids), 'JVM_COMPLETE_PRODUCT_REQUIRED')
            inputs.update(doc['sources_and_artifacts'])
        inputs.update(identities([expected,path]))
        reports[group] = doc
        receipts[group] = str(path)

    def add(group, **data):
        path = directory/(group+'.json')
        atomic_json(path, dict(status='passed', backend='jvm', group=group, **data))
        receipts[group]=str(path)
        inputs[str(path)]=sha256(path)

    for group,(source,patterns) in GROUPS.items():
        cases = reports[source]['cases']
        require(all(any(p in case['id'] for case in cases) for p in patterns), 'MISSING_'+group)
        selected = [c for c in cases if any(p in c['id'] for p in patterns)]
        add(group, source=source, cases=selected, expected_count=len(selected), executed_count=len(selected))

    runtime = root/'graph/runtime/target/lib/java/jvm'
    sdk = reports['components']['artifacts']
    files = [*sdk['files'],'manifest.json']
    for name in files:
        paths = [p/name for p in (bundle, runtime, ROOT/'target/lib/java/jvm')]
        expected = sha256(bundle/name) if name=='manifest.json' else sdk['files'][name]
        require(all(sha256(p)==expected for p in paths), 'JVM_RUNTIME_DRIFT '+name)
        inputs.update(identities(paths))
    add('runtime_equivalence', files=files, production_entries_identical=True)
    for group, command in [('model_producer',['scripts/check-java-package.py','jvm']),
                           ('audit',['scripts/check-java-migration.py'])]:
        result = json.loads(subprocess.check_output([sys.executable,*command], cwd=ROOT))
        if group=='model_producer':
            require(result['status']=='passed' and result['sha256']==sdk['files']['runner.jar'], 'MODEL_PRODUCER')
        else:
            require(result['files']>0,'EMPTY_SOURCE_AUDIT')
        add(group, result=result)

    for group,selector in [('probe','java_jvm_bootstrap_tests'),
                            ('history','branch_compare_e2e.JavaCompare')]:
        suite = unittest.defaultTestLoader.loadTestsFromName(selector)
        ids=[t.id() for t in iter_tests(suite)]
        with (directory/(group+'.log')).open('w') as stream:
            result=run_with_receipt(suite, stream=stream, progress_path=directory/(group+'.progress.json'))
        report=summarize(ids,result.cases,{},{})
        require(report['status']=='passed', group)
        add(group,cases=result.cases,expected_count=len(ids),executed_count=len(result.cases))

    require(identities(inputs)==inputs, 'JVM_INPUT_DRIFT')
    path = directory/'receipt.json'
    atomic_json(path,dict(kind='complete_jvm_migration_acceptance', status='passed',
                jvm_migration_accepted=True, native_accepted=False, performance_accepted=False,
                scope='repository_fixtures', unexplained_failures=[], receipts=receipts, inputs=inputs))
    subprocess.run([sys.executable,ROOT/'scripts/check-java-jvm-acceptance.py','--receipt',path],check=True)
    print(path)


if __name__=='__main__':
    parser=argparse.ArgumentParser()
    parser.add_argument('--evidence',type=Path,required=True)
    parser.add_argument('--output',type=Path,help='New seal directory for an independent retry')
    args=parser.parse_args()
    seal(args.evidence.resolve(),args.output)
