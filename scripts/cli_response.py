"""Decode the current CLI contract for automated tests and explicit exports."""
import json


def decode_response(stdout):
    receipt = json.loads(stdout)
    if receipt['version'] != 10:
        raise ValueError('unexpected CLI projection version')
    data = receipt['data']
    records = data.get('records')
    if records is None:
        records = [event['record'] for event in data['events'] if 'record' in event]
    terminal = {**receipt['status'], **receipt['context'],
                **(receipt['error'] or {'code': 'OK', 'message': ''}),
                'evidence': receipt['evidence'], 'cursor': receipt['delivery']['cursor']}
    return records, terminal
