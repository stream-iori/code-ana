"""Plan independent product stages once per runtime and link their sealed evidence."""
from collections import Counter
from pathlib import Path

from acceptance_support import atomic_json, sha256, summarize
from gate_shards import INVENTORY, PRODUCT_LANES, plan_for, read_json, require, verify_evidence


def check_inventory(group, tests):
    actual = Counter(test.id() for test in tests)
    required = {name for name, item in INVENTORY.items() if group in item['groups']}
    missing = required - actual.keys()
    extra = actual.keys() - required
    duplicates = {key for key in actual if actual[key] > 1}
    require(not (missing or extra or duplicates),
            f'{group} inventory mismatch: {missing=}, {extra=}, {duplicates=}')


def plan_stages(stages):
    """A fixture group is indivisible. A changed context always requires a fresh run."""
    owners, result = {}, {}
    for name, (cases, exclusive, context) in stages.items():
        groups = plan_for(cases, exclusive, lanes=PRODUCT_LANES)
        execute, reuse, repeat = [], {}, {}
        for ids, lane in groups:
            key = (tuple(ids), lane, context)
            if key in owners:
                reuse.update(dict.fromkeys(ids, owners[key]))
            else:
                for case in ids:
                    if any(case in old[0] for old in owners):
                        repeat[case] = 'different fixture group, isolation or execution context'
                owners[key] = name
                execute.extend(ids)
        expected = [case.id() for case in cases]
        require(len(expected) == len(set(expected)) and set(execute).isdisjoint(reuse)
                and set(expected) == set(execute) | set(reuse), f'inconsistent {name} case plan')
        result[name] = dict(expected=expected, execute=execute, reuse=reuse, repeat=repeat,
                            context=context, isolation={i: lane for ids, lane in groups for i in ids})
    return result


def freeze(directory, stages):
    plan = plan_stages(stages)
    path = directory/'product-plan.json'
    if path.exists():
        require(read_json(path) == plan, 'product case plan changed during resume')
    else:
        atomic_json(path, plan)
    return plan


def verify_stage(directory, stage, plan, physical, *, instrumented):
    """Use actual per-case outcomes and profile hashes from the originating shard."""
    sources, borrowed = {}, []
    for case_id, source in plan['reuse'].items():
        if source not in sources:
            path = directory/source/'receipt.json'
            receipt = read_json(path)
            require(receipt['status'] == 'passed' and receipt['context'] == plan['context'],
                    f'incompatible source receipt: {path}')
            sources[source] = (receipt, sha256(path))
        receipt, digest = sources[source]
        matches = [case for case in receipt['cases'] if case['id'] == case_id]
        require(len(matches) == 1 and matches[0]['status'] == 'passed',
                f'missing or duplicate source case: {case_id}')
        case = matches[0]
        shard = receipt['shards'][case['shard']]
        sealed = Path(case['log']).parent/'cases.json'
        require(shard['status'] == 'passed' and str(sealed) in shard['evidence'],
                f'unsealed case: {case_id}')
        verify_evidence(shard['evidence'])
        require(case in read_json(sealed)['cases'], f'case evidence changed: {case_id}')
        if instrumented:
            require(shard['profiles'] and shard['profiles'].items() <= shard['evidence'].items(),
                    f'missing coverage profiles: {case_id}')
        borrowed.append(dict(id=case_id, status=case['status'], origin=source,
                             receipt_sha256=digest, shard=case['shard']))
    logical = physical + borrowed
    result = summarize(plan['expected'], logical, {}, {})
    require(result['status'] == 'passed', f'incomplete {stage} evidence: {result}')
    return dict(context=plan['context'], references=borrowed, logical_count=len(logical),
                physical_count=len(physical), repeated=plan['repeat'])
