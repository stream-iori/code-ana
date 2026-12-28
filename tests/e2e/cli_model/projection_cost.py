"""Compare captured fixture outputs, counting CLI inputs as well as stdout."""
import json
import shlex
import sys
from pathlib import Path

import tiktoken

LIMITS = {'search-code': {'text':1500, 'json':5000, 'full':12000},'resolve':{'text':350},
          'structure':{'text':700}, 'calls':{'text':300}, 'call-sites':{'json':1500}}


def score(base, head):
    assert tiktoken.__version__ == '0.12.0'
    enc = tiktoken.get_encoding('o200k_base')
    result = {}
    for label, root in [('base',base), ('head',head)]:
        receipt = json.loads((root/'receipt.json').read_bytes())
        stats = result[label] = dict(text=0, json=0, tokens=0, calls=0)
        for command in receipt['commands']:
            name = '-'.join(command[:2]) if command[0]=='search' else command[0]
            for mode in ['text','json']:
                raw = (root/f'{name}.{mode}').read_bytes()
                assert receipt['bytes'][name][mode]==len(raw)
                stats[mode]+=len(raw)
                if mode=='text':
                    args = shlex.join(['codeana-cli',*command,'--max-bytes','1048576'])
                    stats['tokens']+=len(enc.encode_ordinary(args+'\n'+raw.decode()))
                    stats['calls']+=1
            if label=='head':
                for mode, limit in LIMITS.get(name,{}).items():
                    assert receipt['bytes'][name][mode]<=limit, (name,mode)
        for name in receipt['bytes']:
            full = json.loads((root/f'{name}.full').read_bytes())
            compact = json.loads((root/f'{name}.json').read_bytes())
            assert full['status']==compact['status']
            a,b = (d['data']['records'] for d in (full,compact))
            assert len(a)==len(b)
            assert [r.get('id') for r in a]==[r.get('id') for r in b]
            assert not full['delivery']['cursor'] and not compact['delivery']['cursor']
    result['reductions']={k:1-result['head'][k]/result['base'][k] for k in ('text','json','tokens')}
    print(json.dumps(result,indent=2))
    for key,minimum in [('tokens',.3),('text',.5),('json',.35)]:
        assert result['reductions'][key]>=minimum, key


if __name__=='__main__':
    score(*map(Path,sys.argv[1:]))
