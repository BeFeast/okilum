"""Execute the actual shared routing and aggregation shells, including absence controls."""
import itertools
import os
from pathlib import Path
import re
import subprocess
import tempfile
import time
import unittest
import yaml

ROOT = Path(__file__).resolve().parents[2]
WORKFLOW = (ROOT / '.forgejo/workflows/ci.yml').read_text()


def block(name):
    return re.search(rf'^  {name}:\n(.*?)(?=^  [\w-]+:|\Z)', WORKFLOW, re.M | re.S)[1]


def script(name):
    text = block(name).split('        run: |\n', 1)[1]
    return '\n'.join(line[10:] if line.startswith('          ') else line for line in text.splitlines())


def execute(name, env):
    with tempfile.TemporaryDirectory() as directory:
        output = Path(directory) / 'outputs'
        result = subprocess.run(['bash', '-c', script(name)], text=True,
            capture_output=True, timeout=5,
            env=dict(os.environ, GITHUB_OUTPUT=str(output), **env))
        outputs = dict(line.split('=', 1) for line in output.read_text().splitlines()) if output.exists() else {}
        return result.returncode, outputs


class SharedLaneTests(unittest.TestCase):
    def test_selector_matrix_runs_actual_inline_policy(self):
        # Hosted is the only shared lane since Okilum left baldr (14.11); untrusted
        # code selects nothing. The measurement switch is unchanged.
        for setting, event, trusted in itertools.product(('', 'local', 'hosted', 'measure'),
                                                        ('push', 'pull_request', 'schedule'), ('true', 'false')):
            env = dict(SHARED_LANE=setting, EVENT=event, TRUSTED=trusted,
                       MEASURE_UNTIL=str(int(time.time())+3600), MEASURE_FIRST_RUN='100', RUN_NUMBER='100')
            code, outputs = execute('shared-select', env)
            eligible = trusted == 'true' and event in ('push', 'pull_request')
            with self.subTest(setting=setting, event=event, trusted=trusted):
                self.assertEqual(code, 0)
                self.assertEqual(outputs['lane'], 'hosted' if trusted == 'true' else 'none')
                self.assertEqual(outputs['measure'], str(eligible and setting == 'measure').lower())

    def test_measurement_expires_and_is_bounded_to_at_most_ten_run_numbers(self):
        base = dict(SHARED_LANE='measure', EVENT='pull_request', TRUSTED='true',
                    MEASURE_UNTIL=str(int(time.time())+3600), MEASURE_FIRST_RUN='100', RUN_NUMBER='100')
        for run in range(98, 113):
            _, output = execute('shared-select', dict(base, RUN_NUMBER=str(run)))
            self.assertEqual(output['measure'], str(100 <= run < 110).lower())
            self.assertEqual(output['lane'], 'hosted')
        for key, value in [('MEASURE_UNTIL', ''), ('MEASURE_UNTIL', 'invalid'),
                           ('MEASURE_UNTIL', str(int(time.time())-1)),
                           ('MEASURE_UNTIL', str(int(time.time())+90000)),
                           ('MEASURE_FIRST_RUN', ''), ('RUN_NUMBER', '')]:
            _, output = execute('shared-select', dict(base, **{key: value}))
            self.assertEqual(output, {'lane': 'hosted', 'measure': 'false'})

    def test_aggregate_requires_exact_hosted_success(self):
        states = ('success', 'failure', 'skipped', 'cancelled', '')
        for lane, hosted, result in itertools.product(('local', 'hosted', 'none', ''), states, states):
            env = dict(SELECTION='success', LANE=lane, HOSTED_JOB=hosted, HOSTED_RESULT=result)
            code, _ = execute('shared', env)
            expected = lane == 'hosted' and hosted == result == 'success'
            self.assertEqual(code == 0, expected, env)
        for selection in states[1:]:
            self.assertNotEqual(execute('shared', dict(SELECTION=selection, LANE='hosted',
                HOSTED_JOB='success', HOSTED_RESULT='success'))[0], 0)

    def test_measurement_and_activation_execute_identical_bridge_jobs(self):
        # Separate jobs keep an independent measurement outside required needs.
        # Everything except the mutually exclusive condition must stay identical.
        def execution(name):
            return '\n'.join(line for line in block(name).splitlines()
                             if not line.startswith('    if:'))
        self.assertEqual(execution('shared-github'), execution('shared-measure'))

    def test_no_local_compile_lane_remains(self):
        # Okilum left baldr's heavy runner (Oleg 14.11): the daily full set has no
        # local shared or Linux lane; both gates run on GitHub's hosted runners.
        jobs = yaml.safe_load(WORKFLOW)['jobs']
        self.assertNotIn('shared-local', jobs)
        self.assertNotIn('linux-local', jobs)
        self.assertEqual(jobs['linux']['needs'], ['linux-github'])
        self.assertEqual(jobs['main-health']['needs'], ['linux-github'])

    def test_wiring_and_public_runner_isolation(self):
        self.assertEqual(WORKFLOW.count('vars.OKILUM_SHARED_LANE'), 1)
        self.assertNotIn('checkout', block('shared-select'))
        self.assertIn("if: needs.shared-select.outputs.lane == 'hosted'", block('shared-github'))
        self.assertIn("if: needs.shared-select.outputs.measure == 'true'", block('shared-measure'))
        self.assertNotIn('shared-measure', block('shared'))
        self.assertIn('needs: [shared-select, shared-github]', block('shared'))
        self.assertIn('needs: [shared, macos]', block('check'))
        self.assertIn('github.event.pull_request.head.sha || github.sha', block('shared-github'))
        hosted = (ROOT / '.github/workflows/forgejo-shared.yml').read_text()
        self.assertIn('runs-on: ubuntu-24.04', hosted)
        self.assertIn("branches: ['forgejo-shared-pr/**']", hosted)
        self.assertIn('tini -s -- bash scripts/ci/check-shared.sh', hosted)
        for secret in ('${{ secrets.', 'SCCACHE_ENDPOINT', 'AWS_ACCESS_KEY_ID', 'OKILUM_GITHUB_APP_KEY'):
            self.assertNotIn(secret, hosted)
        self.assertNotIn('actions/cache/save', hosted)
        self.assertNotIn('workflow_dispatch', hosted)

    def test_hosted_shared_and_linux_lanes_reclaim_runner_disk_before_builds(self):
        # Nightly #4016 (run 43456): both forgejo-shared and forgejo-linux
        # linux-checks (checks) crashed with ENOSPC on ubuntu-24.04 because
        # unused preinstalled SDKs were not removed before full workspace builds.
        targets = (
            ('.github/workflows/forgejo-shared.yml', 'shared', 'Run every shared suite'),
            ('.github/workflows/forgejo-linux.yml', 'linux-checks', 'Run full Linux gate'),
        )
        required_paths = (
            '/usr/local/lib/android',
            '/usr/share/dotnet',
            '/opt/hostedtoolcache/CodeQL',
        )
        for rel, job_name, gate_step in targets:
            with self.subTest(workflow=rel, job=job_name):
                steps = yaml.safe_load((ROOT / rel).read_text())['jobs'][job_name]['steps']
                reclaim_idx = [
                    i for i, step in enumerate(steps)
                    if all(p in (step.get('run') or '') for p in required_paths)
                ]
                gate_idx = [
                    i for i, step in enumerate(steps)
                    if step.get('name') == gate_step
                ]
                self.assertTrue(reclaim_idx, f'{rel} {job_name} must reclaim unused SDKs')
                self.assertTrue(gate_idx, f'{rel} {job_name} missing gate step {gate_step}')
                self.assertLess(reclaim_idx[0], gate_idx[0])


if __name__ == '__main__':
    unittest.main()
