"""#4336: the complete okilum-shell-platform suite runs daily on a hosted Mac."""
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

import yaml

ROOT = Path(__file__).resolve().parents[2]
WORKFLOW = ROOT / '.github/workflows/macos-platform-nightly.yml'
SCRIPT = ROOT / 'scripts/ci/macos-platform-suite.sh'


class Workflow(unittest.TestCase):
    def setUp(self):
        self.workflow = yaml.safe_load(WORKFLOW.read_text())
        self.jobs = self.workflow['jobs']

    def test_daily_and_off_the_merge_path(self):
        self.assertEqual(set(self.workflow['on']), {'schedule', 'workflow_dispatch'})
        self.assertEqual(self.workflow['permissions'], {'contents': 'read', 'actions': 'read'})
        self.assertNotIn('secrets.', WORKFLOW.read_text())
        for tick in self.workflow['on']['schedule']:
            self.assertRegex(tick['cron'], r'^\d+ \d+ \* \* \*$')

    def test_a_failure_is_red_and_the_suite_is_complete(self):
        suite = self.jobs['suite']
        self.assertEqual(suite['name'], 'suite')
        self.assertNotIn('continue-on-error', WORKFLOW.read_text())
        self.assertIn('bash scripts/ci/macos-platform-suite.sh', [s.get('run') for s in suite['steps']])
        script = SCRIPT.read_text()
        self.assertIn('cargo test --locked -p okilum-shell-platform --lib -- --test-threads=1 2>&1', script)
        self.assertNotIn('--skip', script)

    def needed(self, event, runs, passed):
        """Runs the real step with a `gh` that answers from these values."""
        step = next(s for s in self.jobs['select']['steps'] if s.get('id') == 'passed')
        with tempfile.TemporaryDirectory() as tmp:
            gh, out = Path(tmp) / 'gh', Path(tmp) / 'out'
            gh.write_text('#!/bin/bash\ncase "$2" in\n'
                          f'  */jobs) echo {passed} ;;\n'
                          f'  *head_sha=abc\\&*) printf "%s\\n" {runs} ;;\n'
                          '  *) exit 1 ;;\nesac\n')
            gh.chmod(0o755)
            env = dict(os.environ, PATH=f'{tmp}:{os.environ["PATH"]}', GITHUB_OUTPUT=str(out),
                       GITHUB_EVENT_NAME=event, GITHUB_REPOSITORY='o/r', GITHUB_SHA='abc')
            subprocess.run(['bash', '-e', '-c', step['run']], env=env, check=True)
            return out.read_text().strip()

    def test_the_second_tick_only_retries(self):
        self.assertEqual(self.needed('schedule', '', 0), 'needed=true')
        self.assertEqual(self.needed('schedule', '7 8', 1), 'needed=false')
        # Green only because its Mac job was skipped.
        self.assertEqual(self.needed('schedule', '7', 0), 'needed=true')
        self.assertEqual(self.needed('workflow_dispatch', '7', 1), 'needed=true')


if __name__ == '__main__':
    unittest.main()
