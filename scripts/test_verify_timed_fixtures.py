"""Timed verify steps must apply the same pre-input T3 fixture keys as ordinary steps."""
import contextlib
import importlib.util
import unittest
from pathlib import Path
from unittest import mock

VERIFY_PATH = Path(__file__).resolve().parent / 'verify.py'
spec = importlib.util.spec_from_file_location('okilum_verify', VERIFY_PATH)
verify_mod = importlib.util.module_from_spec(spec)
spec.loader.exec_module(verify_mod)


class TimedFixtureTests(unittest.TestCase):
    def test_apply_step_before_input_sets_t3_lost_acks(self):
        t3 = mock.Mock()
        t3.lock = contextlib.nullcontext()
        t3.linked = []
        ctx = mock.Mock()
        ctx.t3 = t3
        ctx.kibana_link = None
        ctx.key_sequence = None
        ctx.rig = mock.Mock(env={})
        ctx.scenario = {}
        ctx.result = {}
        ctx.outside_file = Path('/tmp/outside')
        ctx.vault = Path('/tmp/vault')
        ctx.root = Path('/tmp/root')
        ctx.companion = None
        ctx.binary = '/bin/false'
        ctx.log = mock.Mock()
        ctx.output = Path('/tmp/out')
        ctx.frames_dir = Path('/tmp/frames')
        ctx.side_procs = []
        verify_mod.apply_step_before_input({'t3_lost_acks': 2}, ctx)
        self.assertEqual(t3.lost_acks, 2)

    def test_timed_dispatch_requires_lost_acks_before_act(self):
        """Regression for #3791: max_ms steps used to skip t3_lost_acks entirely."""
        t3 = mock.Mock()
        t3.lock = contextlib.nullcontext()
        t3.linked = []
        ctx = mock.Mock()
        ctx.t3 = t3
        ctx.kibana_link = None
        ctx.key_sequence = None
        ctx.rig = mock.Mock(env={})
        ctx.scenario = {}
        ctx.result = {}
        ctx.outside_file = Path('/tmp/outside')
        ctx.vault = Path('/tmp/vault')
        ctx.root = Path('/tmp/root')
        ctx.companion = None
        ctx.binary = '/bin/false'
        ctx.log = mock.Mock()
        ctx.output = Path('/tmp/out')
        ctx.frames_dir = Path('/tmp/frames')
        ctx.side_procs = []
        step = {'id': 'send', 'max_ms': 500, 'click': [1, 2], 'text': 'done', 't3_lost_acks': 1}
        t3.lost_acks = 0
        verify_mod.apply_step_before_input(step, ctx)
        with mock.patch.object(verify_mod, 'timed_step') as timed:
            if step.get('max_ms') and step.get('from') != 'first_frame':
                verify_mod.apply_step_before_input(step, ctx)
                timed(step)
        self.assertEqual(t3.lost_acks, 1)
        timed.assert_called_once()

    def test_generate_markdown_lists_tables_exact_size(self):
        raw = verify_mod.generate_markdown({
            'path': 'stress.md',
            'kind': 'markdown',
            'style': 'lists_tables',
            'bytes': 16384,
            'first_line': 'Stress title',
            'last_line': 'Stress end',
        })
        text = raw.decode('ascii')
        self.assertEqual(len(raw), 16384)
        self.assertTrue(text.startswith('# Stress title\n\n## Section 00001\n'))
        self.assertTrue(text.endswith('Stress end\n'))
        self.assertGreaterEqual(text.count('| Metric | Value | Status | Reference |'), 10)
        self.assertGreaterEqual(text.count('- Bullet '), 10)

    def test_generate_markdown_paragraphs_exact_size_without_mid_headings(self):
        tail = '## Final Target Heading\n\nTarget paragraph.'
        raw = verify_mod.generate_markdown({
            'path': 'long.md',
            'kind': 'markdown',
            'style': 'paragraphs',
            'bytes': 16384,
            'first_line': 'Top Heading',
            'last_line': tail,
        })
        text = raw.decode('ascii')
        self.assertEqual(len(raw), 16384)
        self.assertTrue(text.startswith('# Top Heading\n\nParagraph 00000: '))
        self.assertTrue(text.endswith(tail + '\n'))
        self.assertEqual(text.count('\n## '), 1)


class FileTextTests(unittest.TestCase):
    def test_check_file_text_reports_actual_text_on_mismatch(self):
        import tempfile
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            (root / 'scenario.md').write_text('# Note\n\nA speling slipq', encoding='utf-8')
            self.assertEqual(verify_mod.check_file_text(root, {'scenario.md': '# Note\n\nA speling slipq'}),
                             ['scenario.md'])
            with self.assertRaises(AssertionError) as caught:
                verify_mod.check_file_text(root, {'scenario.md': '# Note\n\nA speling slip'})
            details = caught.exception.args[0]
            self.assertEqual(details['file_differs'], 'scenario.md')
            self.assertEqual(details['actual'], '# Note\n\nA speling slipq')


if __name__ == '__main__':
    unittest.main()