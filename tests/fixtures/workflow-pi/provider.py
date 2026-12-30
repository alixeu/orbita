"""Scripted OpenAI chat completions over loopback, using the pinned Pi CLI."""
from collections import deque
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
from pathlib import Path
import subprocess
import threading
import time


NATIVE_TOOLS = {'read', 'write', 'edit', 'bash', 'grep', 'find', 'ls'}


def native_tools(callback, *names, model='parent'):
    """Expect exactly these native tools, or resolve the set from the messages."""
    def check(messages, tools):
        return callback(messages, tools)

    check.expected_native = names[0] if len(names) == 1 and callable(names[0]) else set(names)
    check.expected_model = model
    return check


class Provider(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        try:
            assert self.path == '/v1/chat/completions', self.path
            request = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
            assert request['stream'] is True
            # Inspect the entire wire request, including tool descriptions and resumed history.
            for marker in ('RAW_RULE_7421', 'RAW_FILENAME_815'):
                assert marker not in str(request), f'unfiltered nested result sent to model: {marker}'
            messages = request['messages']
            tools = {item['function']['name']: item['function']['parameters']
                     for item in request.get('tools', [])}
            assert len(tools) == len(request.get('tools', [])), 'Duplicate tool declarations'
            server = self.server
            server.requests += 1
            assert server.replies, f'unexpected Pi request {server.requests}: {str(messages[-1])[-500:]}'
            check = server.replies.popleft()
            model = getattr(check, 'expected_model', 'parent')
            assert request['model'] == model, (model, request['model'])
            expected = getattr(check, 'expected_native', None)
            if callable(expected):
                expected = expected(messages)
            if tools or expected is not None:
                expected = NATIVE_TOOLS if expected is None else expected
                assert NATIVE_TOOLS & tools.keys() == expected, (expected, tools.keys())
                assert 'codemode' in tools and 'tool_search' not in tools, tools.keys()
            reply = check(messages, tools)
            if isinstance(reply, str):
                delta, finish = {'content': reply}, 'stop'
            else:
                name, args = reply
                assert name in tools, (name, tools.keys())
                call = {'index': 0, 'id': f'call_{server.requests}', 'type': 'function',
                        'function': {'name': name, 'arguments': json.dumps(args)}}
                delta, finish = {'tool_calls': [call]}, 'tool_calls'
        except Exception as error:
            self.server.failure = self.server.failure or error
            self.send_error(400)
            return

        self.send_response(200)
        self.send_header('Content-Type', 'text/event-stream')
        self.end_headers()
        for body, reason in [({'role': 'assistant', **delta}, None), ({}, finish)]:
            event = {'id': f'chatcmpl-{server.requests}', 'object': 'chat.completion.chunk',
                     'model': request['model'], 'created': int(time.time()),
                     'choices': [{'index': 0, 'delta': body, 'finish_reason': reason}]}
            self.wfile.write(f'data: {json.dumps(event)}\n\n'.encode())
        self.wfile.write(b'data: [DONE]\n\n')


@contextmanager
def provider(home, modules):
    package = '@earendil-works/pi-coding-agent'
    tests = Path(__file__).resolve().parents[2]
    version = json.loads((tests / 'offline/package.json').read_text())['dependencies'][package]
    metadata = modules / package / 'package.json'
    pi = modules / '.bin/pi'
    if (not metadata.is_file() or json.loads(metadata.read_text())['version'] != version
            or not os.access(pi, os.X_OK)):
        raise SystemExit(f'UNAVAILABLE: expected {package}@{version} under {modules}')

    # No inherited provider credentials, profile, proxy, Git config or Node preload.
    profile = home / 'pi'
    profile.mkdir()
    env = dict(HOME=str(home), TMPDIR=str(home), PI_OFFLINE='1', USER='fixture',
               PI_CODING_AGENT_DIR=str(profile), LANG='en_US.UTF-8',
               PATH=str(modules / '.bin') + os.pathsep + os.environ['PATH'],
               GIT_CONFIG_NOSYSTEM='1', GIT_OPTIONAL_LOCKS='0', GIT_ALLOW_PROTOCOL='file')
    actual = subprocess.check_output(['pi', '--version'], cwd=home, env=env, text=True, timeout=15)
    if actual.strip() != version:
        raise SystemExit(f'UNAVAILABLE: Pi CLI {actual.strip()} does not match {version}')

    with HTTPServer(('127.0.0.1', 0), Provider) as server:
        config = {'api': 'openai-completions', 'baseUrl': f'http://127.0.0.1:{server.server_port}/v1',
                  'apiKey': 'fixture', 'models': [{'id': 'parent'}]}
        (profile / 'models.json').write_text(json.dumps({'providers': {'fixture': config}}))
        server.requests, server.replies, server.failure = 0, deque(), None
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield env, server
            assert not server.replies, f'{len(server.replies)} scripted Pi replies unused'
        finally:
            server.shutdown()
            thread.join()
            if server.failure:
                raise server.failure
