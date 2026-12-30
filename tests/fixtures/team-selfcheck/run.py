"""Local scripted model. Keep the isolated homes, wire bodies and Node events for audit."""
import hashlib
import io
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / 'tests/fixtures/workflow-pi'))
import provider


def check_report(report, names):
    # Node 22 emits one file summary before the runner plan and overall summary.
    *tests, file_summary, plan, summary = map(json.loads, report.splitlines())
    n = len(names)
    assert len(tests) == n
    for number, (event, name) in enumerate(zip(tests, names), 1):
        data = event['data']
        assert event['type'] == 'test:pass' and data['details']['type'] == 'test'
        assert data['nesting'] == 0 and data['testNumber'] == number and data['name'] == name
        assert 'skip' not in data and 'todo' not in data
    assert plan == {'type': 'test:plan', 'data': {'nesting': 0, 'count': n}}
    for event in (file_summary, summary):
        assert event['type'] == 'test:summary' and event['data']['success'] is True
        assert event['data']['counts'] == dict(
            tests=n, topLevel=n, passed=n, failed=0, cancelled=0, skipped=0, todo=0, suites=0,
        )


TASK = 'Run the test assignment.'
CONTENT = [{'type': 'text', 'text': TASK}]


def check_prompt(system, user):
    assert system['role'] == 'system'
    role, = re.findall(r'Run only assigned shard (worker\d+)\.', system['content'])
    assert f' {role} (role ID: {role}).' in system['content']
    assert user == {'role': 'user', 'content': CONTENT}
    return role


def command(role):
    return {'command': f'python3 -IB worker.py {role}'}


def check_wire(messages, role, call_id):
    system, user, assistant, result = messages
    assert check_prompt(system, user) == role
    assert assistant['role'] == 'assistant'
    assert assistant['tool_calls'] == [{
        'id': call_id, 'type': 'function',
        'function': {'name': 'bash', 'arguments': json.dumps(command(role), separators=(',', ':'))},
    }]
    assert result == {'role': 'tool', 'tool_call_id': call_id, 'content': f'passed {role}\n'}, result


def check_session(entries, role, call_id):
    messages = [e['message'] for e in entries if e['type'] == 'message']
    user, = [m for m in messages if m['role'] == 'user']
    call, result, final = [m for m in messages if m['role'] in ('assistant', 'toolResult')]
    assert user['content'] == CONTENT
    assert call['role'] == 'assistant' and call['content'] == [{
        'type': 'toolCall', 'id': call_id, 'name': 'bash', 'arguments': command(role),
    }]
    assert result['role'] == 'toolResult' and result['toolCallId'] == call_id
    assert result['toolName'] == 'bash' and result['isError'] is False
    assert result['content'] == [{'type': 'text', 'text': f'passed {role}\n'}]
    assert final['role'] == 'assistant' and final['content'] == [
        {'type': 'text', 'text': 'Tests finished.'}
    ]


class Recorder(provider.Provider):
    def do_POST(self):
        body = self.rfile.read(int(self.headers['Content-Length']))
        self.rfile = io.BytesIO(body)
        (self.server.home / f'request-{self.server.requests}.json').write_bytes(body)
        super().do_POST()


provider.Provider = Recorder


def run(label, count, limit):
    home = out / label
    repo = home / 'repo'
    repo.mkdir(parents=True)
    for name in files:
        (repo / name).parent.mkdir(exist_ok=True)
        shutil.copyfile(out / name, repo / name)
    config = "[pi]\nmodel='fixture/parent'\n[run]\nstep_timeout=90\n"
    if limit:
        config += f'host_work_limit={limit}\n'
    (repo / '.loop.toml').write_text(config)
    shards = {f'worker{i}': names[i::count] for i in range(count)}
    (repo / 'shards.json').write_text(json.dumps(shards))
    calls = {}
    active = {}
    spans = {}

    def reply(messages, tools):
        if len(messages) == 2:
            role = check_prompt(*messages)
            assert role in shards and role not in active
            active[role] = time.monotonic(), messages
            calls[role] = f'call_{server.requests}'
            return 'bash', command(role)
        role = check_prompt(*messages[:2])
        start, prompt = active[role]
        assert role not in spans and messages[:2] == prompt
        check_wire(messages, role, calls[role])
        spans[role] = [start, time.monotonic()]
        return 'Tests finished.'

    with provider.provider(home, ROOT / 'tests/offline/node_modules') as (env, server):
        server.home = home
        server.replies.extend([provider.native_tools(reply, 'bash')] * (2 * count))
        env['ORBITA_SELF_CHECK_COUNT'] = str(count)
        with (home / 'run.log').open('w') as log:
            subprocess.run([binary, '--ignored', '--nocapture'], cwd=repo, env=env,
                           stdout=log, stderr=subprocess.STDOUT, timeout=200, check=True)
    history = json.loads((home / 'history.json').read_text())
    invitation, = [m for m in history['messages'] if m['role'] == 'user']
    assert invitation['text'] == TASK and invitation['recipients'] == list(shards)
    tasks = history['tasks']
    assert len(tasks) == len({t['thread_id'] for t in tasks}) == count
    assert set(spans) == {t['role'] for t in tasks} == set(shards)
    assert server.requests == 2 * count and len(set(calls.values())) == count
    passed = []
    times = []
    for task in tasks:
        assert task['source_message'] == invitation['message_id'] and task['task'] == TASK
        assert task['status'] == 'completed', task
        assert task['result']['text'] == 'Tests finished.'
        role = task['role']
        session, = (home / '.loopllm/chats').rglob(f"sessions/{task['thread_id']}.jsonl")
        entries = [json.loads(line) for line in session.read_text().splitlines()]
        assert entries[0]['id'] == task['thread_id']
        check_session(entries, role, calls[role])
        check_report((repo / f'{role}.jsonl').read_text(), shards[role])
        passed.extend(shards[role])
        start, end = json.loads((repo / f'{role}.time').read_text())
        assert spans[role][0] <= start < end <= spans[role][1]
        times.append((start, end))
    assert sorted(passed) == sorted(names)
    summary = dict(
        label=label, passed=sorted(passed), sessions=count, bash=len(calls),
        requests=server.requests,
        request_body_bytes=sum(p.stat().st_size for p in home.glob('request-*.json')),
        invite_seconds=float((home / 'elapsed').read_text()),
        peak_node_subprocess_run_intervals=max(
            sum(a <= t < b for a, b in times) for t, _ in times
        ),
        tool_intervals=spans,
    )
    (home / 'summary.json').write_text(json.dumps(summary, indent=2))
    print({k: v for k, v in summary.items() if k not in ('passed', 'tool_intervals')}, flush=True)


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('Assertions required')
    archive = ROOT / 'target/qa/orbita-team/streamline'
    archive.mkdir(parents=True, exist_ok=True)
    # Pi walks to the filesystem root even with an isolated HOME.
    temp = Path('/tmp').resolve()
    context = ('AGENTS.override.md', 'AGENTS.md', 'AGENTS.MD', 'CLAUDE.md', 'CLAUDE.MD')
    for parent in (temp, *temp.parents):
        for name in (*context, '.pi', '.git'):
            if os.path.lexists(parent / name):
                raise SystemExit(f'Unexpected ancestor context: {parent / name}')
    out = Path(tempfile.mkdtemp(dir=temp))
    print(archive / out.name, flush=True)
    node = Path(shutil.which('node')).resolve()
    python = Path(sys.executable)
    os.environ['PATH'] = os.pathsep.join([str(node.parent), str(python.parent), os.defpath])
    suite = 'tests/workflow-tools.cjs'
    files = [suite, 'assets/pi-tools.ts']
    for name in files:
        (out / name).parent.mkdir(exist_ok=True)
        shutil.copyfile(ROOT / name, out / name)
    names = re.findall(r"^test\('([^']+)'", (out / suite).read_text(), re.M)
    assert len(set(names)) == len(names) >= 10
    for name in ('worker.py', 'reporter.cjs'):
        shutil.copyfile(Path(__file__).with_name(name), out / name)
        files.append(name)
    binary = out / 'benchmark'
    shutil.copy2(sys.argv[1], binary)
    (out / 'manifest.json').write_text(json.dumps({
        'execution_root': str(out),
        'peak_definition': 'Max overlapping monotonic [Node subprocess.run start, return) intervals',
        'head': subprocess.check_output(['git', 'rev-parse', 'HEAD'], text=True).strip(),
        'node': subprocess.check_output(['node', '-v'], text=True).strip(),
        'pi': json.loads((ROOT / 'tests/offline/package.json').read_text())['dependencies'],
        'sha256': {name: hashlib.sha256((out / name).read_bytes()).hexdigest()
                   for name in files + ['benchmark']},
    }, indent=2))

    try:
        run('one', 1, None)
        run('ten-default', 10, None)
        run('ten-limit10', 10, 10)
    finally:
        binary.unlink()
        shutil.move(out, archive / out.name)
