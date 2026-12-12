"""Replay complete CLI transcripts in read-only model sessions."""
import json
import statistics

from . import codex
from .support import save


def sessions(root, questions, *, require_each):
    # Validate both sides before spending any model quota.
    for side in ('base', 'head'):
        for case in questions:
            path = root/side/f'{case}.transcript'
            if not path.is_file():
                raise FileNotFoundError(f'Measure both builds before replay. Missing {path}')
    if (root/'codex-samples.json').exists():
        raise FileExistsError(f'Preserve previous model results in {root}')
    codex.preflight()
    samples = {}
    for case, (question, expected) in questions.items():
        samples[case] = []
        for i, model in enumerate(codex.SAMPLES):
            for label in (('base', 'head') if i % 2 == 0 else ('head', 'base')):
                path = root/f'codex-{case}-{i + 1}-{label}'
                transcript = (root/label/f'{case}.transcript').read_text()
                prompt = (f'{question}\nReply with one JSON object. Use only the complete CLI '
                          f'transcript below and do not run tools.\n\n{transcript}')
                path.with_suffix('.prompt').write_text(prompt)
                proc = codex.run(model, prompt, root, path)
                usage, answer, tool_calls = None, None, 0
                for line in proc.stdout.splitlines():
                    event = json.loads(line)
                    if event['type'] == 'turn.completed':
                        usage = event['usage']
                    if event['type'] == 'item.completed':
                        item = event['item']
                        if item['type'] == 'agent_message':
                            answer = codex.parse_answer(item.get('text', ''))
                        elif item['type'] != 'reasoning':
                            tool_calls += 1
                samples[case].append(dict(side=label, pair=i+1, model=model, effort=codex.EFFORT, usage=usage, code=proc.returncode,
                                          answer=answer, correct=answer == expected, tool_calls=tool_calls))
                save(root/'codex-samples.json', dict(samples=samples))
                print(f'{case} {i+1} {label} correct={answer == expected} usage={usage}', flush=True)
    summary = {}
    for case, rows in samples.items():
        assert all(row['correct'] and row['code'] == 0 and row['usage'] and row['tool_calls'] == 0
                   for row in rows), case
        for model in codex.MODELS:
            summary.setdefault(model, {})[case] = {
                label: statistics.median(row['usage']['input_tokens'] for row in rows
                                         if row['side'] == label and row['model'] == model)
                for label in ('base', 'head')}
    save(root/'codex-summary.json', summary)
    for cases in summary.values():
        if require_each:
            assert all(case['head'] < case['base'] for case in cases.values())
        else:
            assert sum(case['head'] for case in cases.values()) < sum(case['base'] for case in cases.values())
