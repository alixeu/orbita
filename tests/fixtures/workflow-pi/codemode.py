"""Pi 1.12 scripts and assertions for both delegation modes."""

import json
from pathlib import Path

INVENTORY = '''
text(Object.keys(tools).sort().join(','));
const [body, files] = await Promise.all([
  tools.read({path: 'rules/retry.txt'}), tools.list_files({path: 'rules'})
]);
return body.split('\\n')[0] + ':' + files.split('\\n').filter(x => x.endsWith('.txt')).join(',');
'''


# Ten calls cover two scripts, a failed read, and seven successful reads.
MISSING = "return await tools.read({path:'rules/absent.txt'});"
BUDGET = '''
for (let i = 1; i <= 7; i++) {
  const line = await tools.read({path:'rules/../rules/retry.txt', offset:i, limit:1});
  if (!line) throw Error('Missing line');
}
text('last allowed read');
return await tools.ls({path:'rules'});
'''


def script(code):
    return 'codemode', {'code': code}


def output(messages, *parts, failed=False):
    call, = messages[-2]['tool_calls']
    assert call['function']['name'] == 'codemode'
    message = messages[-1]
    assert message['role'] == 'tool' and message['tool_call_id'] == call['id']
    result = message['content']
    assert ('Script failed' if failed else 'Script completed') in result, result
    for part in parts:
        assert part in result, result
    return call['id']


def receipts(db, task_id, sessions, inventory_id, mode):
    hosts = [event for event in sessions if event['workflow_role'] == 'host']
    assert len(hosts) == 2 and len({event['session_id'] for event in hosts}) == 1, hosts
    recording = Path(hosts[-1]['session_file'])
    messages = [json.loads(line).get('message', {}) for line in recording.read_text().splitlines()]
    scripts = [m for m in messages if m.get('role') == 'toolResult' and m['toolName'] == 'codemode']
    initial, resumed, write = scripts
    assert initial['toolCallId'] == inventory_id and 'attempts=3:retry.txt' in str(resumed['content'])

    reviewer, = [event for event in sessions if event['workflow_role'] == 'reviewer']
    review = [json.loads(line).get('message', {}) for line in Path(reviewer['session_file']).read_text().splitlines()]
    read, = [m for m in review if m.get('role') == 'toolResult' and m['toolName'] == 'codemode']

    def events(kind):
        return [json.loads(row[0]) for row in db.execute(
            'SELECT data FROM events WHERE task_id=? AND kind=? ORDER BY id', (task_id, kind))]

    traces = events('pi_trace')
    hooks = events('workflow_hook')
    inventory = ['list_files', 'read']
    for script, names in [(initial, inventory), (resumed, inventory), (write, ['write']), (read, ['read'])]:
        parent = script['toolCallId']
        assert script['nestedCalls']['complete'] and not script['isError']
        children = script['nestedCalls']['calls']
        assert sorted(c['name'] for c in children) == names
        assert len({c['id'] for c in children}) == len(names)
        frames = [e for e in traces if e.get('toolCallId') == parent or e.get('parent_tool_call_id') == parent]
        assert len(frames) == 2 + 2 * len(names) and frames[0]['toolCallId'] == frames[-1]['toolCallId'] == parent, frames
        assert all('args' not in e and 'result' not in e for e in frames)
        for child in children:
            assert child['status'] == 'ok'
            start, end = [e for e in frames if e['toolCallId'] == child['id']]
            assert start['type'] == 'tool_execution_start' and end['type'] == 'tool_execution_end'
            assert start['toolName'] == end['toolName'] == child['name'] and not end['isError']
            matched = [h for h in hooks if h.get('tool_call_id') == child['id']]
            expected = []
            if mode == 'wait' and names == inventory:
                expected = ['before_tool', 'after_tool'] if child['name'] == 'read' else ['after_tool']
            assert [h['event'] for h in matched] == expected, matched
            assert all(h['tool'] == child['name'] and h['receipt']['handler'] == 'github_sync'
                       and h['parent_tool_call_id'] == parent for h in matched), matched
    print('PASS codemode nested write, budget, nested receipts, hooks and session resume', flush=True)
