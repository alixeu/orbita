"""Measure Pi tool traffic on synthetic data. See codemode_eval.md."""
import argparse
from collections import Counter
import fcntl
import hashlib
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
from pathlib import Path
from statistics import median
import subprocess
import tempfile
import threading
import time

ROOT = Path(__file__).resolve().parents[1]
PIN = ROOT / 'tests/offline/node_modules/.bin/pi'
OUT = ROOT / 'target/orbita-integrated/bench'
CASES = ('simple', 'fan-in', 'dependent', 'needs-all')
MODES = ('direct', 'on')


def compact(value):
    return json.dumps(value, ensure_ascii=False, separators=(',', ':'))


def size(value):
    return len(compact(value).encode())


def digest(text):
    return hashlib.sha256(text.encode()).hexdigest()


def fixture(case, seed=None):
    prefix = '' if seed is None else f'{case}:{seed}:'
    if case == 'simple':
        label = 'blue-712' if seed is None else 'blue-' + digest(prefix)[:8]
        return {'label.txt': label}, ['label.txt'], 'Return the exact contents of label.txt.'
    if case == 'needs-all':
        data = {f'list{i}.txt': '\n'.join(digest(prefix + f'{i}-{j}')[:12] for j in range(48))
                for i in range(4)}
        return data, list(data), 'Return every line verbatim, joining files with a single newline.'
    files = {}
    for i in range(12):
        shift = 0 if seed is None else int(digest(prefix + str(i))[:8], 16) % 101
        files[f'part{i}.json'] = compact([
            {'id': f'{i}-{j}', 'score': (j * 43 + i + shift) % 101,
             'notes': digest(prefix + f'notes{i}-{j}')} for j in range(250)])
    prompt = 'Return ids with score 100 in file and row order, one per line.'
    if case == 'fan-in':
        return files, list(files), prompt
    index = 'index.json' if seed is None else f'index-{digest(prefix)[:8]}.json'
    parts = (['part7.json', 'part3.json', 'part9.json'] if seed is None else
             sorted(files, key=lambda name: digest(prefix + name))[:3])
    files.update({'start.json': compact({'next': index}), index: compact({'parts': parts})})
    return files, ['start.json'], 'Follow next then parts in their listed order. ' + prompt


def select(raw):
    return '\n'.join(row['id'] for part in raw for row in json.loads(part) if row['score'] == 100)


def expected(case, files, paths):
    if case == 'dependent':
        paths = json.loads(files[json.loads(files['start.json'])['next']])['parts']
    raw = [files[path] for path in paths]
    return select(raw) if case in ('dependent', 'fan-in') else '\n'.join(raw)


def script(case, paths):
    code = 'const read = path => tools.read({path});\n'
    if case == 'dependent':
        code += ('const start = JSON.parse(await read("start.json"));\n'
                 'const paths = JSON.parse(await read(start.next)).parts;\n')
    else:
        code += f'const paths = {compact(paths)};\n'
    code += 'const data = await Promise.all(paths.map(read));\n'
    if case in ('dependent', 'fan-in'):
        code += 'return data.flatMap(s => JSON.parse(s)).filter(r => r.score === 100).map(r => r.id).join("\\n");'
    else:
        code += 'return data.join("\\n");'
    return code


def plan(case, mode, paths, messages):
    results = {m['tool_call_id']: m['content'] for m in messages if m['role'] == 'tool'}
    if mode != 'direct':
        if results:
            header, marker, output = next(iter(results.values())).partition('Output:\n\n')
            assert marker and header.startswith('Script completed'), header[:500]
            return output
        return [('codemode', {'code': script(case, paths)})]
    calls = [call for m in messages for call in m.get('tool_calls', [])]
    data = [results[c['id']] for c in calls]
    if case == 'dependent' and data:
        if len(data) == 1:
            paths = [json.loads(data[0])['next']]
        elif len(data) == 2:
            paths = json.loads(data[1])['parts']
        else:
            return select(data[2:])
    elif data:
        return select(data) if case == 'fan-in' else '\n'.join(data)
    return [('read', {'path': path}) for path in paths]


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        server = self.server
        try:
            raw = self.rfile.read(int(self.headers['Content-Length']))
            now = time.perf_counter()
            req = json.loads(raw)
            assert self.path == '/v1/chat/completions' and req['stream']
            turn = len(server.rows) + 1
            (server.folder / f'{turn}.request.json').write_bytes(raw)
            messages = req['messages']
            tools = {item['function']['name'] for item in req['tools']}
            assert tools == ({'read'} if server.mode == 'direct' else {'read', 'codemode'}), tools
            results = {m['tool_call_id']: m['content'] for m in messages if m['role'] == 'tool'}
            fresh = [key for key in results if key not in server.seen]
            server.seen.update(results)
            server.rows.append(dict(request_bytes=len(raw), schemas_bytes=size(req['tools']),
                                    system_bytes=sum(size(m) for m in messages if m['role'] in ('system', 'developer')),
                                    new_result_bytes=sum(len(results[k].encode()) for k in fresh),
                                    history_result_bytes=sum(len(v.encode()) for v in results.values()),
                                    turnaround_ms=round((now - server.sent) * 1000, 3) if server.sent else None))
            reply = plan(server.case, server.mode, server.paths, messages)
            if isinstance(reply, str):
                delta, reason = {'content': reply}, 'stop'
            else:
                calls = [{'index': i, 'id': f'call_{turn}_{i}', 'type': 'function',
                          'function': {'name': name, 'arguments': compact(args)}}
                         for i, (name, args) in enumerate(reply)]
                delta, reason = {'tool_calls': calls}, 'tool_calls'
            body = ''
            for chunk, finish in [({'role': 'assistant', **delta}, None), ({}, reason)]:
                event = dict(id=f'chatcmpl-{turn}', object='chat.completion.chunk', model='bench',
                             created=int(time.time()), choices=[dict(index=0, delta=chunk, finish_reason=finish)])
                body += f'data: {compact(event)}\n\n'
            body = (body + 'data: [DONE]\n\n').encode()
            (server.folder / f'{turn}.response.sse').write_bytes(body)
            self.send_response(200)
            self.send_header('Content-Type', 'text/event-stream')
            self.end_headers()
            server.sent = time.perf_counter()
            self.wfile.write(body)
        except Exception as error:
            server.failure = error
            self.send_error(400)


ADAPTER = '''import {getDocsPath} from "@earendil-works/pi-coding-agent";
import {appendFileSync} from "node:fs";
export default function(pi) {
  const paths = new Set(PATHS);
  const seenPaths = new Set(), seenRanges = new Set();
  pi.on("tool_call", e => {
    if (e.toolName === "codemode") return;
    if (e.toolName === "read" && paths.has(e.input.path)) {
      // Pi has coerced numeric strings and omitted optional nulls at this point.
      const {path, offset = 1, limit} = e.input;
      const key = JSON.stringify([path, Math.max(1, offset), limit]);
      appendFileSync(LOG, JSON.stringify({repeat:seenPaths.has(path), duplicate:seenRanges.has(key)}) + "\\n");
      seenPaths.add(path);
      seenRanges.add(key);
      return;
    }
    return {block:true, reason:"Only listed fixture filenames are allowed."};
  });
  pi.on("before_agent_start", e => {
    Object.assign(e.systemPromptOptions.sections, {docs:"Use the supplied fixture only.", cwd:"/fixture"});
  });
  pi.on("session_start", () => {
    if (!pi.getCommands().some(c => c.name === "orbita-protocol"))
      throw new Error("Missing Orbita adapter");
    // Run after Orbita's session_start to isolate the benchmark's read-only tool sets.
    pi.setActiveTools(DIRECT ? ["read"] : ["read", "codemode"]);
    appendFileSync(LOG, JSON.stringify(pi.getActiveTools().sort()) + "\\n");
  });
  pi.on("before_provider_request", e => {
    const json = JSON.stringify(e.payload).replaceAll(getDocsPath() + "/codemode.md", "/fixture/docs/codemode.md");
    appendFileSync(LOG, JSON.stringify({bytes:Buffer.byteLength(json), at:Date.now()}) + "\\n");
    return JSON.parse(json);
  });
}
'''


def run(server, case, mode, live, folder, source, row):
    files, paths, question = fixture(case, row['seed'])
    answer = expected(case, files, paths)
    folder.mkdir(parents=True, exist_ok=True)
    server.paths, server.folder, server.case, server.mode = paths, folder, case, mode
    server.rows, server.seen, server.sent, server.failure = [], set(), None, None
    with tempfile.TemporaryDirectory() as tmp:
        home = Path(tmp)
        work = home / 'data'
        work.mkdir()
        for name, value in files.items():
            (work / name).write_text(value)
        log = home / 'sizes'
        adapter = home / 'adapter.ts'
        adapter.write_text(ADAPTER.replace('DIRECT', compact(mode == 'direct')).replace('PATHS', compact(list(files)))
                           .replace('LOG', compact(str(log))))
        env = None
        if not live:
            env = dict(HOME=tmp, TMPDIR=tmp, PI_OFFLINE='1', USER='fixture', PI_CODING_AGENT_DIR=tmp,
                       PATH=os.environ['PATH'], LANG='en_US.UTF-8')
            config = dict(api='openai-completions', baseUrl=f'http://127.0.0.1:{server.server_port}/v1',
                          apiKey='fixture', models=[dict(id='bench', contextWindow=500000)])
            (home / 'models.json').write_text(compact({'providers': {'fixture': config}}))
        context = home / 'context.json'
        context.write_text(compact(dict(root=str(work), agent_workflow=True,
                                        disable_evidence_tools=True, max_tool_calls=64)))
        env = dict(os.environ if live else env, ORBITA_CONTEXT=str(context))
        product = home / 'pi-tools.ts'
        product.write_bytes(source)
        prompt = f'Read these files (listed in output order): {", ".join(paths)}. {question} Use exact relative filenames. Output only the answer.'
        cmd = ['pi' if live else str(PIN), '--mode', 'json', '--print', '--no-session', '--no-mcp',
               '--no-extensions', '--no-context-files', '--no-skills', '--no-prompt-templates', '--no-themes',
               '-e', str(product), '-e', str(adapter), '--tools', 'read' if mode == 'direct' else 'read,codemode',
               '--no-approve', *(('--thinking', 'low') if live else ()),
               '--model', live or 'fixture/bench', prompt]
        start = time.perf_counter()
        row.update(fixture_sha256=digest(compact(files)), prompt_sha256=digest(prompt),
                   expected_sha256=digest(answer), expected_bytes=len(answer.encode()),
                   expected_lines=len(answer.splitlines()))
        try:
            result = subprocess.run(cmd, cwd=work, env=env, text=True, capture_output=True, timeout=240)
            stdout = result.stdout
            row['exit_code'] = result.returncode
        except subprocess.TimeoutExpired as exc:
            stdout = (exc.stdout or b'').decode(errors='replace')
            row['error'] = 'timeout'
        elapsed = round((time.perf_counter() - start) * 1000, 3)
        events = []
        for line in stdout.splitlines():
            if line.startswith('{'):
                try:
                    events.append(json.loads(line))
                except json.JSONDecodeError:
                    row.setdefault('error', 'invalid_event')
        messages = [e['message'] for e in events if e['type'] == 'message_end' and e['message']['role'] == 'assistant']
        final = messages[-1] if messages else {}
        output = ''.join(c['text'] for c in final.get('content', []) if c['type'] == 'text').strip('\n')
        calls = [c['name'] for m in messages for c in m['content'] if c['type'] == 'toolCall']
        records = [json.loads(line) for line in log.read_text().splitlines()] if log.exists() else []
        requests = [r for r in records if isinstance(r, dict) and 'bytes' in r]
        validated = [r for r in records if isinstance(r, dict) and 'duplicate' in r]
        sizes = [r['bytes'] for r in requests]
        tools = next((r for r in records if isinstance(r, list)), [])
        starts = [e for e in events if e['type'] == 'tool_execution_start']
        nested = [e['toolName'] for e in starts if e.get('parentToolCallId')]
        reads = [e.get('args') for e in starts if e['toolName'] == 'read']
        missing = sum(not isinstance(a, dict) or not a.get('path') for a in reads)
        usage = [m.get('usage') for m in messages]
        totals = {}
        for key in ('input', 'output', 'cacheRead', 'cacheWrite', 'totalTokens'):
            values = [u.get(key) for u in usage if u]
            totals[key] = sum(values) if messages and len(values) == len(messages) and None not in values else None
        fresh, history = [], []
        total = errors = 0
        for event in events:
            if event['type'] == 'message_end' and event['message']['role'] == 'toolResult':
                errors += event['message'].get('isError', False)
                total += len('\n'.join(c['text'] for c in event['message']['content'] if c['type'] == 'text').encode())
            if event['type'] == 'message_start' and event['message']['role'] == 'assistant':
                fresh.append(total - (history[-1] if history else 0))
                history.append(total)
        lines, wanted = Counter(output.splitlines()), Counter(answer.splitlines())
        row.update(calls=calls, nested_calls=nested, nested_count=len(nested),
                   read_count=len(reads), missing_read_args=missing, validated_reads=len(validated),
                   repeated_paths=sum(r['repeat'] for r in validated),
                   duplicate_reads=sum(r['duplicate'] for r in validated),
                   tool_errors=errors, nested_errors=sum(bool(e.get('isError')) for e in events
                       if e['type'] == 'tool_execution_end' and e.get('parentToolCallId')),
                   tool_result_fresh_bytes=fresh, tool_result_history_bytes=history,
                   tool_result_total_bytes=total, tool_result_cumulative_bytes=sum(history),
                   wall_ms=elapsed, payload_bytes=sizes, provider_requests=len(sizes),
                   request_at_ms=[r['at'] for r in requests], active_tools=tools,
                   assistant_turns=len(messages), reported_usage=usage, usage=totals,
                   initial_bytes=sizes[0] if sizes else None, cumulative_bytes=sum(sizes),
                   stop_reason=final.get('stopReason'), actual_sha256=digest(output),
                   actual_bytes=len(output.encode()), actual_lines=sum(lines.values()),
                   missing_lines=sum((wanted - lines).values()), extra_lines=sum((lines - wanted).values()))
        if server.failure:
            raise server.failure
        if row.get('exit_code') != 0:
            row.setdefault('error', 'pi_failed')
        elif final.get('stopReason') != 'stop':
            row.setdefault('error', 'incomplete')
        elif not sizes or set(tools) != ({'read'} if mode == 'direct' else {'read', 'codemode'}):
            row.setdefault('error', 'instrumentation')
        elif output != answer:
            row.setdefault('error', 'answer_mismatch')
        if not live:
            rows = server.rows
            assert len(rows) == len(sizes) == (4 if case == 'dependent' and mode == 'direct' else 2)
            assert len(calls) == (1 if mode != 'direct' else 5 if case == 'dependent' else len(paths))
            assert [r['request_bytes'] for r in rows] == sizes
            assert [r['new_result_bytes'] for r in rows] == fresh, (fresh, rows)
            assert len(nested) == (0 if mode == 'direct' else 5 if case == 'dependent' else len(paths)), nested
            row.update(turns=rows, roundtrips=len(rows), initial_bytes=rows[0]['request_bytes'],
                       incremental_bytes=rows[-1]['request_bytes'] - rows[0]['request_bytes'],
                       cumulative_bytes=sum(r['request_bytes'] for r in rows),
                       result_bytes=sum(r['new_result_bytes'] for r in rows))
            assert len(reads) == (5 if case == 'dependent' else len(paths)), (len(reads), starts[:1])
            assert len(validated) == len(reads) and not missing
            assert not row['duplicate_reads'] and not errors and not row['nested_errors']
        row['correct'] = 'error' not in row


def summarize(rows):
    groups = {}
    pairs = {}
    for r in rows:
        groups.setdefault((r['case'], r['mode']), []).append(r)
        pairs.setdefault((r['case'], r['seed']), {})[r['mode']] = r
    stats = []
    for (case, mode), samples in groups.items():
        fields = ('provider_requests', 'wall_ms', 'cumulative_bytes', 'tool_result_total_bytes',
                  'read_count', 'missing_read_args', 'validated_reads', 'repeated_paths',
                  'duplicate_reads', 'tool_errors', 'nested_errors', 'actual_bytes')
        medians = {}
        for key in fields + ('input', 'output', 'cacheRead', 'cacheWrite', 'totalTokens'):
            values = [s.get(key, s.get('usage', {}).get(key)) for s in samples]
            known = [v for v in values if v is not None]
            medians[key] = dict(n=len(known), median=median(known) if known else None)
        stats.append(dict(case=case, mode=mode, n=len(samples), correct=sum(s['correct'] for s in samples),
                          failures=Counter(s['error'] for s in samples if 'error' in s), metrics=medians))
    comparisons = []
    for (case, seed), pair in pairs.items():
        if not {'direct', 'on'} <= pair.keys():
            continue
        a, b = pair['direct'], pair['on']
        outcome = {(True, True): 'both_correct', (False, False): 'both_failed',
                   (True, False): 'regression', (False, True): 'improvement'}[a['correct'], b['correct']]
        delta = {}
        if outcome == 'both_correct':
            for key in ('wall_ms', 'provider_requests', 'cumulative_bytes', 'duplicate_reads',
                        'read_count', 'missing_read_args', 'validated_reads', 'repeated_paths',
                        'tool_result_total_bytes', 'tool_errors', 'nested_errors'):
                delta[key] = b[key] - a[key]
            for key in ('input', 'output', 'cacheRead', 'cacheWrite', 'totalTokens'):
                if a['usage'][key] is not None and b['usage'][key] is not None:
                    delta[key] = b['usage'][key] - a['usage'][key]
        comparisons.append(dict(case=case, seed=seed, order=list(pair), outcome=outcome, on_minus_direct=delta))
    return dict(by_case=stats, pairs=comparisons, outcomes=Counter(p['outcome'] for p in comparisons))


def save(path, data):
    tmp = path.with_suffix('.tmp')
    tmp.write_text(json.dumps(data, indent=2) + '\n')
    tmp.replace(path)


def execute(args, out, server, version):
    source = args.adapter.read_bytes()
    modes = args.mode or list(MODES)
    cases = args.case or list(CASES)
    config = dict(pi=version, model=args.live or 'fixture/bench', live=bool(args.live),
                  cases=cases, modes=modes, seed=args.seed, rounds=args.rounds,
                  adapter_sha256=hashlib.sha256(source).hexdigest(),
                  runner_sha256=hashlib.sha256(Path(__file__).read_bytes()).hexdigest())
    manifest = out / 'manifest.json'
    if args.resume:
        if not manifest.exists() or json.loads(manifest.read_text()) != config:
            raise SystemExit('Resume requires an identical manifest, adapter and runner')
    elif manifest.exists() and (args.seed is not None or args.rounds > 1 or args.out or
                                json.loads(manifest.read_text()).get('seed') is not None):
        raise SystemExit('Existing experiment. Use --resume or a fresh --out')
    else:
        save(manifest, config)
    rows = []
    print('seed case mode correct requests payload_bytes wall_ms error', flush=True)
    for i in range(args.rounds):
        seed = args.seed + i if args.seed is not None else None
        for j, case in enumerate(cases):
            order = modes[::-1] if args.rounds > 1 and (i + j) % 2 else modes
            for position, mode in enumerate(order):
                root = out / f'round-{i+1}' if args.rounds > 1 else out
                folder = root / case / mode
                path = folder / 'metrics.json'
                identity = dict(case=case, mode=mode, seed=seed, round=i+1, position=position+1,
                                order=order, model=config['model'], thinking='low' if args.live else 'fixture',
                                adapter_sha256=config['adapter_sha256'], experiment_sha256=digest(compact(config)))
                if args.resume and path.exists():
                    row = json.loads(path.read_text())
                    if row.pop('record_sha256', None) != digest(compact(row)):
                        raise SystemExit(f'Corrupt saved record {path}')
                    row['record_sha256'] = digest(compact(row))
                    if any(row.get(k) != v for k, v in identity.items()) or type(row.get('correct')) is not bool:
                        raise SystemExit(f'Invalid saved record {path}')
                else:
                    row = dict(identity, correct=False, started_ms=time.time_ns() // 1000000)
                    try:
                        run(server, case, mode, args.live, folder, source, row)
                    except Exception as exc:
                        row.setdefault('error', type(exc).__name__)
                        if not args.live:
                            print(repr(exc)[:500], flush=True)
                    row['finished_ms'] = time.time_ns() // 1000000
                    row['record_sha256'] = digest(compact(row))
                    save(path, row)
                rows.append(row)
                save(out / 'summary.json', dict(**config, runs=rows, planned=args.rounds*len(cases)*len(modes),
                                                **summarize(rows)))
                print(seed, case, mode, row['correct'], row.get('provider_requests'), row.get('cumulative_bytes'),
                      row.get('wall_ms'), row.get('error', '-'), flush=True)
    if not all(row['correct'] for row in rows):
        raise SystemExit('Failed samples, see summary.json')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--live', metavar='PROVIDER/MODEL', help='Send synthetic tasks to this configured Pi model')
    parser.add_argument('--mode', choices=MODES, action='append', help='Repeat to set initial mode order')
    parser.add_argument('--out', type=Path)
    parser.add_argument('--case', choices=CASES, action='append')
    parser.add_argument('--rounds', type=int, default=1)
    parser.add_argument('--seed', type=int)
    parser.add_argument('--adapter', type=Path, default=ROOT / 'assets/pi-tools.ts')
    parser.add_argument('--resume', action='store_true')
    args = parser.parse_args()
    if args.rounds != 1 and args.rounds < 3:
        parser.error('Use one trial or at least three rounds')
    if args.rounds > 1 and args.seed is None:
        args.seed = 0
    for values in (args.mode, args.case):
        if values and len(set(values)) != len(values):
            parser.error('Cases and modes must be unique')
    if not args.live and not PIN.exists():
        parser.error('Install the offline fixture with npm ci --prefix tests/offline')
    with tempfile.TemporaryDirectory() as tmp:
        env = None if args.live else dict(PATH=os.environ['PATH'], HOME=tmp, PI_OFFLINE='1', PI_CODING_AGENT_DIR=tmp)
        version = subprocess.check_output(['pi' if args.live else str(PIN), '--version'], text=True,
                                          cwd=tmp, env=env).strip()
    if version != '1.12.0':
        parser.error(f'Expected Pi 1.12.0, got {version}')
    out = args.out or OUT / ('live' if args.live else 'loopback')
    out.mkdir(parents=True, exist_ok=True)
    with (out / '.lock').open('w') as lock, HTTPServer(('127.0.0.1', 0), Handler) as server:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            execute(args, out, server, version)
        finally:
            server.shutdown()
            thread.join()


if __name__ == '__main__':
    main()
