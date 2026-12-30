
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

from role_session_eval import archive, compare, corpus_files, summarize, usage


def event(kind, **data):
    return kind, dict(run_id='run', created_at=7, data=data)


def start(sid, role='research_lead', **kwargs):
    return event('pi_session', session_id=sid, role=role, **kwargs)


def response(cached, role='research_lead', **kwargs):
    u = dict(input=8, cacheRead=cached, cacheWrite=2, output=1)
    return event('pi_trace', type='message_end', loop_session_role=role, message=dict(role='assistant', usage=u), **kwargs)


TASK = dict(spec={'objective': '<secret>&'}, mode='brainstorming', phase='done', data={'research_base': 'sha'})


class ArchiveTest(unittest.TestCase):
    def test_resume_uses_session_identity(self):
        events = [start('a'), response(10, loop_session_id='a'), response(50, loop_session_id='a'),
                  start('a'), response(30, loop_session_id='a')]
        result = summarize(TASK, events, [])
        self.assertEqual(result['main']['physical_sessions'], 1)
        self.assertEqual(result['all']['starts'], 2)
        self.assertEqual(result['main']['first']['cache_rate'], 40 / 60)
        self.assertEqual(result['main']['resumed_first']['cache_rate'], 30 / 40)
        self.assertEqual(result['by_role'][0]['matched_usage']['receipts'], 3)

    def test_sessionless_receipts_are_not_attributed(self):
        role = 'web_researcher'
        single = summarize(TASK, [start('a', role), response(1, role)], [])
        self.assertEqual(single['web']['first']['receipts'], 0)
        events = [start('a', role), start('b', role), response(2, role), response(3, role)]
        old = summarize(TASK, events, [])
        self.assertEqual(old['web']['first']['receipts'], 0)
        self.assertIsNone(old['all']['first']['cache_rate'])
        self.assertEqual(old['usage']['receipts'], 2)
        for (_, row), sid in zip(events[2:], ('b', 'a')):
            row['data']['loop_session_id'] = sid
        new = summarize(TASK, events, [])
        self.assertEqual(new['web']['first']['receipts'], 2)
        self.assertIsNone(compare(old, new)['new_minus_old']['main.first.cache_rate'])

    def test_missing_usage_does_not_shift_first_request(self):
        first = response(10, loop_session_id='a')
        first[1]['data']['message']['usage'] = None
        compact = event('pi_trace', type='compaction_end', result={'usage': {'totalTokens': 15}})
        result = summarize(TASK, [start('a'), first, response(4, loop_session_id='a'), compact], [])
        self.assertIsNone(result['main']['first']['cache_rate'])
        self.assertEqual(result['usage']['tokens'], 30)
        self.assertEqual(result['usage']['partial'], 1)
        self.assertEqual(result['usage']['missing'], 1)
        self.assertEqual(usage([dict(input=0, output=0, cacheRead=0, cacheWrite=0, totalTokens=0)])['missing'], 1)

    def test_counts_distinct_submissions_and_current_document_checks(self):
        report = event('research_contribution', submission_id='s1', session_id='worker')
        follow_up = event('research_contribution', submission_id='s2', session_id='worker')
        task = dict(TASK, data=dict(research_base='sha', brainstorm_review={
            'status': 'verified', 'checks': [{'path': 'plan.md'}]}))
        stats = summarize(task, [report, report, follow_up, event('research_submission_rejected')], [])
        self.assertEqual(stats['quality']['submissions'], 2)
        self.assertEqual(stats['quality']['review_checks'], 1)

    def test_mismatched_session_role_does_not_claim_a_receipt(self):
        stats = summarize(TASK, [start('a'), response(5, 'verifier', loop_session_id='a')], [])
        self.assertEqual(stats['main']['first']['receipts'], 0)
        self.assertEqual(stats['usage']['receipts'], 1)

    def test_only_frozen_regular_files_are_materialized(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            out = root / 'copy'
            env = dict(HOME=tmp, PATH=os.environ['PATH'], GIT_CONFIG_NOSYSTEM='1')

            def git(*args):
                return subprocess.check_output(['git', *args], cwd=root, env=env, text=True).strip()

            git('init', '-q', '--template=')
            (root / 'docs').mkdir()
            (root / 'README.md').write_text('frozen')
            (root / '.loop.toml').write_text('private')
            (root / 'docs/a.md').write_text('original')
            git('add', '.')
            git('-c', 'user.name=Test', '-c', 'user.email=test@example.invalid', 'commit', '-qm', 'test')
            base = git('rev-parse', 'HEAD')
            (root / 'README.md').write_text('edited')
            self.assertEqual(corpus_files(root, base, env, out)[1], 2)
            self.assertEqual((out / 'README.md').read_text(), 'frozen')
            self.assertFalse((out / '.loop.toml').exists())
            (root / 'docs/b.md').symlink_to('../.loop.toml')
            git('add', 'docs')
            with self.assertRaises(ValueError):
                corpus_files(root, git('write-tree'), env)

    def test_markdown_and_comparison_guards(self):
        def record(label, value):
            return f'### {label}\n\n```json\n{json.dumps(value)}\n```\n\n'
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / 'case.md'
            document = '# Findings\n### 任务记录\n\n```json\n{}\n```\n'
            rows = [json.dumps(dict(kind=kind, **item)) for kind, item in [start('a'), response(0)]]
            body = (f'### 文档 · report.md\n\n````markdown\n{document}\n````\n\n'
                    + record('任务记录', TASK) + record('执行记录', [dict(started_at=1, finished_at=13)])
                    + '### 事件时间线\n\n```jsonl\n' + '\n'.join(rows) + '\n```\n')
            path.write_text(body)
            task, events, runs = archive(path)
            self.assertEqual(task['data'].pop('brainstorm_documents'), {'report.md': document})
            self.assertEqual(task, TASK)
            stats = summarize(task, events, runs)
            self.assertEqual(stats['wall_seconds'], 12)
            self.assertNotIn('secret', json.dumps(stats))
            with self.assertRaises(ValueError):
                compare(stats, dict(stats, spec_sha256='different'))
            path.write_text(body * 2)
            with self.assertRaises(ValueError):
                archive(path)


if __name__ == '__main__':
    unittest.main()
