"""Offline orbita Markdown archive comparison. See role-session-eval.md."""
import argparse
from collections import Counter, defaultdict
import hashlib
import json
from pathlib import Path
import re
import subprocess


def archive(path):
    tasks, events, runs, documents = [], [], [], {}
    label = None
    with path.open(encoding='utf-8') as stream:
        for line in stream:
            if line.startswith('### '):
                label = line[4:].rstrip('\n')
                continue
            opening = re.fullmatch(r'(`{3,})(\w+)\n', line)
            if not opening:
                continue
            fence, language = opening.groups()
            # Skip entire quoted messages, even if they contain archive headings.
            body = []
            for part in stream:
                if part.rstrip('\n') == fence:
                    break
                if language == 'jsonl' and label == '事件时间线':
                    event = json.loads(part)
                    events.append((event.pop('kind'), event))
                elif language in ('markdown', 'json'):
                    body.append(part)
            else:
                raise ValueError('Unclosed archive block')
            if language == 'markdown' and label and label.startswith('文档 · '):
                documents[label.removeprefix('文档 · ')] = ''.join(body).removesuffix('\n')
            elif language == 'json' and label == '任务记录':
                tasks.append(json.loads(''.join(body)))
            elif language == 'json' and label == '执行记录':
                runs.extend(json.loads(''.join(body)))
            label = None
    if len(tasks) != 1 or not events or tasks[0]['mode'] != 'brainstorming':
        raise ValueError('Expected a single brainstorming task with an event timeline')
    if documents:
        tasks[0]['data'].setdefault('brainstorm_documents', {}).update(documents)
    return tasks[0], events, runs


def digest(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True).encode()).hexdigest()


def corpus_files(source, base, env, repo=None):
    if not re.fullmatch('[0-9a-f]{40}', base):
        raise ValueError('Expected a frozen SHA-1 commit')

    def git(*args):
        return subprocess.check_output(['git', '--no-replace-objects', '-C', source, *args], env=env)

    blobs = {}
    tree = git('ls-tree', '-rz', base, '--', 'README.md', 'docs')
    for entry in tree.split(b'\0'):
        if not entry:
            continue
        meta, name = entry.decode().split('\t', 1)
        mode, kind, oid = meta.split()
        path = Path(name)
        if (kind != 'blob' or mode not in ('100644', '100755') or path.suffix not in ('.md', '.py')
                or path.is_absolute() or any(part.startswith('.') for part in path.parts)
                or path.name.lower() in ('agents.md', 'claude.md')):
            raise ValueError('Unexpected file in evaluation corpus')
        if repo is not None:
            target = repo / path
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(git('cat-file', 'blob', oid))
        blobs[name] = oid
    if 'README.md' not in blobs or len(blobs) < 2:
        raise ValueError('Expected README.md and docs/')
    return digest(blobs), len(blobs)


def usage(receipts):
    counts = Counter()
    for receipt in receipts:
        u = receipt or {}
        values = [u.get(k) for k in ('input', 'output', 'cacheRead', 'cacheWrite')]
        if (all(n is None for n in values) and u.get('totalTokens') is None) or (
                values == [0] * 4 and u.get('totalTokens') == 0):
            counts['missing'] += 1
            continue
        for key, value in zip(('input', 'output', 'cache_read', 'cache_write'), values):
            counts[key] += value or 0
        counts['tokens'] += u.get('totalTokens') or sum(n or 0 for n in values)
        if None in values:
            counts['partial'] += 1
        if None not in (values[0], values[2], values[3]):
            counts['cached'] += values[2]
            counts['prompt'] += values[0] + values[2] + values[3]
    result = {k: counts[k] for k in ('input', 'output', 'cache_read', 'cache_write', 'tokens', 'missing', 'partial')}
    return dict(result, receipts=len(receipts), cache_rate=(counts['cached'] / counts['prompt']
                                                         if counts['prompt'] else None))


def role_id(record):
    if record.get('role') == 'web_researcher':
        return 'web_researcher'
    if record.get('phase') == 'brainstorm_verify':
        return 'verifier'
    role = record.get('session_role') or record.get('role_id') or record['role']

    return role.replace('analyst-', 'researcher-', 1)


def quality(task, events):
    data = task['data']
    docs = data.get('brainstorm_documents') or {}
    manifest = json.loads(docs.get('loop-manifest.json', '{}'))
    review = data.get('brainstorm_review') or {}
    reports = {e['data']['submission_id'] for kind, e in events
               if kind == 'research_contribution' and e['data'].get('submission_id')}
    return dict(phase=task['phase'], review=review.get('status'),
                reviews=sum(k == 'brainstorm_review' for k, _ in events),
                failed_actions=sum(k == 'action_failed' for k, _ in events),
                documents=len(docs.keys() - {'loop-manifest.json'}),
                document_bytes=sum(len(v.encode()) for k, v in docs.items() if k != 'loop-manifest.json'),
                citations=len(manifest.get('citations', [])), submissions=len(reports),
                review_checks=len(review.get('checks') or []))


def summarize(task, events, runs):
    starts, receipts = [], []

    models = Counter()
    prompts = 0
    for kind, event in events:
        d = event['data']
        if kind == 'pi_session':
            starts.append(d)

        if kind != 'pi_trace':
            continue
        if d['type'] == 'loop_prompt_sent':
            prompts += 1
            models[d.get('loop_model') or 'unknown', d.get('loop_thinking') or 'default'] += 1
        if d['type'] == 'compaction_end':
            receipts.append((d.get('result') or {}).get('usage'))
        if d['type'] == 'message_end' and d['message']['role'] == 'assistant':
            receipts.append(d['message'].get('usage'))

    first, active = {}, {}
    per_start = defaultdict(list)
    index = -1
    for kind, event in events:
        d = event['data']
        run = event.get('run_id')
        if kind == 'pi_session':
            index += 1
            if d.get('session_id'):
                active[run, d['session_id'], role_id(d)] = index
        if kind != 'pi_trace' or d['type'] != 'message_end' or d['message']['role'] != 'assistant':
            continue
        sid = d.get('loop_session_id')
        role = d.get('loop_session_role')
        i = active.get((run, sid, role_id({'role': role}))) if sid and role else None
        if i is not None:
            first.setdefault(i, d['message'].get('usage'))
            per_start[i].append(d['message'].get('usage'))

    def sessions(indices):
        seen, resumed = set(), []
        for i in indices:
            d = starts[i]
            sid = role_id(d), d.get('session_file') or d['session_id']
            if sid in seen and i in first:
                resumed.append(first[i])
            seen.add(sid)
        return dict(starts=len(indices), physical_sessions=len(seen),
                    first=usage([first[i] for i in indices if i in first]), resumed_first=usage(resumed))

    web = [i for i, d in enumerate(starts) if d.get('phase') == 'web_research' or d.get('role') == 'web_researcher']
    roles = defaultdict(list)
    for i, d in enumerate(starts):
        roles[role_id(d)].append(i)
    by_role = []
    for i, (role, indices) in enumerate(roles.items(), 1):
        name = role if role in ('research_lead', 'verifier', 'web_researcher') else f'role-{i}'
        by_role.append(dict(role=name, **sessions(indices),
                            matched_usage=usage([u for j in indices for u in per_start[j]])))
    times = [e['created_at'] for _, e in events] + [r[k] for r in runs for k in ('started_at', 'finished_at') if r.get(k)]
    return dict(spec_sha256=digest(task['spec']), base=task['data'].get('research_base'),
                wall_seconds=max(times) - min(times), prompts=prompts,
                models=[dict(model=m, thinking=t, prompts=n) for (m, t), n in sorted(models.items())],
                all=sessions(range(len(starts))), main=sessions([i for i in range(len(starts)) if i not in web]),
                by_role=by_role,
                web=sessions(web), usage=usage(receipts), quality=quality(task, events))


def compare(old, new):
    if old['spec_sha256'] != new['spec_sha256']:
        raise ValueError('Different task specifications')
    def profile(report):
        return {(m['model'], m['thinking']) for m in report['models']}
    metrics = ('wall_seconds', 'all.starts', 'all.physical_sessions', 'usage.tokens', 'usage.cache_rate',
               'main.first.cache_rate', 'quality.submissions', 'quality.review_checks')
    delta = {}
    for name in metrics:
        a, b = old, new
        for field in name.split('.'):
            a, b = a[field], b[field]
        delta[name] = b - a if None not in (a, b) else None
    return dict(same_commit=bool(old['base'] and old['base'] == new['base']),
                same_model_set=bool(profile(old) and profile(old) == profile(new)),
                both_done=all(r['quality']['phase'] == 'done' for r in (old, new)), new_minus_old=delta)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('old', type=Path)
    parser.add_argument('new', type=Path, nargs='?')
    args = parser.parse_args()
    old = summarize(*archive(args.old))
    if args.new:
        new = summarize(*archive(args.new))
        print(json.dumps(dict(old=old, new=new, comparison=compare(old, new)), indent=2))
    else:
        print(json.dumps(old, indent=2))
