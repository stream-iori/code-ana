"""One fixed model policy for CLI workflows and transcript replay."""
import json
import os
from pathlib import Path
import subprocess

TERRA = 'gpt-6.1-terra'
LUNA = 'gpt-6-luna'
MODELS = (TERRA, LUNA)
SAMPLES = (TERRA, TERRA, LUNA)
EFFORT = 'medium'


def parse_answer(text):
    """The final reply must be one object. Source strings can contain braces."""
    try:
        answer = json.loads(text)
    except json.JSONDecodeError:
        return None
    return answer if isinstance(answer, dict) else None


def preflight():
    home = Path(os.environ.get('CODEX_HOME', Path.home()/'.codex'))
    catalog = json.loads((home/'models_cache.json').read_text())['models']
    for model in MODELS:
        if not any(row['slug'] == model and any(level['effort'] == EFFORT
                   for level in row['supported_reasoning_levels']) for row in catalog):
            raise RuntimeError(f'Codex model unavailable: {model} {EFFORT}')
    subprocess.run(['codex', 'login', 'status'], check=True, capture_output=True)


def command(model, *, home=None):
    if model not in MODELS:
        raise ValueError(f'Unsupported verification model {model}')
    sandbox = (['--sandbox', 'read-only'] if home is None else
               ['--sandbox', 'workspace-write', '--add-dir', str(home),
                '-c', 'sandbox_workspace_write.network_access=true'])
    return ['codex', 'exec', '--json', '--ephemeral', '--ignore-user-config', '--ignore-rules',
            '--skip-git-repo-check', '--model', model, '-c', f'model_reasoning_effort="{EFFORT}"',
            *sandbox, '-']


def run(model, prompt, cwd, evidence, *, home=None):
    argv = command(model, home=home)
    evidence.with_suffix('.argv.json').write_text(json.dumps(argv, indent=2))
    try:
        proc = subprocess.run(argv, cwd=cwd, input=prompt, text=True, capture_output=True, timeout=180)
    except subprocess.TimeoutExpired as error:
        proc = subprocess.CompletedProcess(argv, 124, (error.stdout or b'').decode(errors='replace'),
                                           (error.stderr or b'').decode(errors='replace')+'TIMEOUT')
    evidence.with_suffix('.jsonl').write_text(proc.stdout)
    evidence.with_suffix('.stderr').write_text(proc.stderr)
    return proc
