#!/usr/bin/env python3
"""Require the sealed complete JVM gate before building the migrated native core."""
import argparse
import hashlib
import json
import os
import pathlib

REQUIRED = {'components', 'probe', 'product', 'models', 'model_producer',
            'runtime_equivalence', 'publication', 'semantics', 'classification',
            'audit', 'queries', 'representative', 'query_matrix', 'lifecycle', 'history'}


def sha(path):
    digest = hashlib.sha256()
    with pathlib.Path(path).open('rb') as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b''):
            digest.update(chunk)
    return digest.hexdigest()


def check(receipt, root):
    gate = json.loads(receipt.read_text())
    if (gate.get('kind') != 'complete_jvm_migration_acceptance'
            or gate.get('jvm_migration_accepted') is not True
            or gate.get('status') != 'passed' or gate.get('unexplained_failures') != []
            or not gate.get('inputs') or set(gate.get('receipts', {})) != REQUIRED):
        raise ValueError('COMPLETE_JVM_GATE_REQUIRED_BEFORE_NATIVE')
    for filename, expected in gate['inputs'].items():
        if sha(filename) != expected:
            raise ValueError('JVM_ACCEPTANCE_PROOF_DRIFT: ' + filename)
    components = json.loads(pathlib.Path(gate['receipts']['components']).read_text())
    accepted = {name.split('/lang-java-adaptor/', 1)[1]: checksum
                for name, checksum in components['sources'].items() if '/lang-java-adaptor/' in name}
    modules = ('analysis-core', 'framework-lombok', 'framework-spring', 'framework-sofa',
               'java-bridge','jvm-runner','native-bridge')
    prefixes = tuple(f'{module}/src/{kind}/' for module in modules
                     for kind in ('main','worker','maven-worker'))
    base = root/'lang-java-adaptor'
    found = set()
    for prefix in prefixes:
        for path in (base/prefix).rglob('*'):
            if not path.is_file():
                continue
            relative = str(path.relative_to(base))
            found.add(relative)
            if accepted.get(relative) != sha(path):
                raise ValueError('JVM_VERIFIED_PRODUCTION_SOURCE_REQUIRED: '+relative)
    count = len(found)
    if not found:
        raise ValueError('JVM_VERIFIED_PRODUCTION_SOURCE_MISSING')
    if found != {name for name in accepted if name.startswith(prefixes)}:
        raise ValueError('JVM_VERIFIED_PRODUCTION_SOURCE_SET_CHANGED')
    paths = {key:pathlib.Path(value).resolve() for key,value in gate['receipts'].items()}
    if len(set(paths.values())) != len(REQUIRED):
        raise ValueError('JVM_RECEIPT_REUSED')
    reports = {}
    for key,path in paths.items():
        if gate['inputs'].get(str(path)) != sha(path):
            raise ValueError('JVM_RECEIPT_NOT_BOUND: '+key)
        doc = reports[key] = json.loads(path.read_text())
        if (doc.get('status')!='passed' or doc.get('backend')!='jvm'
                or any(doc.get(k) for k in ('missing','unexpected','duplicate','expected_duplicate','artifact_drift'))):
            raise ValueError('JVM_UNVERIFIED_GROUP: '+key)
        if key not in ('components','product') and doc.get('group')!=key:
            raise ValueError('JVM_WRONG_GROUP: '+key)
        if key in ('model_producer','runtime_equivalence','audit'):
            continue
        cases=doc.get('cases',[])
        ids={case['id'] for case in cases}
        if (not ids or len(ids)!=len(cases) or doc.get('expected_count')!=len(ids)
                or doc.get('executed_count')!=len(ids) or any(c.get('status')!='passed' for c in cases)):
            raise ValueError('JVM_CASE_INVENTORY: '+key)
    if (reports['runtime_equivalence'].get('production_entries_identical') is not True
            or reports['model_producer'].get('result',{}).get('status')!='passed'
            or reports['audit'].get('result',{}).get('files',0)<=0
            or reports['product'].get('complete_group_gate') is not True):
        raise ValueError('JVM_REQUIRED_PROOF')
    for doc in reports.values():
        if 'source' in doc and any(c not in reports[doc['source']]['cases'] for c in doc['cases']):
            raise ValueError('JVM_GROUP_CASE_DRIFT')
    return count


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--receipt', type=pathlib.Path,
                        default=os.environ.get('CODEANA_JVM_ACCEPTANCE_RECEIPT'))
    parser.add_argument('--source-root', type=pathlib.Path,
                        default=pathlib.Path(__file__).resolve().parents[1])
    parser.add_argument('--seal-native',type=pathlib.Path)
    args = parser.parse_args()
    if args.receipt is None:
        parser.error('CODEANA_JVM_ACCEPTANCE_RECEIPT must identify the complete verified JVM gate')
    receipt = args.receipt.resolve()
    report = dict(jvm_gate_verified=True, verified_production_files=check(receipt, args.source_root.resolve()),
                  jvm_receipt_sha256=sha(receipt))
    if args.seal_native:
        manifest = args.seal_native.resolve()
        sdk = json.loads(manifest.read_text())
        if sdk['backend']['runtime'].get('build_mode') != 'verified-jvm':
            raise ValueError('JVM_NATIVE_BUILD_MODE')
        for name, digest in sdk['files'].items():
            if sha(manifest.parent.parent/name) != digest:
                raise ValueError('JVM_NATIVE_FILE_CHANGED: '+name)
        report['native_manifest_sha256'] = sha(manifest)
        manifest.with_name('jvm-acceptance.json').write_text(json.dumps(report,indent=2)+'\n')
    print(json.dumps(report))


if __name__ == '__main__':
    main()
