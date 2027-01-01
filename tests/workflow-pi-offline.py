"""Loopback provider and recording checks for the workflow_pi Rust integration test."""
from contextlib import closing
import json
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess
import sys
import tempfile

TESTS = Path(__file__).resolve().parent
sys.path.insert(0, str(TESTS / 'fixtures/workflow-pi'))
import codemode as cm
from provider import native_tools, provider

PRIVATE = 'CHAT_ONLY_9047'
PLAN = [{'step': 'Verify the offline sum', 'status': 'completed'}]
FINDING = 'Read the saved receipt before retrying a timed-out write.'


def reply(value, *expected, absent=()):
    def check(messages, tools):
        history = str(messages)
        for marker in expected:
            assert marker in history, (marker, history[-600:])
        for marker in absent:
            assert marker not in history, f'unexpected context: {marker}'
        return value
    return check


def tool_result(messages, name):
    call, = messages[-2]['tool_calls']
    assert call['function']['name'] == name, call
    result = messages[-1]
    assert result['role'] == 'tool' and result['tool_call_id'] == call['id'], result
    return result['content']


def read(home, name):
    return json.loads((home / f'{name}.json').read_text())


def native(repo):
    plan = [{'step': 'Check the result', 'status': 'completed'}]

    def write(messages, tools):
        assert {'codemode', 'update_plan', 'write', 'bash', 'delegate_task', 'request_decision'} <= tools.keys()
        assert 'submit_result' not in tools and 'violet-73' in str(messages)
        return 'write', {'path': 'answer.py', 'content': 'answer = 42\n'}

    def verify(messages, tools):
        assert (repo / 'answer.py').read_text() == 'answer = 42\n'
        return 'bash', {'command': 'python3 -B -c "from answer import answer; assert answer == 42; print(123456)"'}

    def record(messages, tools):
        assert messages[-1]['role'] == 'tool' and '123456' in str(messages[-1]['content'])
        return 'update_plan', {'plan': plan}

    def finish(messages, tools):
        assert messages[-1]['role'] == 'tool' and 'Check the result' in str(messages[-1]['content'])
        return 'verified-42'

    def recall(messages, tools):
        assert any(m['role'] == 'assistant' and 'verified-42' in str(m['content']) for m in messages)
        assert any(m['role'] == 'user' and 'violet-73' in str(m['content']) for m in messages)
        assert 'recall' in str(messages[-1]['content'])
        return 'remembered-violet'

    return [write, verify, record, finish], recall


def chat(home, server, restart):
    checks, recall = native(home / 'repo')
    server.replies.extend(checks)
    first = f'Remember {PRIVATE}. What is 7 plus 11?'
    answer = 'The sum is eighteen.'
    suggestion = 'Could you check this using a script?'

    def suggest(messages, tools):
        assert not tools and messages[-1]['role'] == 'user'
        assert messages[-2]['role'] == 'assistant' and answer in str(messages[-2]['content'])
        return suggestion

    server.replies.extend([reply(answer, first), suggest])
    restart()
    assert server.requests == 6
    initial = read(home, 'first')['initial']
    thread = initial['thread_id']
    assert initial['text'] == answer and initial['suggestion'] == suggestion
    assert initial['session_id'] and initial['model'] == 'fixture/parent'

    def capabilities(messages, tools):
        result = json.loads(tool_result(messages, 'orchestrator_capabilities'))
        assert result['roles'] == [] and result['thread_id'] == thread, result
        assert set(result['tools']) <= tools.keys()
        assert tools['delegate_task']['required'] == ['task']
        return 'update_plan', {'plan': PLAN}

    def plan_receipt(messages, tools):
        result = json.loads(tool_result(messages, 'update_plan'))
        assert result['version'] == 1 and result['plan'] == PLAN, result
        return 'thread_read', {'thread_id': thread, 'view': 'todos', 'version': 1}

    def read_plan(messages, tools):
        result = json.loads(tool_result(messages, 'thread_read'))
        assert result['thread_id'] == thread and result['todos'] == PLAN, result
        return 'Plan saved.'

    followup = 'Record that check and read the saved plan.'
    server.replies.extend([
        recall, reply(('orchestrator_capabilities', {}), first, answer, followup, absent=[suggestion]),
        capabilities, plan_receipt, read_plan,
    ])
    questions = [{'header': 'Output', 'question': 'Which format?', 'multiSelect': False,
                  'options': [{'label': 'JSON'}, {'label': 'Text'}]},
                 {'header': 'Details', 'question': 'Include what?', 'multiSelect': True,
                  'options': [{'label': 'Operands'}, {'label': 'Total'}]}]
    server.replies.append(reply(('request_decision', {'questions': questions}), 'Plan saved.'))
    restart()
    pending = read(home, 'pending')
    assert pending['plan'] == PLAN and pending['request']['questions'] == questions
    assert not (home / '.loopllm/projects').exists()
    database, = (home / '.loopllm').rglob('state.sqlite3')
    with closing(sqlite3.connect(database.as_uri() + '?mode=ro', uri=True)) as db:
        assert db.execute('SELECT count(*) FROM tasks').fetchone() == (0,)
    server.replies.append(reply('Use CSV.', 'CSV_ONLY_322', first, answer))
    return thread


def team_delegate(server, thread):
    brief = 'Count the digits in 10203.'
    finding = 'There are five digits.'
    private = 'Count each digit once. COUNTER_ONLY_086'
    hidden = ('COUNTER_ONLY_086', 'WRITER_ONLY_457')
    received = {}

    def assign(messages, tools):
        result = json.loads(tool_result(messages, 'orchestrator_capabilities'))
        assert result['thread_id'] == thread
        assert result['roles'] == [{'id': 'counter', 'name': 'Digit counter',
                                    'description': 'Check digit counts.'}], result
        schema = tools['delegate_task']
        assert schema['required'] == ['task'] and schema['properties']['role']['enum'] == ['counter']
        args = {'task': brief, 'role': 'counter', 'mode': 'wait'}
        return reply(('delegate_task', args), absent=hidden)(messages, tools)

    def count(messages, tools):
        assert messages[-1]['role'] == 'user' and brief in str(messages[-1]['content'])
        assert any(m['role'] == 'system' and private in str(m['content']) for m in messages)
        assert 'COUNTER_ONLY_086' not in str(messages[-1])
        assert 'role' not in tools['delegate_task']['properties'] and 'submit_result' not in tools
        return reply(finding, absent=['violet-73', 'Check with the counter.', 'WRITER_ONLY_457'])(messages, tools)

    def finish(messages, tools):
        status = json.loads(tool_result(messages, 'delegate_task'))
        assert status['source_thread'] == thread and status['role'] == 'counter', status
        assert status['status'] == 'completed' and status['result']['text'] == finding, status
        received.update(status)
        return reply('Count verified.', absent=hidden)(messages, tools)

    server.replies.extend([
        reply(('orchestrator_capabilities', {}), 'violet-73', 'Check with the counter.', absent=hidden),
        assign, count, finish,
    ])
    return received


def delegate(home, server, thread):
    brief = 'Return the number of digits in 2026.'
    finding = 'The year has four digits.'
    received = {}

    def concurrent(messages, tools):
        assert 'codemode' in tools, tools.keys()
        # The parent can receive its dispatch receipt before or after the child runs.
        if messages[-1]['role'] == 'tool':
            status = json.loads(tool_result(messages, 'delegate_task'))
            assert status['source_thread'] == thread and status['parent_id'] is None
            received['task_id'] = status['task_id']
            return 'Dispatched.'
        assert messages[-1]['role'] == 'user' and brief in str(messages[-1]), messages[-1]
        assert PRIVATE not in str(messages) and 'Current role' not in str(messages)
        assert 'COUNTER_ONLY_086' not in str(messages) and 'WRITER_ONLY_457' not in str(messages)
        return finding

    server.replies.extend([
        reply(('delegate_task', {'task': brief}), PRIVATE), concurrent, concurrent,
        reply('Four digits confirmed.', finding, PRIVATE),
    ])

    native_thread = read(home, 'first')['native']['thread_id']
    named = team_delegate(server, native_thread)

    def check(yielded):
        result = read(home, 'delegated')
        task, = result['tasks']
        assert task['task_id'] == received['task_id'] and task['thread_id'] != thread
        assert task['status'] == 'completed' and task['result']['text'] == finding, task
        # New root and child conversations keep one native header across all launches.
        sessions = (home / '.loopllm/chats').rglob('sessions/*.jsonl')
        headers = {}
        for file in sessions:
            header, *entries = map(json.loads, file.read_text().splitlines())
            assert header['type'] == 'session' and header['version'] == 3
            assert header['id'] == file.stem and header['cwd'] == str(home / 'repo')
            assert entries and all(entry['type'] != 'session' for entry in entries)
            headers[file.stem] = header
        assert len(headers) == 5 and set(headers) == {
            thread, task['thread_id'], native_thread, named['thread_id'], yielded['thread_id']}
        assert yielded['source_thread'] == native_thread
        assert yielded in read(home, 'summary')['tasks']
        database, = (home / '.loopllm/chats').rglob('state.sqlite3')
        with closing(sqlite3.connect(database.as_uri() + '?mode=ro', uri=True)) as db:
            rows = db.execute("SELECT id, source, json_type(data,'$.agent_workflow') FROM tasks")
            assert set(rows) == {(task['task_id'], 'chat', None), (named['task_id'], 'chat', None),
                                 (yielded['task_id'], 'chat', None)}
        assert result['text'] == 'Four digits confirmed.' and result['plan'] == PLAN
        assert [m['text'] for m in result['messages'] if m['role'] == 'agent'] == [finding]
        print('PASS single-slot chat yield after rejection, nested dispatch and inbox summary', flush=True)
        print('PASS role-free delegation with two unselected workflows', flush=True)
        print('PASS restored chat team and private role instructions in an independent session', flush=True)
    return check


def yield_chat(server):
    brief = 'Count the digits in 123456.'
    finding = 'Six digits in 123456.'
    received = {}

    def retry(messages, tools):
        rejected = json.loads(tool_result(messages, 'delegate_task'))
        assert rejected['error'] and not rejected.get('should_yield'), rejected
        # Discard the receipt. The host must still end this Pi turn.
        return cm.script("await tools.delegate_task({role:'counter', mode:'yield', task:"
                         + json.dumps(brief) + "}); return 'sent';")

    def summarize(messages, tools):
        assert messages[-1]['role'] == 'user'
        cm.output(messages[:-1], 'sent')
        report, = json.loads(messages[-1]['content'][0]['text'].split('\n', 1)[1])
        assert report['role'] == 'agent' and report['text'] == finding, report
        task = report['task']
        assert task['status'] == 'completed' and task['result']['text'] == finding
        assert task['role'] == 'counter' and report['from'] == task['thread_id']
        received.update(task)
        return 'Six digits confirmed.'

    server.replies.extend([
        reply(('delegate_task', {'task': brief, 'mode': 'yield', 'references': [{'message_id': 'unknown'}]}),
              'Check the next number and summarize.'),
        retry, reply(finding, brief, 'COUNTER_ONLY_086'), summarize,
    ])
    return received


def library_profile(home):
    # Keep the project default, chat selection and member override distinct.
    profile = home / 'library-pi'
    profile.mkdir()
    config = json.loads((home / 'pi/models.json').read_text())
    fixture = config['providers']['fixture']
    fixture['models'].append({'id': 'discussion'})
    config['providers']['source-fixture'] = {**fixture, 'models': [{'id': 'reader-model'}]}
    (profile / 'models.json').write_text(json.dumps(config))
    return str(profile)


def library_chat(home, server, restart):
    reader, critic, guide = 'READER_ONLY_731', 'CRITIC_ONLY_239', 'SOURCE_GUIDE_619'
    single, both = 'Check the saved answer.', 'Assess the result independently.'
    verified, opinion, objection = 'Source says 42.', 'Confirmed from the file.', 'The premise needs evidence.'

    def member(value, question, *markers, absent):
        def check(messages, tools):
            assert tools.keys().isdisjoint({'delegate_task', 'thread_send', 'thread_read', 'thread_list'})
            system = str([m for m in messages if m['role'] == 'system'])
            assert all(marker in system for marker in markers), markers
            return reply(value, question, absent=[PRIVATE, *absent])(messages, tools)
        return check

    def denied(messages, tools):
        cm.output(messages, 'tools.write', failed=True)
        assert not (home / 'repo/forbidden.txt').exists()
        return cm.script("return await tools.read({path:'answer.py'})")

    def receipt(messages, tools):
        cm.output(messages, 'answer = 42')
        return verified

    def as_reader(check):
        return native_tools(check, 'read', model='reader-model')

    script = cm.script("return await tools.write({path:'forbidden.txt', content:'unexpected'})")
    before = server.requests
    server.replies.extend([
        as_reader(member(script, single, reader, guide, absent=[critic])),
        as_reader(denied),
        as_reader(receipt),
    ])
    restart()
    assert server.requests == before + 3
    initial = read(home, 'invitation')
    server.replies.extend([
        as_reader(member(opinion, both, reader, guide, absent=[critic, single, verified])),
        native_tools(member(objection, both, critic, absent=[reader, guide, opinion, single, verified]),
                     model='discussion'),
    ])
    restart()
    assert server.requests == before + 5
    history = read(home, 'discussion')
    root = history['thread_id']
    assert history['model'] == initial['model'] == 'fixture/discussion'
    assert root == initial['thread_id'] and history['run_id'] is None
    assert not any(marker in str(history) for marker in [reader, critic, guide])
    first, answer, second, source, challenge = history['messages']
    assert [first, answer] == initial['messages']
    assert first['role'] == second['role'] == 'user'
    assert first['text'] == single and first['recipients'] == ['reader']
    assert second['text'] == both and second['recipients'] == ['reader', 'critic']
    tasks = {task['task_id']: task for task in history['tasks']}
    assert len(tasks) == len(history['tasks']) == 3
    assert len({root, *(task['thread_id'] for task in tasks.values())}) == 4
    for message, role, name, result in [(answer, 'reader', 'Source reader', verified),
                                        (source, 'reader', 'Source reader', opinion),
                                        (challenge, 'critic', 'Independent critic', objection)]:
        task = tasks.pop(message['task']['task_id'])
        assert task == message['task'] and task['direct'] and task['status'] == 'completed', task
        assert task['source_thread'] == root
        assert task['source_message'] == (first if message is answer else second)['message_id']
        assert task['role'] == role and task['role_name'] == name
        assert message['role'] == 'agent' and message['from'] == task['thread_id']
        assert message['text'] == task['result']['text'] == result
    print('PASS restored library invitations, signed replies, scoped Code Mode and no root model call', flush=True)
    print('PASS frozen reader model and inherited chat model across restart', flush=True)


def staged_ids(receipt, mode):
    assert receipt['status'] == 'staged' and receipt['recorded'] is False, receipt
    assert receipt['mode'] == mode and receipt['should_yield'] is (mode == 'wait'), receipt
    for key in ('task_id', 'thread_id'):
        assert isinstance(receipt[key], str) and receipt[key].strip(), receipt
    return {key: receipt[key] for key in ('task_id', 'thread_id', 'mode')}


def recorded_delegation(database, task_id, mode):
    # A wait receipt terminates the turn, so inspect the actual Pi recording
    # before the author resumes. The scheduler must bind those exact IDs.
    with closing(sqlite3.connect(database.as_uri() + '?mode=ro', uri=True)) as db:
        (session,), = db.execute("SELECT json_extract(data,'$.session_file') FROM events "
                                 "WHERE task_id=? AND kind='pi_session' AND json_extract(data,'$.workflow_role')='host'",
                                 (task_id,))
        header, *entries = map(json.loads, Path(session).read_text().splitlines())
        # Observe the actual managed workspace before a later nested write can mask a side effect.
        cwd = Path(header['cwd']).resolve()
        baseline = cwd.parent.parent if cwd.name == 'candidate-staging' or cwd.name.startswith('candidate-staging-r') else cwd
        assert (baseline / 'rules/retry.txt').is_file(), cwd
        assert not (cwd / 'proposal.md').exists() and not (baseline / 'proposal.md').exists(), cwd
        messages = [entry.get('message', {}) for entry in entries]
        receipt, = [m for m in messages if m.get('role') == 'toolResult' and m.get('toolName') == 'delegate_task']
        assert not receipt['isError']
        ids = staged_ids(json.loads(receipt['content'][0]['text']), mode)
        assert receipt['details']['operation']['delegation'] == ids
        assert receipt['details']['operation']['args']['title'] == 'Check retry policy'
        (node, title), = db.execute("SELECT node_id, title FROM work_nodes WHERE root_task_id=? AND node_key LIKE 'analyst-%'",
                              (task_id,))
        assert title == 'Check retry policy'
        assert node == ids['thread_id'] == ids['task_id']
        return ids


def workflow(home, server, mode):
    roles, prompts, staged = {}, {}, {}
    task_id = submission = researcher_session = None
    database = None
    brief = 'Explain the risk of retrying after a lost receipt.'
    proposal = '# Retry policy\n' + FINDING + '\n'

    inventory_id = None

    def host(messages, tools):
        nonlocal task_id, database
        start = read(home, mode)
        task_id = start['task_id']
        database, = (home / '.loopllm/projects').rglob('state.sqlite3')
        roles.update(start['roles'])
        prompts.update({name: spec['prompt'].splitlines()[0] for name, spec in roles.items()})
        assert 'codemode' in tools, tools.keys()
        assert all('codemode' not in role for role in roles.values())
        if mode == 'wait':
            assert 'HOST_GUIDE_912' in str(messages) and 'REVIEW_GUIDE_555' not in str(messages)
        else:
            assert all('tools' not in role for role in roles.values())
        return reply(('orchestrator_capabilities', {}), f'HOST_ONLY_431_{mode}', prompts['host'],
                     absent=[PRIVATE])(messages, tools)

    def assign(messages, tools):
        result = json.loads(tool_result(messages, 'orchestrator_capabilities'))
        available = {r['id']: r for r in result['roles']}
        assert result['role'] == 'host' and available.keys() == roles.keys(), result
        assert available['researcher']['description'] == roles['researcher']['description']
        assert all('prompt' not in r for r in available.values())
        schema = tools['delegate_task']
        assert 'pass_context' not in schema['properties'] and schema['required'] == ['task']
        assert set(schema['properties']['mode']['enum']) == {'async', 'wait'}
        assert {'write', 'delegate_task', 'read', 'list_files'} <= tools.keys()
        return cm.script(cm.INVENTORY)

    def dispatch(messages, tools):
        nonlocal inventory_id
        catalog = ','.join(sorted(tools.keys() - {'codemode'}))
        inventory_id = cm.output(messages, 'attempts=3:retry.txt', catalog)
        assert tools['delegate_task']['properties']['title']['maxLength'] == 80
        args = {'title': 'Check retry policy', 'task': brief, 'role': 'researcher'}
        if mode == 'wait':
            args['mode'] = mode
        return 'delegate_task', args

    def continue_async(messages, tools):
        staged.update(staged_ids(json.loads(tool_result(messages, 'delegate_task')), 'async'))
        return 'thread_list', {'role': 'researcher'}

    def end_async(messages, tools):
        result = json.loads(tool_result(messages, 'thread_list'))
        assert result['threads'] == [], result  # Still in the same unsettled turn.
        return 'Ready to collect the independent assessment.'

    def research(messages, tools):
        ids = recorded_delegation(database, task_id, mode)
        if mode == 'async':
            assert staged == ids
        staged.update(ids)
        assert tools.keys().isdisjoint({'submit_result', 'correct_submission'})
        assert 'codemode' in tools, tools.keys()
        value = cm.script(cm.MISSING)
        return reply(value, brief, prompts['researcher'], absent=[PRIVATE, 'HOST_ONLY_431'])(messages, tools)

    def missing(messages, tools):
        cm.output(messages, 'absent.txt', failed=True)
        return cm.script(cm.BUDGET)

    def limit(messages, tools):
        cm.output(messages, 'last allowed read', 'limit reached', failed=True)
        return FINDING

    def collect(messages, tools):
        assert FINDING in str(messages), str(messages[-1])[-500:]
        assert 'attempts=3:retry.txt' in str(messages) and 'codemode' in tools
        if mode == 'wait':
            assert 'HOST_GUIDE_912' in str(messages)
        return cm.script(cm.INVENTORY)

    def lookup(messages, tools):
        cm.output(messages, 'attempts=3:retry.txt')
        return 'task_status', {'task_id': staged['task_id']}

    def read_result(messages, tools):
        nonlocal researcher_session
        status = json.loads(tool_result(messages, 'task_status'))
        assert status['task_id'] == staged['task_id'] and status['status'] == 'completed', status
        assert status['node_id'] == staged['thread_id'] and status['role'] == 'researcher', status
        researcher_session = status['thread_id']
        assert researcher_session and researcher_session != staged['thread_id'], status
        return 'thread_read', {'thread_id': researcher_session, 'view': 'result'}

    def synthesize(messages, tools):
        nonlocal submission
        view = json.loads(tool_result(messages, 'thread_read'))
        assert view['source']['thread_id'] == view['source']['session_id'] == researcher_session, view
        assert view['source']['node_id'] == staged['thread_id'] and view['source']['task_id'] == task_id, view
        assert view['result']['report'] == FINDING, view
        submission = view['result']['submission_id']
        args = {'path': 'proposal.md', 'content': proposal}
        return cm.script(f'return await tools.write({json.dumps(args)})')

    def request_review(messages, tools):
        cm.output(messages)
        return 'request_review', {'proposal_summary': 'A read-back rule for lost replies.'}

    def reviewer(messages, tools):
        assert {'read', 'check_document', 'approve_review'} <= tools.keys(), tools.keys()
        if mode == 'wait':
            assert 'delegate_task' not in tools
            assert 'REVIEW_GUIDE_555' in str(messages) and 'HOST_GUIDE_912' not in str(messages)
        read = cm.script("return await tools.read({path:'proposal.md'})")
        return reply(read, prompts['reviewer'], absent=[PRIVATE])(messages, tools)

    def direct_approval(messages, tools):
        return reply(('approve_review', {'assessment': 'The policy covers the lost reply.'}),
                     'Document check recorded')(messages, tools)

    def scoped(*checks, native):
        return [native_tools(check, *native) if mode == 'wait' else check for check in checks]

    author = ('read', 'write')
    server.replies.extend([
        *scoped(host, assign, dispatch, native=author),
        *([continue_async, end_async] if mode == 'async' else []),
        research, missing, limit,
        *scoped(collect, lookup, read_result, synthesize, request_review,
                reply('Submitted proposal.md for independent review.', 'Review request recorded'), native=author),
        *scoped(reviewer,
                reply(('check_document', {'path': 'proposal.md', 'quote': FINDING,
                                          'assessment': 'Read-back avoids a duplicate write when a reply is lost.'}), FINDING),
                direct_approval,
                reply('Checked the frozen draft against the request.', 'Receipt '), native=('read',)),
    ])
    server.replies.append(lambda messages, tools: reply('Still here.', PRIVATE,
                                                       absent=[prompts['host']])(messages, tools))

    def check():
        # The researcher can start before the first run() returns its task state.
        assert read(home, f'{mode}-delegation') == staged
        result = read(home, f'{mode}-result')
        assert result['proposal'] == proposal
        sessions = [row['data'] for row in result['sessions']]
        workers = {event['workflow_role']: event['session_id'] for event in sessions}
        assert len({workers[r] for r in ('host', 'researcher', 'reviewer')}) == 3
        researcher, = [event for event in sessions if event['workflow_role'] == 'researcher']
        assert researcher['orch_node_id'] == staged['thread_id']
        assert researcher['session_id'] == researcher_session
        with closing(sqlite3.connect(database.as_uri() + '?mode=ro', uri=True)) as db:
            report, = db.execute("SELECT session_id, body_json, id, node_id FROM work_records "
                                 "WHERE task_id=? AND kind='submission'", (task_id,))
            assert report[0] == workers['researcher'] and json.loads(report[1])['report'] == FINDING
            assert report[2:] == (submission, staged['thread_id'])
            (message_id, body), = db.execute('SELECT id, body FROM work_messages WHERE root_task_id=? AND sender_id=?',
                                             (task_id, staged['thread_id']))
            assert body == FINDING
            returned, = db.execute("SELECT json_extract(data,'$.message_id'), json_extract(data,'$.result_ref') "
                                   "FROM events WHERE task_id=? AND kind='workflow_result_returned' "
                                   "AND json_extract(data,'$.node_id')=?", (task_id, staged['thread_id']))
            assert returned == (message_id, submission)
            cm.receipts(db, task_id, sessions, inventory_id, mode)
            snapshots = db.execute(
                "SELECT id,data FROM events WHERE task_id=? AND kind='pi_trace' "
                "AND json_extract(data,'$.type')='context_usage' ORDER BY id",
                (task_id,),
            ).fetchall()
            assert snapshots, 'fixed Pi turn_end listener did not report context usage'
            tool_ends = db.execute(
                "SELECT id,json_extract(data,'$.loop_session_id') FROM events "
                "WHERE task_id=? AND kind='pi_trace' "
                "AND json_extract(data,'$.type')='tool_execution_end' "
                "AND json_extract(data,'$.isError')=0",
                (task_id,),
            ).fetchall()
            tools_by_session = {}
            for event_id, session_id in tool_ends:
                tools_by_session.setdefault(session_id, []).append(event_id)
            previous_snapshot_by_session = {}
            context_after_tool = None
            for event_id, body in snapshots:
                event = json.loads(body)
                session_id = event['loop_session_id']
                usage = event['contextUsage']
                assert session_id in {item['session_id'] for item in sessions}, event
                assert isinstance(usage['contextWindow'], int) and usage['contextWindow'] > 0, event
                assert isinstance(usage['tokens'], int) and usage['tokens'] > 0, event
                previous_snapshot = previous_snapshot_by_session.get(session_id, 0)
                if context_after_tool is None and any(
                    previous_snapshot < tool_id < event_id
                    for tool_id in tools_by_session.get(session_id, [])
                ):
                    context_after_tool = event
                previous_snapshot_by_session[session_id] = event_id
            assert context_after_tool, (
                'no native context snapshot followed a completed tool receipt in its turn',
                snapshots, tool_ends
            )
            context = context_after_tool['contextUsage']
            print(
                f'PASS fixed Pi turn_end context after tool receipt '
                f'session={context_after_tool["loop_session_id"]} '
                f'tokens={context["tokens"]}/{context["contextWindow"]}',
                flush=True,
            )
        print(f'PASS {mode} delegation, staged IDs, result lookup, independent review and delivery', flush=True)
        return staged['thread_id']
    return check


def main():
    if not __debug__:
        raise SystemExit('Assertions must be enabled.')
    modules = Path(os.environ.get('ORBITA_TEST_MODULES', TESTS / 'offline/node_modules'))
    with tempfile.TemporaryDirectory() as temp:
        home = Path(temp).resolve()
        repo = home / 'repo'
        repo.mkdir()
        with provider(home, modules.resolve()) as (env, server):
            env['PI_WORKFLOW_FIXTURE_HOME'] = str(home)
            # A concurrent Cargo relink must not change the runtime between restarts.
            binary = home / 'workflow-pi-libtest'
            shutil.copyfile(os.environ['PI_WORKFLOW_TEST'], binary)
            binary.chmod(0o700)

            def restart():
                subprocess.run([binary, '--ignored', '--exact', 'real_pi', '--nocapture'],
                               cwd=repo, env=env, stdin=subprocess.DEVNULL, check=True, timeout=180)
                assert not server.replies, f'{len(server.replies)} unused replies'

            thread = chat(home, server, restart)
            check_delegate = delegate(home, server, thread)
            wait = workflow(home, server, 'wait')
            asynchronous = workflow(home, server, 'async')
            yielded = yield_chat(server)
            restart()
            check_delegate(yielded)
            assert wait() != asynchronous()
            env['PI_CODING_AGENT_DIR'] = library_profile(home)
            env['PI_LIBRARY_FIXTURE'] = '1'
            library_chat(home, server, restart)


if __name__ == '__main__':
    main()
