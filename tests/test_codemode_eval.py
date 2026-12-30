"""Offline regression checks for codemode_eval.py. Requires the pinned Pi fixture."""
from collections import Counter
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

import codemode_eval as bench


class Evaluation(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.out = Path(temp.name)

    def invoke(self, *extra, success=True):
        args = [sys.executable, bench.__file__, '--out', str(self.out), '--case', 'dependent',
                '--seed', '712', '--mode', 'on', '--mode', 'direct', '--rounds', '4', *extra]
        result = subprocess.run(args, capture_output=True, text=True, timeout=90)
        self.assertEqual(result.returncode == 0, success, result.stdout + result.stderr)
        return result.stderr

    def test_fixtures(self):
        for case in bench.CASES:
            hashes, answers = set(), set()
            for seed in range(712, 716):
                fixture = bench.fixture(case, seed)
                self.assertEqual(fixture, bench.fixture(case, seed))
                files, paths, _ = fixture
                hashes.add(bench.digest(bench.compact(files)))
                answers.add(bench.expected(case, files, paths))
            self.assertEqual((len(hashes), len(answers)), (4, 4))

    def test_pinned_tool_exposure(self):
        contexts = []
        run = subprocess.run

        def capture(cmd, **kwargs):
            context = (kwargs.get('env') or {}).get('ORBITA_CONTEXT')
            if context:
                contexts.append(json.loads(Path(context).read_text()))
            return run(cmd, **kwargs)

        args = [bench.__file__, '--out', str(self.out), '--case', 'simple']
        with patch.object(sys, 'argv', args), patch.object(subprocess, 'run', capture):
            bench.main()
        self.assertEqual(len(contexts), 2)
        for context in contexts:
            self.assertEqual(set(context), {'root', 'agent_workflow', 'disable_evidence_tools', 'max_tool_calls'})
        report = json.loads((self.out / 'summary.json').read_text())
        self.assertEqual(report['modes'], ['direct', 'on'])
        for row in report['runs']:
            expected = ['read'] if row['mode'] == 'direct' else ['codemode', 'read']
            self.assertEqual(row['active_tools'], expected)
            requests = list((self.out / 'simple' / row['mode']).glob('*.request.json'))
            self.assertEqual(len(requests), 2)
            for path in requests:
                tools = json.loads(path.read_text())['tools']
                self.assertEqual(sorted(t['function']['name'] for t in tools), expected)

    def test_pinned_crossover_resume(self):
        self.invoke()
        summary = self.out / 'summary.json'
        saved = summary.read_bytes()
        report = json.loads(saved)
        self.assertEqual(report['outcomes'], {'both_correct': 4})
        self.assertEqual(Counter(tuple(p['order']) for p in report['pairs']),
                         {('on', 'direct'): 2, ('direct', 'on'): 2})
        for a, b in zip(report['runs'][::2], report['runs'][1::2]):
            for key in ('fixture_sha256', 'prompt_sha256', 'expected_sha256', 'actual_sha256'):
                self.assertEqual(a[key], b[key])
            for row in (a, b):
                self.assertEqual(row['read_count'], 5)
                self.assertEqual(row['validated_reads'], 5)
                self.assertEqual(row['missing_read_args'], 0)
                self.assertEqual(row['repeated_paths'], 0)
                self.assertEqual(row['duplicate_reads'], 0)
                self.assertEqual(row['nested_count'], 5 if row['mode'] == 'on' else 0)
                self.assertEqual(row['provider_requests'], 2 if row['mode'] == 'on' else 4)
        self.invoke('--resume')
        self.assertEqual(saved, summary.read_bytes())
        self.assertIn('identical manifest', self.invoke('--resume', '--seed', '999', success=False))
        self.assertIn('Existing experiment', self.invoke(success=False))
        path = self.out / 'round-1/dependent/on/metrics.json'
        row = json.loads(path.read_text())
        row['wall_ms'] = -1
        path.write_text(json.dumps(row))
        self.assertIn('Corrupt saved record', self.invoke('--resume', success=False))

    def test_failure_is_retained(self):
        args = [bench.__file__, '--out', str(self.out), '--case', 'simple', '--seed', '712']
        original = bench.script
        # The final read omits both fields. The malformed attempt must stay out of range counts.
        def duplicate(case, paths):
            return '''for (const args of [{offset:null,limit:null}, {offset:1}, {limit:null},
                         {offset:0}, {limit:"2"}, {offset:1,limit:2}]) {
                await tools.read({path:"label.txt", ...args});
            }
            try { await tools.read({}); } catch {}
            ''' + original(case, paths)
        with patch.object(sys, 'argv', args), patch.object(bench, 'script', duplicate):
            with self.assertRaisesRegex(SystemExit, 'Failed samples'):
                bench.main()
        summary = self.out / 'summary.json'
        saved = summary.read_bytes()
        report = json.loads(saved)
        self.assertEqual(report['outcomes'], {'regression': 1})
        row = report['runs'][1]
        self.assertEqual(row['duplicate_reads'], 5)
        self.assertEqual(row['repeated_paths'], 6)
        self.assertEqual(row['read_count'], 8)
        self.assertEqual(row['missing_read_args'], 1)
        self.assertEqual(row['validated_reads'], 7)
        self.assertNotIn('label.txt', saved.decode())
        self.assertEqual(report['by_case'][1]['failures'], {'AssertionError': 1})
        self.assertEqual(report['pairs'][0]['on_minus_direct'], {})
        with patch.object(sys, 'argv', args + ['--resume']):
            with self.assertRaisesRegex(SystemExit, 'Failed samples'):
                bench.main()
        self.assertEqual(saved, summary.read_bytes())


if __name__ == '__main__':
    unittest.main()
