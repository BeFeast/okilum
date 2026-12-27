import importlib.util
import io
import json
import os
import sys
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

VERIFY_PATH = Path(__file__).resolve().parent / 'verify.py'
spec = importlib.util.spec_from_file_location('okilum_verify', VERIFY_PATH)
verify_mod = importlib.util.module_from_spec(spec)
spec.loader.exec_module(verify_mod)


class VerifyOutputTests(unittest.TestCase):
    def test_a_cli_step_may_change_only_its_folder_and_the_parents_made_for_it(self):
        root = Path('/r')
        allowed = root / 'state/okilum/registry'
        new, made, kept = {}, {'/r/state', '/r/state/okilum'}, {
            '/r/state', '/r/state/okilum', '/r/state/okilum/registry'}
        for path, before, expected in [
                ('state/okilum/registry/a.lock', kept, True),
                ('state/okilum', new, True), ('state/okilum', made, True),
                ('state', made, False), ('state/okilum', kept, False),
                ('state/okilum/history.json', new, False), ('vault/Note.md', new, False)]:
            with self.subTest(path=path, before=before):
                self.assertIs(verify_mod.may_change(root / path, allowed, before), expected)

    def test_pool_memory_reservation_default_and_override(self):
        with tempfile.TemporaryDirectory() as tmp:
            args = SimpleNamespace(scenario='reader-basic', output=Path(tmp),
                                   measure_incremental=False, live_cutover=False)
            for env, expected in [({}, '4'), ({'OKILUM_VERIFY_MEM_GB': '5'}, '5')]:
                with self.subTest(env=env), mock.patch.dict(os.environ, env, clear=True), \
                     mock.patch.object(verify_mod, 'capture', return_value='deadbeef'), \
                     mock.patch.object(verify_mod.subprocess, 'run',
                                       return_value=SimpleNamespace(returncode=0)) as run, \
                     redirect_stdout(io.StringIO()):
                    self.assertEqual(verify_mod.run_in_pool(args), 0)
                    cmd = run.call_args.args[0]
                    self.assertEqual(cmd[cmd.index('--mem') + 1], expected)
                    self.assertEqual(cmd[cmd.index('--timeout-minutes') + 1], '75')

    def test_pool_verify_redirects_to_log_and_caps_stdout_at_4kib(self):
        with tempfile.TemporaryDirectory() as tmp:
            out_dir = Path(tmp)
            (out_dir / 'result.json').write_text(json.dumps({
                'scenario': 'reader-basic',
                'host': 'okilum-dev',
                'passed': False,
                'verify_seconds': 12.3,
                'error': 'AssertionError: text not found',
            }))

            def fake_run(cmd, cwd=None, env=None, stdout=None, stderr=None):
                for i in range(1, 3000):
                    stdout.write(f'cargo build line {i} тест\n')
                stdout.flush()
                return type('Completed', (), {'returncode': 1})()

            buf = io.StringIO()
            with mock.patch.object(verify_mod, 'capture', return_value='deadbeef'), \
                 mock.patch.object(verify_mod.subprocess, 'run', side_effect=fake_run), \
                 mock.patch.dict(os.environ, {}, clear=False), \
                 mock.patch.object(sys, 'argv', ['verify.py', 'reader-basic', '--output', str(out_dir)]), \
                 redirect_stdout(buf):
                os.environ.pop('OKILUM_VERIFY_RAW_OUTPUT', None)
                # Ensure output check passes regardless of ~/work/qa-evidence
                with mock.patch.object(Path, 'is_relative_to', return_value=True):
                    rc = verify_mod.main()

            out = buf.getvalue()
            self.assertEqual(rc, 1)
            self.assertLessEqual(len(out.encode('utf-8')), 4096)
            self.assertIn('status=FAIL', out)
            self.assertIn('exit_code=1', out)
            self.assertIn('verify.log', out)
            self.assertIn('AssertionError: text not found', out)
            self.assertIn('cargo build line 2999', out)
            log_text = (out_dir / 'verify.log').read_text(encoding='utf-8')
            self.assertIn('cargo build line 1 ', log_text)
            self.assertIn('cargo build line 2999 ', log_text)

    def test_quit_stall_is_found_among_the_apps_events(self):
        stall = {'phase': 'quit_stalled', 'details': {'during': 'teardown', 'threads': []}}
        self.assertEqual(verify_mod.quit_stalls([{'phase': 'app_quit'}, stall, {}]), [stall])
        self.assertEqual(verify_mod.quit_stalls([{'phase': 'app_quit'}]), [])

    def test_forced_exit_fails_a_restart_and_keeps_its_trace(self):
        stall = {'phase': 'quit_stalled', 'details': {'during': 'teardown', 'threads': []}}
        check = {}
        with redirect_stdout(io.StringIO()) as out, \
             self.assertRaisesRegex(AssertionError, 'watchdog'):
            verify_mod.check_quit(verify_mod.FORCED_EXIT, [stall], check)
        self.assertEqual(check['quit_stalled'], [stall])
        self.assertIn('quit_stalled', out.getvalue())
        # The status is enough when the report itself was lost.
        with self.assertRaisesRegex(AssertionError, 'watchdog'):
            verify_mod.check_quit(verify_mod.FORCED_EXIT, [], {})
        with self.assertRaisesRegex(AssertionError, 'cleanly: 1'):
            verify_mod.check_quit(1, [], {})
        check = {}
        verify_mod.check_quit(0, [{'phase': 'app_quit'}], check)
        self.assertEqual(check, {})

    def test_forced_exit_status_matches_the_app(self):
        source = (VERIFY_PATH.parents[1]
                  / 'crates/okilum-shell-kit/src/quit_watchdog.rs').read_text(encoding='utf-8')
        self.assertIn(f'pub const FORCED_EXIT: i32 = {verify_mod.FORCED_EXIT};', source)

    def test_cleanup_error_after_success_fails_the_run(self):
        def cleanup_error(args, scenario, output, result):
            result['passed'] = True
            raise ConnectionAbortedError('rig cleanup failed')

        with tempfile.TemporaryDirectory() as tmp, redirect_stdout(io.StringIO()), \
             mock.patch.dict(sys.modules, yaml=mock.Mock()), \
             mock.patch.object(verify_mod, 'run', side_effect=cleanup_error):
            args = SimpleNamespace(output=Path(tmp), scenario='reader-basic', live_cutover=False)
            self.assertEqual(verify_mod.run_here(args), 1)
            result = json.loads((args.output / 'result.json').read_text())
            self.assertFalse(result['passed'])
            self.assertIn('rig cleanup failed', result['error'])

    def test_pass_summary_is_compact(self):
        with tempfile.TemporaryDirectory() as tmp:
            out_dir = Path(tmp)
            log_path = out_dir / 'verify.log'
            log_path.write_text('lots of build output\n' * 500, encoding='utf-8')
            (out_dir / 'result.json').write_text(json.dumps({
                'scenario': 'reader-basic',
                'host': 'okilum-dev',
                'passed': True,
                'verify_seconds': 7.1,
            }))
            summary = verify_mod.format_verify_summary('reader-basic', 0, 11.2, out_dir, log_path)
            self.assertLessEqual(len(summary.encode('utf-8')), 4096)
            self.assertIn('status=PASS', summary)
            self.assertIn('passed=True', summary)
            self.assertNotIn('lots of build output', summary)


if __name__ == '__main__':
    unittest.main()
