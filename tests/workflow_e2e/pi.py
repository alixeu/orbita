#!/usr/bin/env python3
"""Offline Pi RPC peer. The Rust library handles tools and scheduling."""
import json
import os
from pathlib import Path
import select
import socket
import sys


HOME = Path(__file__).parent


def send(kind, **fields):
    print(json.dumps(dict(type=kind, **fields)), flush=True)


def parameter(name):
    return sys.argv[sys.argv.index(name) + 1]


def log(**fields):
    with (HOME / 'prompts.jsonl').open('a') as stream:
        print(json.dumps(fields), file=stream)


def tool(name, **args):
    global sequence
    sequence += 1
    request_id = f'{name}-{len(previous)}-{sequence}'
    call = {'name': name, 'call_id': 'call-' + request_id, 'args': args}
    send('tool_execution_start', toolCallId=call['call_id'], toolName=name, args=args)
    send('extension_ui_request', method='input', title='orbita:workflow:' + context['token'],
         id=request_id, placeholder=json.dumps(call))
    # A decision parks the run. The caller closes this process and resumes later.
    response = sys.stdin.readline()
    if not response:
        sys.exit()
    reply = json.loads(response)
    assert reply['type'] == 'extension_ui_response' and reply['id'] == request_id
    result = json.loads(reply['value'])
    send('tool_execution_end', toolCallId=call['call_id'], toolName=name, isError=False,
         result={'details': {'workflow': dict(call, result=result)}})
    return result


def cancel_branch():
    # Local IPC only. Each worker holds its own socket open until the host kills
    # it or this parent releases it. Deadlines fail stalled tests, never signal success.
    with socket.socket(socket.AF_UNIX) as gate:
        gate.bind('chat.barrier')
        gate.listen(3)
        gate.settimeout(15)
        branch = tool('delegate_task', task='cancel-branch')['task_id']
        sibling = tool('delegate_task', task='keep-sibling')['task_id']
        peers, pids = {}, {}
        for _ in range(3):
            peer, _ = gate.accept()
            peer.settimeout(15)
            name, pid = peer.makefile('r').readline().split()
            peers[name], pids[name] = peer, int(pid)
        assert set(peers) == {'cancel-branch', 'cancel-leaf', 'keep-sibling'}
        assert len(set(pids.values())) == 3 and not select.select(list(peers.values()), [], [], 0)[0]
        tree = tool('task_status', task_id=branch)
        leaf, = tree['children']
        for task_id in [branch, leaf, sibling]:
            assert tool('task_status', task_id=task_id)['status'] == 'running'
        cancelled = tool('task_cancel', task_id=branch, reason='scope changed')
        assert set(cancelled['cancelled']) == {branch, leaf}
        # Neither worker voluntarily closes its socket. EOF proves both processes
        # exited while the unrelated worker was still waiting at the barrier.
        for name in ['cancel-branch', 'cancel-leaf']:
            with peers[name] as worker:
                assert worker.recv(1) == b''
        assert tool('task_status', task_id=sibling)['status'] == 'running'
        with peers['keep-sibling'] as worker:
            worker.sendall(b'!')
        log(overlap=pids, cancelled=cancelled['cancelled'], leaf=leaf)


def join_barrier(name):
    if name == 'cancel-branch':
        tool('delegate_task', task='cancel-leaf')
    if name != 'keep-sibling':
        # A final-looking answer is already on the wire when cancellation wins.
        send('message_end', message={'role': 'assistant', 'stopReason': 'stop',
             'content': [{'type': 'text', 'text': 'stale-' + name}]})
    with socket.socket(socket.AF_UNIX) as worker:
        worker.settimeout(45)
        worker.connect('chat.barrier')
        worker.sendall(f'{name} {os.getpid()}\n'.encode())
        assert worker.recv(1) == b'!' and name == 'keep-sibling'
    return 'surviving-result'


sequence = 0
if '--version' in sys.argv:
    print('1.6.1')
    sys.exit()

context = json.loads(Path(os.environ['ORBITA_CONTEXT']).read_text())
if '--no-session' in sys.argv and '--no-tools' in sys.argv and 'session_file' in context:
    transcript = Path(context['session_file']).read_text()
    log(sample=context['prompt'], transcript=transcript, model=context['model'])
    send('orbita_sample', model=context['model'], stopReason='stop', usage={'input': 2},
         text='What about backups?' if 'first-reply' in transcript else '{"passed":true}')
    sys.exit()

session = Path(parameter('--session'))
if not session.exists() or session.stat().st_size == 0:
    session.write_text(json.dumps({'type': 'session', 'version': 3, 'id': session.stem,
                                   'cwd': str(Path.cwd())}) + '\n')
model = {'provider': 'fixture', 'id': 'offline'}
state = {'model': model, 'sessionId': session.stem, 'sessionFile': str(session),
         'thinkingLevel': parameter('--thinking') if '--thinking' in sys.argv else 'medium'}
responses = {
    'get_state': state,
    'get_commands': {'commands': [{'name': 'orbita-protocol', 'source': 'extension'}]},
    'get_available_thinking_levels': {'levels': ['low', 'medium', 'high']},
    'prompt': {'disposition': 'started'},
}

while line := sys.stdin.readline():
    request = json.loads(line)
    command = request['type']
    send('response', id=request['id'], command=command, success=True, data=responses[command])
    if command != 'prompt':
        continue
    prompt = request['message']
    log(session=str(session), message=prompt, model=parameter('--model'),
        role=context.get('workflow_role'), instructions=context.get('workflow_role_prompt'))
    send('agent_start')
    previous = session.read_text().splitlines()
    answer = 'seen-violet' if any('violet-73' in row for row in previous) else 'first-reply'
    if prompt == 'cancel-one-subtree':
        cancel_branch()
        answer = 'cancelled the requested branch'
    elif prompt in ('cancel-branch', 'cancel-leaf', 'keep-sibling'):
        answer = join_barrier(prompt)
    elif prompt.startswith('inspect-leaf '):
        answer = json.dumps(tool('task_status', task_id=prompt.split()[1]))
    elif 'surviving-result' in prompt:
        answer = 'integrated surviving result'
    elif 'delegate-only' in prompt:
        assert tool('orchestrator_capabilities')['roles'] == []
        tool('delegate_task', task='check-only-the-brief')
    elif 'check-only-the-brief' in prompt:
        answer = 'independent-result'
    elif 'ask-storage' in prompt or context.get('agent_workflow'):
        if context.get('agent_workflow'):
            capabilities = tool('orchestrator_capabilities')
            log(capabilities=capabilities)
        else:
            tool('update_plan', plan=[{'step': 'Choose storage', 'status': 'in_progress'}])
        tool('request_decision', questions=[{'header': 'Storage', 'question': 'Which storage?',
             'multiSelect': False, 'options': [{'label': 'SQLite'}, {'label': 'MySQL'}]}])
    message = {'role': 'assistant', 'provider': 'fixture', 'model': 'offline', 'stopReason': 'stop',
               'content': [{'type': 'text', 'text': answer}],
               'usage': {'input': 17, 'output': 3, 'cacheRead': 0, 'cacheWrite': 0, 'totalTokens': 20}}
    with session.open('a') as stream:
        parent = json.loads(previous[-1])['id'] if len(previous) > 1 else None
        for offset, entry in enumerate([{'role': 'user', 'content': prompt}, message]):
            key = str(len(previous) + offset)
            print(json.dumps({'type': 'message', 'id': key, 'parentId': parent, 'message': entry}), file=stream)
            parent = key
    send('message_end', message=message)
    send('agent_end', messages=[message])
    if 'cut-before-settled' not in prompt:
        send('agent_settled', aborted=False)
    break
