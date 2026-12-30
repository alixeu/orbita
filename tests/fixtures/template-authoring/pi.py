#!/usr/bin/env python3
"""Offline ordinary-chat peer using the RPC exchange from workflow_e2e/pi.py."""
import json
import os
from pathlib import Path
import sys


def send(kind, **fields):
    print(json.dumps(dict(type=kind, **fields)), flush=True)


assert '--offline' in sys.argv
context = json.loads(Path(os.environ['ORBITA_CONTEXT']).read_text())
assert context['agent_chat'] and not context.get('agent_workflow')
session = Path(sys.argv[sys.argv.index('--session') + 1])
if not session.exists() or not session.stat().st_size:
    session.write_text(json.dumps({'type': 'session', 'version': 3, 'id': session.stem,
                                   'cwd': str(Path.cwd())}) + '\n')
responses = {
    'get_state': {'model': {'provider': 'fixture', 'id': 'offline'},
                  'sessionId': session.stem, 'sessionFile': str(session)},
    'get_commands': {'commands': [{'name': 'orbita-protocol', 'source': 'extension'}]},
    'prompt': {'disposition': 'started'},
}
for line in sys.stdin:
    request = json.loads(line)
    command = request['type']
    send('response', id=request['id'], command=command, success=True, data=responses[command])
    if command != 'prompt':
        continue
    send('agent_start')
    prompt = request['message']
    previous = session.read_text().splitlines()
    if len(previous) == 1:
        assert '潮汐观察日志' in prompt
        draft = {'name': '潮汐观察日志', 'entry': 'observer', 'roles': {
            'observer': {'prompt': '整理观测数据，写出潮汐日志。',
                         'hooks': {'after_agent': [{'handler': 'agent:cartographer'}]}},
            'cartographer': {'prompt': '独立核验观测位置。'},
        }}
    else:
        assert 'tide_auditor' in prompt and 'agent:cartographer' in prompt
        draft = json.loads(json.loads(previous[-1])['message']['content'][0]['text'])
        roles = draft['roles']
        del roles['cartographer']
        roles['tide_auditor'] = {'prompt': '独立核验潮位和时间。'}
        roles['observer']['hooks']['after_agent'] = [{'handler': 'agent:tide_auditor'}]
    message = {'role': 'assistant', 'provider': 'fixture', 'model': 'offline', 'stopReason': 'stop',
               'content': [{'type': 'text', 'text': json.dumps(draft, ensure_ascii=False)}],
               'usage': {'input': 17, 'output': 3, 'totalTokens': 20}}
    with session.open('a') as stream:
        parent = json.loads(previous[-1])['id'] if len(previous) > 1 else None
        for offset, entry in enumerate([{'role': 'user', 'content': prompt}, message]):
            key = str(len(previous) + offset)
            print(json.dumps({'type': 'message', 'id': key, 'parentId': parent, 'message': entry}), file=stream)
            parent = key
    send('message_end', message=message)
    send('agent_end', messages=[message])
    send('agent_settled', aborted=False)
    break
