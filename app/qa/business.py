"""Prepare an isolated workspace for manual background window checks. Never starts the desktop app."""
import argparse
import hashlib
from http.server import HTTPServer
import json
import os
from pathlib import Path
import runpy
import shlex
import shutil
import subprocess
import tempfile

TESTS = Path(__file__).resolve().parents[2] / 'tests'
FIXTURE = runpy.run_path(str(TESTS / 'fixtures/workflow-pi/provider.py'))
KEY = 'd1266949-d78b-45e8-ac52-7aaaf96b1801'
WORKFLOW = {
    'name': 'Local sum', 'entry': 'host',
    'roles': {
        'host': {'name': 'Author',
                 'prompt': 'Read both operands using codemode and write the sum in proposal.md.',
                 'hooks': {'after_agent': [{'handler': 'agent:reviewer'}]}},
        'reviewer': {'name': 'Independent reviewer',
                     'prompt': 'Read the frozen proposal and verify the arithmetic before approval.'},
    },
}
GOAL = 'Add the values in left.txt and right.txt and deliver the equation in proposal.md.'
EQUATION = '17 + 25 = 42'
TEAM_MESSAGE = 'Ask the reviewer to check 17 + 25 in this chat.'
TEAM_TASK = 'Verify the arithmetic: does 17 + 25 equal 42?'
TEAM_FINDING = f'Independent check confirmed {EQUATION}.'
LIBRARY_MESSAGE = '请帮我整理 5 份试用访谈，列出 3 个待核实的问题。不要把愿意试用写成愿意付费，也不要外发。'
REWRITE = '请根据 5 份试用访谈列出 3 个待核实的问题。请勿将试用意愿等同于付费意愿，也不要对外发送。'
EDITOR = dict(id='editor', name='需求编辑', description='梳理目标、数量和边界',
              prompt='Clarify the request while preserving all quantities and prohibitions.',
              model='', thinking='', tools=['source', 'report'], hooks=['constraints'])
AUDITOR = dict(id='auditor', name='原话核对员', description='区分受访者原话和推测',
               prompt='Distinguish interview quotes from inference and flag missing evidence.',
               model='', thinking='', tools=['source'], hooks=[])
COMPOSER = dict(kind='composer', role='editor', shortcut='j', enabled=True, note=False,
                prompt='Rewrite concisely in the original language. Preserve numbers and negations.')
SAMPLE = 'Check that all quantities and prohibitions were retained.'
BRIEF = '请根据 5 份试用访谈整理 3 个待核实的问题（仅限内部使用，不要把试用意愿当作付费承诺）。'
INTERVIEWS = '''01 我想先免费试用一周。
02 我只在手机上试过。
03 要等采购确认预算。
04 试用时没找到导出入口。
05 我还没决定要不要续费。
'''
FINDING = '5 份试用访谈均未确认购买，试用意愿不能视为付费承诺。'
REPORT = f'''# 访谈报告（仅限内部使用，不要外发）

{FINDING}

## 3 个待核实的问题

1. 是否有明确预算？01「我想先免费试用一周。」03「要等采购确认预算。」
2. 手机端是否容易找到导出入口？02「我只在手机上试过。」04「试用时没找到导出入口。」
3. 哪些条件会影响续费？05「我还没决定要不要续费。」
'''
COLLECTION = {
    'roles': [EDITOR, AUDITOR],
    'tools': [dict(id='source', name='查阅原文', tool='read', guidance='Read the cited interviews or frozen report.'),
              dict(id='report', name='撰写报告', tool='write', guidance='Write only the requested proposal.md.')],
    'hooks': [dict(id='polish', name='精简需求', action=COMPOSER),
              dict(id='constraints', name='核对数量与限制', action=dict(kind='workflow', event='after_agent',
                   rule=dict(handler='sample', prompt=SAMPLE)))],
    'teams': [dict(id='interviews', name='访谈小组', description='整理需求并核对原话', members=['editor', 'auditor'])],
}
DESIGNS = {
    'role': dict(name='访谈原话核对员', description='标注原话、解释和待核实的推测', tools=[],
                 prompt='Separate direct quotes from author commentary and unverified assumptions.'),
    'team': dict(name='访谈复查组', description='整理需求、核查引文并寻找反例', members=[
        'editor', 'auditor', dict(name='反例研究员', description='查找与结论相悖的证据', tools=[],
                                  prompt='Find counterexamples and identify challenged assumptions.')]),
    'hook': dict(name='标出推断', action=dict(kind='composer', role='editor', note=True,
                                        prompt='Flag unsupported inferences in a short note.')),
    'reusable Pi workflow': dict(name='访谈报告复核', entry='editor', roles={
        'editor': dict(prompt='@library', hooks={'after_agent': [{'handler': 'agent:auditor'}]}),
        'auditor': dict(prompt='@library'),
    }),
}

# The two conjunctions in GOAL yield three obligations. Each citation pairs
# the observed input with a distinct outcome in the frozen document.
EXAMPLES = [
    ('g1', 'left=17', 'left=17 in left.txt supplies the first addend, 17.'),
    ('g1.2', 'right=25', 'right=25 in right.txt supplies the second addend, 25.'),
    ('g1.3', '17 + 25', '17 + 25 gives 42, so the equation in proposal.md is 17 + 25 = 42.'),
]
DOCUMENT = f'# Local sum\n\n{EQUATION}\n\n' + ''.join(f'- {quote}\n' for _, _, quote in EXAMPLES)
READS = 'return await Promise.all([tools.read({path:"left.txt"}), tools.read({path:"right.txt"})])'


def reply(messages, tools, team):
    # Derive the next action from this session, even after a restart or a chat turn.
    last = messages[-1]
    if last['role'] != 'tool':
        if 'request_review' in tools:
            return 'codemode', {'code': READS}
        if 'approve_review' in tools:
            return 'read', {'path': 'proposal.md'}
        if team and 'delegate_task' in tools and last['role'] == 'user':
            roles = tools['delegate_task']['properties'].get('role', {}).get('enum')
            system = [m['content'] for m in messages if m['role'] == 'system']
            prompts = {key for key, role in WORKFLOW['roles'].items() if role['prompt'] in str(system)}
            if TEAM_TASK in str(last['content']):
                if roles or prompts != {'reviewer'}:
                    raise ValueError('Expected only the reviewer prompt and no named delegation')
                return TEAM_FINDING
            if TEAM_MESSAGE in str(last['content']) and roles:
                if roles != ['reviewer'] or prompts:
                    raise ValueError('Expected only reviewer in the role enum and no role prompts')
                return 'delegate_task', {'role': 'reviewer', 'mode': 'wait', 'task': TEAM_TASK}
        return 'Could you verify the sum?' if not tools else 'Local chat is ready. The sum is 42.'
    call, = messages[-2]['tool_calls']
    name = call['function']['name']
    result = str(last['content'])
    if team and name == 'delegate_task':
        status = json.loads(result)
        if (status['role'] == 'reviewer' and status['status'] == 'completed'
                and status['result']['text'] == TEAM_FINDING):
            return f'The reviewer confirmed {EQUATION}.'
    if name == 'codemode' and 'left=17' in result and 'right=25' in result:
        return 'write', {'path': 'proposal.md', 'content': DOCUMENT}
    if name == 'write' and 'Successfully wrote' in result:
        return 'request_review', {'proposal_summary': EQUATION}
    if name == 'request_review' and 'Review request recorded' in result:
        return 'Submitted proposal.md for independent review.'
    if name == 'read' and EQUATION in result:
        return 'check_document', {'path': 'proposal.md', 'quote': EQUATION,
                                  'assessment': 'Adding 25 to 17 gives 42.'}
    if name == 'check_document' and 'Document check recorded' in result:
        coverage = [{'goal_id': goal, 'status': 'met', 'counterexample': case,
                     'evidence': quote, 'delivery': 'proposal.md'} for goal, case, quote in EXAMPLES]
        return 'approve_review', {'assessment': 'The frozen equation is correct.', 'coverage': coverage}
    if name == 'approve_review' and 'Receipt ' in result:
        return 'Verified the equation in the frozen proposal.'
    raise ValueError(f'Unexpected {name} result: {result[:240]}')


def is_sample(messages):
    last = messages[-1]
    return last['role'] == 'user' and SAMPLE in str(last['content'])


def library_role(messages):
    # A tool-free sample replays the author system prompt and prior tool calls.
    if is_sample(messages):
        return None
    system = str(messages[0]['content'])
    if 'You are the delegated chat assistant' in system or 'Workflow 访谈报告复核, entry editor.' in system:
        if EDITOR['prompt'] in system and AUDITOR['prompt'] not in system:
            return 'editor'
        if AUDITOR['prompt'] in system and EDITOR['prompt'] not in system:
            return 'auditor'
        raise ValueError('Expected a single library role prompt')
    return None


def library_tools(messages):
    return {'editor': {'read', 'write'}, 'auditor': {'read'}}.get(library_role(messages))


def interview_step(messages, tools, role):
    author = role == 'editor'
    operation = 'request_review' if author else 'approve_review'
    if operation not in tools or 'delegate_task' in tools or 'codemode' not in tools:
        raise ValueError(f'Unexpected {role} workflow tools: {sorted(tools)}')
    last = messages[-1]
    if last['role'] != 'tool':
        if author and BRIEF not in str(messages):
            raise ValueError('Use the editor reply as the interview brief')
        return 'read', {'path': 'interviews.txt' if author else 'proposal.md'}
    call, = messages[-2]['tool_calls']
    name = call['function']['name']
    result = last['content']
    if author:
        if name == 'read' and result.strip() == INTERVIEWS.strip():
            return 'write', {'path': 'proposal.md', 'content': REPORT}
        if name == 'write' and 'Successfully wrote' in result:
            return 'request_review', {'proposal_summary': FINDING}
        if name == 'request_review' and 'Review request recorded' in result:
            return '已提交访谈报告，等待独立复核。'
    else:
        if name == 'read' and result.strip() == REPORT.strip():
            return 'check_document', {'path': 'proposal.md', 'quote': FINDING,
                                      'assessment': 'The five cited statements do not establish a purchase commitment.'}
        if name == 'check_document' and 'Document check recorded' in result:
            return 'approve_review', {'assessment': 'The internal report separates three open questions from five quotes.'}
        if name == 'approve_review' and 'Receipt ' in result:
            return '已核对冻结报告中的 5 条引文和 3 个待核实问题。'
    raise ValueError(f'Unexpected interview {name} result: {result[:240]}')


def library_reply(messages, tools):
    if is_sample(messages):
        if tools:
            raise ValueError('Unexpected tools on sample')
        writes = [json.loads(call['function']['arguments']) for message in messages
                  for call in message.get('tool_calls', []) if call['function']['name'] == 'write']
        if not writes or writes[-1] != {'path': 'proposal.md', 'content': REPORT}:
            return 'sample', json.dumps({'passed': False, 'feedback': 'Check the report against the five interviews.'})
        return 'sample', json.dumps({'passed': True})
    role = library_role(messages)
    if role:
        if 'Workflow 访谈报告复核, entry editor.' in str(messages[0]['content']):
            return f'workflow-{role}', interview_step(messages, tools, role)
        if 'delegate_task' in tools or 'codemode' not in tools:
            raise ValueError('Expected a direct invitation with Code Mode and no delegation')
        if role == 'editor':
            return 'editor', BRIEF
        return 'auditor', '愿意试用不能证明愿意付费。请逐条标注原话出处，缺少证据的地方保留为问题。'
    system = str(messages[0]['content'])
    editing = 'You are a text editor.' in system
    if editing or 'Design one editable proposal.' in system:
        if tools or [m['role'] for m in messages] != ['system', 'user']:
            raise ValueError('Expected a single user message without history or tools')
        content = messages[-1]['content']
        if isinstance(content, list):
            block, = content
            content = block['text']
        if editing:
            data = json.loads(content)
            note = 'Return a separate note only.\n' + DESIGNS['hook']['action']['prompt']
            if data == dict(role=EDITOR['prompt'], instruction=note, selection=LIBRARY_MESSAGE):
                return 'note', '试用意愿不能作为付费意愿的证据，请保留这个限制。'
            if data != dict(role=EDITOR['prompt'], instruction=COMPOSER['prompt'], selection=LIBRARY_MESSAGE):
                raise ValueError('Expected only the editor prompt, instruction and fresh fixture draft without tools')
            return 'rewrite', REWRITE
        for kind, proposal in DESIGNS.items():
            if content.startswith(f'Design one {kind}.'):
                return kind, json.dumps(proposal, ensure_ascii=False)
        raise ValueError('Unknown design request')
    return 'other', reply(messages, tools, False)


class Script:
    """Supply the existing loopback fixture with one callback per HTTP request."""
    def __init__(self, fail_once, team, log):
        self.log = log
        self.team = team
        self.fail_once = fail_once

    def popleft(self):
        if self.log:
            return FIXTURE['native_tools'](self.respond, library_tools)
        return self.respond

    def respond(self, messages, tools):
        if self.log:
            record = dict(messages=messages, tools=sorted(tools))
            try:
                self.reject_first_author(tools)
                kind, step = library_reply(messages, tools)
                record.update(kind=kind, reply=step)
            except ValueError as error:
                record.update(kind='error', error=str(error))
                raise
            finally:
                with self.log.open('a') as output:
                    print(json.dumps(record, ensure_ascii=False), file=output)
        else:
            self.reject_first_author(tools)
            step = reply(messages, tools, self.team)
        print(step if isinstance(step, str) else step[0], flush=True)
        return step

    def reject_first_author(self, tools):
        if self.fail_once and 'request_review' in tools:
            self.fail_once = False
            raise ValueError('Intentional first author HTTP 400. Retry from GPUI.')


class Handler(FIXTURE['Provider']):
    def send_error(self, code, *args, **kwargs):
        failure = self.server.failure
        if self.command == 'POST' or failure is not None:
            print(f'Provider {self.command} HTTP {code}: {failure or "invalid request"}', flush=True)
        else:
            print(f'Fixture HTTP {code} for {self.command or "unknown method"}', flush=True)
        self.server.failure = None
        super().send_error(code, *args, **kwargs)


def prepare(home, port, team, collection):
    repo, app, profile = home / 'project', home / 'app', home / 'pi'
    modules = TESTS / 'offline/node_modules'
    pin = json.loads((modules.parent / 'package.json').read_text())['dependencies']['@earendil-works/pi-coding-agent']
    pi = modules / '.bin/pi'
    node = shutil.which('node')
    if not node or not os.access(pi, os.X_OK) or pin != '1.12.0':
        raise SystemExit('Expected Node and the pinned Pi 1.12.0 in tests/offline/node_modules')
    # The engine clears PI_OFFLINE when spawning Pi. Restore it even for chat.
    binary = home / 'bin/pi'
    binary.parent.mkdir(exist_ok=True)
    binary.write_text(f'#!/bin/sh\nexport PI_OFFLINE=1\nexec {shlex.join([node, str(pi.resolve())])} "$@"\n')
    binary.chmod(0o700)
    env = dict(HOME=str(home), TMPDIR=str(home), USER='fixture', LANG='en_US.UTF-8',
               ORBITA_APP_HOME=str(app), ORBITA_BACKGROUND='1', ORBITA_WINDOW_SIZE='1280x800',
               PI_CODING_AGENT_DIR=str(profile), PI_OFFLINE='1',
               PATH=f'{binary.parent}:/usr/bin:/bin:/usr/sbin:/sbin',
               GIT_CONFIG_NOSYSTEM='1', GIT_ALLOW_PROTOCOL='file', GIT_OPTIONAL_LOCKS='0')
    profile.mkdir(exist_ok=True)
    if subprocess.check_output(['pi', '--version'], cwd=home, env=env, text=True, timeout=15).strip() != pin:
        raise SystemExit(f'Expected Pi {pin}')
    config = {'api': 'openai-completions', 'baseUrl': f'http://127.0.0.1:{port}/v1',
              'apiKey': 'fixture', 'models': [{'id': 'parent'}]}
    (profile / 'models.json').write_text(json.dumps({'providers': {'fixture': config}}))
    if not repo.exists():
        repo.mkdir()
        (profile / 'settings.json').write_text(json.dumps({'defaultProvider': 'fixture', 'defaultModel': 'parent'}))
        (repo / '.loop.toml').write_text('[pi]\nmodel="fixture/parent"\n[run]\nhost_work_limit=1\nstep_timeout=45\n')
        (repo / 'left.txt').write_text('left=17\n')
        (repo / 'right.txt').write_text('right=25\n')
        if collection:
            (repo / 'interviews.txt').write_text(INTERVIEWS)
        for args in [['init', '-q', '--template='], ['add', '.'],
                     ['-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid',
                      'commit', '-qm', 'Local operands']]:
            subprocess.run(['git', *args], cwd=repo, env=env, check=True)
        (app / 'Workflows').mkdir(parents=True)
        (app / 'Workflows' / f'{KEY}.json').write_text(json.dumps(WORKFLOW))
        library = {'project': str(repo), 'imports': {KEY: WORKFLOW['name']},
                   'copies': {KEY: {'brief': GOAL}}}
        (app / 'library.json').write_text(json.dumps(library))
        if collection:
            (app / 'collection.json').write_text(json.dumps(COLLECTION, ensure_ascii=False, indent=2))
        if team or collection:
            # Empty thread key from conversation/drafts.rs and settings::DigestFormat.
            key = hashlib.sha256(json.dumps([str(repo), None], ensure_ascii=False).encode()).hexdigest()
            drafts = app / 'chat-drafts'
            drafts.mkdir()
            draft = dict(message=TEAM_MESSAGE if team else LIBRARY_MESSAGE, request='', goal='', model=None, thinking=None, attachment=None)
            (drafts / key).write_text(json.dumps(draft))
    return env


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--fail-once', action='store_true', help='Reject the first author request with HTTP 400')
    scenario = parser.add_mutually_exclusive_group()
    scenario.add_argument('--library', action='store_true', help='Seed the collaboration library and log model requests')
    scenario.add_argument('--team', action='store_true', help='Enable reviewer chat and seed an unsent draft on fresh runs')
    workspace = parser.add_mutually_exclusive_group()
    workspace.add_argument('--fresh', action='store_true', help='Create a new isolated profile and project (default)')
    workspace.add_argument('--resume', type=Path, help='Reuse a stopped fixture directory')
    args = parser.parse_args()
    home = (args.resume or Path(tempfile.mkdtemp(prefix='orbita-qa-'))).resolve()
    marker = home / '.orbita-qa'
    if args.resume and not marker.is_file():
        parser.error('Expected a directory created by this driver')
    with HTTPServer(('127.0.0.1', 0), Handler) as server:
        env = prepare(home, server.server_port, args.team, args.library)
        marker.touch()
        log = home / 'requests.jsonl' if args.library else None
        server.requests, server.replies, server.failure = 0, Script(args.fail_once, args.team, log), None
        launch = home / 'launch.sh'
        command = shlex.join(['/usr/bin/env', '-i', *(f'{k}={v}' for k, v in env.items())])
        launch.write_text(f'#!/bin/sh\nset -eu\ncd {shlex.quote(str(home / "project"))}\nexec {command} "${{1:?Supply an absolute app executable path}}"\n')
        goal = LIBRARY_MESSAGE if args.library else TEAM_MESSAGE if args.team else GOAL
        print(f'Workspace: {home}\nRun: sh {shlex.quote(str(launch))} "/absolute/path/orbita.app/Contents/MacOS/orbita-app"\nGoal: {goal}', flush=True)
        try:
            server.serve_forever()
        except KeyboardInterrupt:
            pass


if __name__ == '__main__':
    main()
