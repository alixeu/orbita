"""Only execute the fixed test file and the assigned exact test names."""
import json
from pathlib import Path
import re
import subprocess
import sys
import time

role, = sys.argv[1:]
shards = json.loads(Path('shards.json').read_text())
names = shards[role]
args = ['node', '--test', '--test-reporter=./reporter.cjs']
if len(shards) > 1:
    args.append('--test-name-pattern=^(' + '|'.join(map(re.escape, names)) + ')$')
with Path(role + '.jsonl').open('xb') as report:
    start = time.monotonic()
    result = subprocess.run(args + ['tests/workflow-tools.cjs'], stdout=report, timeout=60)
    end = time.monotonic()
Path(role + '.time').write_text(json.dumps([start, end]))
result.check_returncode()
print('passed', role)
