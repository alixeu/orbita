import json
from pathlib import Path
import subprocess
import sys
import tempfile

root = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(root / 'tests/fixtures/workflow-pi'))
from provider import Provider, provider


class MeteredProvider(Provider):
    # The shared fixture omits usage. Add the OpenAI usage chunk before [DONE].
    def do_POST(self):
        write = self.wfile.write

        def metered(data):
            if data == b'data: [DONE]\n\n':
                chunk = {'id': 'chatcmpl-1', 'object': 'chat.completion.chunk',
                         'model': 'parent', 'choices': [],
                         'usage': {'prompt_tokens': 8, 'completion_tokens': 3, 'total_tokens': 11}}
                write(f'data: {json.dumps(chunk)}\n\n'.encode())
            return write(data)

        self.wfile.write = metered
        super().do_POST()


def respond(messages, tools):
    assert not tools, tools
    assert 'ReplyMarker' in str(messages) and 'QuestionMarker' in str(messages), messages
    assert 'ProjectSecret' not in str(messages), messages
    return 'AnswerMarker'


with tempfile.TemporaryDirectory() as temp:
    home = Path(temp).resolve()
    with provider(home, root / 'tests/offline/node_modules') as (env, server):
        env['ORBITA_REPLY_FIXTURE'] = str(home)
        server.RequestHandlerClass = MeteredProvider
        server.replies.append(respond)
        subprocess.run([sys.argv[1], '--ignored', '--exact', 'workflow::reply::tests::pinned_reply', '--nocapture'],
                       cwd=home, env=env, check=True, timeout=60)
        assert server.requests == 1
