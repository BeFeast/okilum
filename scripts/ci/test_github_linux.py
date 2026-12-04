"""Hosted pilot must preserve the full exact-head Linux gate."""
import copy
import importlib.util
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import unittest
import yaml
import urllib.parse
from unittest.mock import MagicMock, patch

ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location('linux_bridge', Path(__file__).with_name('github-linux.py'))
linux = importlib.util.module_from_spec(spec)
spec.loader.exec_module(linux)
SHA = 'a' * 40
BRANCH = 'forgejo-linux-pr/1/' + SHA


class LinuxBridgeTests(unittest.TestCase):
    def setUp(self):
        poll = patch.object(linux.transport, 'poll_delay', return_value=30)
        poll.start(); self.addCleanup(poll.stop)

    def test_completed_workflow_refreshes_cached_queued_job_and_step_visibility(self):
        # Run 39813111900: all three reads returned the same queued aggregate
        # with no steps despite completed/success workflow and successful inputs.
        # Fake HTTP cache replays by URL: retries only progress with fresh keys.
        for final, expected in [('success', 'success'), ('failure', 'failure'),
                                ('skipped', 'failure'), (None, 'failure')]:
            with self.subTest(final=final):
                cache, reads, requests, lines = {}, [], [], []
                run = dict(id=1, head_sha=SHA, head_branch=BRANCH, event='push',
                           path=linux.WORKFLOW, status='completed', conclusion='success',
                           html_url='https://github.com/run/1')
                snapshots = [
                    dict(id=42, name='linux', status='queued', conclusion=None, steps=[]),
                    dict(id=42, name='linux', status='completed', conclusion=final, steps=[]),
                    dict(id=42, name='linux', status='completed', conclusion=final, steps=[
                        dict(name=linux.BUILD_STEP, status='completed', conclusion=final)]),
                ]
                def urlopen(request, timeout):
                    requests.append(request)
                    url = request.full_url
                    if url not in cache:
                        if '/jobs?' in url:
                            cache[url] = {'jobs': [snapshots[min(len(reads), 2)]]}
                            reads.append(url)
                        else:
                            cache[url] = {'workflow_runs': [run]}
                    response = MagicMock()
                    response.__enter__.return_value.read.return_value = json.dumps(cache[url]).encode()
                    return response
                with patch.object(linux.transport.urllib.request, 'urlopen', side_effect=urlopen), \
                     patch.object(linux.transport.uuid, 'uuid4', side_effect=[
                         MagicMock(hex=f'{n:032x}') for n in range(4)]):
                    result, _ = linux.transport.wait_for_run(
                        linux.transport.GitHub('fake'), BRANCH, SHA, workflow=linux.WORKFLOW,
                        job_name='linux', build_step=linux.BUILD_STEP, sleep=lambda _: None,
                        log=lambda line, **_: lines.append(line))
                self.assertEqual(result, expected)
                self.assertEqual(len(reads), 3)
                self.assertEqual(len(set(reads)), 3)
                self.assertIn("'status': 'queued'", lines[0])
                for request in requests:
                    self.assertEqual(request.method, 'GET')
                    self.assertEqual(request.get_header('Cache-control'), 'no-cache')
                    self.assertEqual(request.get_header('Authorization'), 'Bearer fake')
                    self.assertEqual(request.get_header('Accept'), 'application/vnd.github+json')
                    self.assertEqual(request.get_header('X-github-api-version'), '2022-11-28')
                    query = urllib.parse.parse_qs(urllib.parse.urlsplit(request.full_url).query)
                    self.assertRegex(query['_bridge_read'][0], r'^[0-9a-f]{32}$')
                    if '/jobs?' in request.full_url:
                        self.assertEqual(query['per_page'], ['100'])
                    else:
                        self.assertEqual(query['branch'], [BRANCH])
                        self.assertEqual(query['head_sha'], [SHA])
                        self.assertEqual(query['event'], ['push'])

    def test_cache_bypass_preserves_pagination_attempt_and_mutations(self):
        cases = [
            ('actions/runs/1/attempts/2/jobs?per_page=100&page=2', 'GET', None, True),
            ('actions/runs/1', 'GET', None, True),
            ('actions/runs/1/cancel', 'POST', {'reason': 'test'}, False),
            ('git/refs/heads/test', 'DELETE', None, False),
            ('git/matching-refs/heads/test', 'GET', None, False),
        ]
        for path, method, data, bypass in cases:
            with self.subTest(path=path), \
                 patch.object(linux.transport.urllib.request, 'urlopen') as urlopen, \
                 patch.object(linux.transport.uuid, 'uuid4', return_value=MagicMock(hex='a' * 32)):
                urlopen.return_value.__enter__.return_value.read.return_value = b'{}'
                linux.transport.GitHub('fake').request(path, method, data)
                request = urlopen.call_args.args[0]
                expected = path + ('&' if '?' in path else '?') + '_bridge_read=' + 'a' * 32
                self.assertEqual(request.full_url,
                    f'https://api.github.com/repos/{linux.transport.REPOSITORY}/' +
                    (expected if bypass else path))
                self.assertEqual(request.method, method)
                self.assertEqual(request.data, json.dumps(data).encode() if data is not None else None)
                self.assertEqual(request.get_header('Cache-control'), 'no-cache' if bypass else None)

    def wait(self, change=None, jobs=None):
        run = dict(id=1, head_sha=SHA, head_branch=BRANCH, event='push', path=linux.WORKFLOW,
                   status='completed', conclusion='success', html_url='https://github.com/run/1')
        run.update(change or {})
        jobs = jobs if jobs is not None else [dict(name='linux', conclusion='success', steps=[
            dict(name=linux.BUILD_STEP, conclusion='success')])]
        class API:
            def request(self, path, method='GET'):
                return {'jobs': jobs} if '/jobs?' in path else {'workflow_runs': [run]}
        return linux.transport.wait_for_run(API(), BRANCH, SHA, workflow=linux.WORKFLOW,
            job_name='linux', build_step=linux.BUILD_STEP, queue_timeout=0, clock=lambda: 1, sleep=lambda n: None)[0]

    def test_exact_executed_linux_gate_passes(self):
        self.assertEqual(self.wait(), 'success')

    def test_completed_success_repolls_gate_evidence_past_execution_deadline(self):
        # #1499: workflow success was rejected at the jobs/steps evidence check.
        # Exercise stale projections and a real failure as a negative control.
        for final, expected in [('success', 'success'), ('failure', 'failure')]:
            with self.subTest(final=final):
                now = [0]
                calls = []
                snapshots = iter([
                    [],
                    [dict(name='linux', conclusion=None, steps=[])],
                    [dict(name='linux', conclusion=final, steps=[
                        dict(name=linux.BUILD_STEP, conclusion=final)])],
                ])
                def sleep(seconds):
                    now[0] += seconds
                class API:
                    def request(self, path, method='GET'):
                        calls.append((path, method))
                        if method != 'GET':
                            raise AssertionError('Completed run must not be cancelled')
                        if '/jobs?' in path:
                            return {'jobs': next(snapshots)}
                        # First observation starts the execution clock. The next
                        # poll sees completion after the one-second deadline.
                        completed = now[0] > 0
                        return {'workflow_runs': [dict(
                            id=1, head_sha=SHA, head_branch=BRANCH, event='push',
                            path=linux.WORKFLOW, html_url='https://github.com/run/1',
                            status='completed' if completed else 'in_progress',
                            conclusion='success' if completed else None)]}
                result, _ = linux.transport.wait_for_run(
                    API(), BRANCH, SHA, workflow=linux.WORKFLOW, job_name='linux',
                    build_step=linux.BUILD_STEP, queue_timeout=0, run_timeout=1,
                    clock=lambda: now[0], sleep=sleep, log=lambda *a, **k: None)
                self.assertEqual(result, expected)
                self.assertEqual(sum('/jobs?' in path for path, _ in calls), 3)
                self.assertEqual(now[0], 90)

    def test_paginated_jobs_select_exactly_one_gate(self):
        calls = []
        filler = [dict(name=f'other-{n}', conclusion='success', steps=[])
                  for n in range(100)]
        gate = dict(id=42, name='linux', status='completed', conclusion='success',
                    steps=[dict(name=linux.BUILD_STEP, status='completed', conclusion='success')])
        class API:
            def request(self, path, method='GET'):
                calls.append((path, method))
                if '/jobs?' in path:
                    return {'jobs': [gate] if '&page=2' in path else filler}
                return {'workflow_runs': [dict(id=1, head_sha=SHA, head_branch=BRANCH,
                    event='push', path=linux.WORKFLOW, status='completed',
                    conclusion='success', html_url='https://github.com/run/1')]}
        result, _ = linux.transport.wait_for_run(API(), BRANCH, SHA,
            workflow=linux.WORKFLOW, job_name='linux', build_step=linux.BUILD_STEP,
            queue_timeout=0, sleep=lambda _: None)
        self.assertEqual(result, 'success')
        self.assertIn(('actions/runs/1/jobs?per_page=100&page=2', 'GET'), calls)

    def test_persistent_invalid_gate_fails_with_actual_fields(self):
        good = dict(id=42, name='linux', status='completed', conclusion='success',
                    steps=[dict(name=linux.BUILD_STEP, status='completed', conclusion='success')])
        cases = [[], [dict(good, name='wrong')], [good, good],
                 [dict(good, steps=[])], [dict(good, steps=good['steps'] * 2)]]
        for conclusion in ['skipped', 'failure', None]:
            cases.append([dict(good, conclusion=conclusion)])
            cases.append([dict(good, steps=[dict(good['steps'][0], conclusion=conclusion)])])
        for jobs in cases:
            with self.subTest(jobs=jobs):
                lines, calls = [], []
                class API:
                    def request(self, path, method='GET'):
                        calls.append((path, method))
                        if '/jobs?' in path:
                            return {'jobs': jobs}
                        return {'workflow_runs': [dict(id=1, head_sha=SHA, head_branch=BRANCH,
                            event='push', path=linux.WORKFLOW, status='completed',
                            conclusion='success', html_url='https://github.com/run/1')]}
                result, _ = linux.transport.wait_for_run(API(), BRANCH, SHA,
                    workflow=linux.WORKFLOW, job_name='linux', build_step=linux.BUILD_STEP,
                    queue_timeout=0, sleep=lambda _: None,
                    log=lambda line, **_: lines.append(line))
                self.assertEqual(result, 'failure')
                self.assertEqual(sum('/jobs?' in path for path, _ in calls), 3)
                self.assertTrue(all(method == 'GET' for _, method in calls))
                self.assertEqual(len(lines), 3)
                self.assertIn('run_id=1 status=completed conclusion=success', lines[-1])
                self.assertIn(repr(jobs), lines[-1])
                self.assertIn(repr(linux.BUILD_STEP), lines[-1])

    def test_old_sha_other_workflow_or_mirror_lag_never_passes(self):
        for field, value in [('head_sha', 'b' * 40), ('head_branch', 'main'),
                             ('path', '.github/workflows/forgejo-macos.yml'), ('event', 'workflow_dispatch')]:
            with self.assertRaises(linux.transport.Unavailable):
                self.wait({field: value})

    def test_green_workflow_with_missing_or_skipped_gate_fails(self):
        self.assertEqual(self.wait(jobs=[]), 'failure')
        for step in ['skipped', 'failure']:
            self.assertEqual(self.wait(jobs=[dict(name='linux', conclusion='success', steps=[
                dict(name=linux.BUILD_STEP, conclusion=step)])]), 'failure')

    def test_bridge_exit_failure_and_success_are_not_interchangeable(self):
        with tempfile.TemporaryDirectory() as tmp:
            env = dict(MIRROR_TOKEN='test-token', PR_HEAD_SHA=SHA, PR_NUMBER='1', GITHUB_RUN_ID='2',
                       GITHUB_OUTPUT=str(Path(tmp) / 'output'))
            for result, code in [('success', 0), ('failure', 1), ('unavailable', 1)]:
                with patch.dict(os.environ, env), patch.object(linux.transport, 'push_head'), \
                     patch.object(linux.transport, 'GitHub'), \
                     patch.object(linux.transport, 'wait_for_run', return_value=(result, 'test')):
                    self.assertEqual(linux.main(), code)
                self.assertTrue(Path(env['GITHUB_OUTPUT']).read_text().endswith(f'result={result}\n'))

    def test_daily_burst_queue_budget_fits_the_bridge_runner_ceiling(self):
        # #3045 (run 28988): at 04:00 UTC the hosted Linux job queued past a 15-minute
        # budget behind the other daily lanes and agent checks; main went red with no output.
        # The waiter runs on `bridge`, whose primary runner stops jobs at 60 min, so queue
        # and run share the 53 min deadline. Literal values: shrinking the queue budget
        # or dropping the shared deadline fails here.
        with tempfile.TemporaryDirectory() as tmp:
            env = dict(MIRROR_TOKEN='test-token', PR_HEAD_SHA=SHA, PR_NUMBER='1', GITHUB_RUN_ID='2',
                       GITHUB_OUTPUT=str(Path(tmp) / 'output'))
            with patch.dict(os.environ, env), patch.object(linux.transport, 'push_head'), \
                 patch.object(linux.transport, 'GitHub'), \
                 patch.object(linux.time, 'monotonic', return_value=1000.0), \
                 patch.object(linux.transport, 'wait_for_run', return_value=('success', 'test')) as wait:
                self.assertEqual(linux.main(), 0)
        limits = wait.call_args.kwargs
        self.assertEqual(limits['queue_timeout'], 53 * 60)
        self.assertEqual(limits['deadline'], 1000.0 + 53 * 60)
        self.assertEqual(limits['run_timeout'], 5400)
        workflow = yaml.safe_load((ROOT / '.forgejo/workflows/ci.yml').read_text())
        job = workflow['jobs']['linux-github']
        self.assertEqual(job['runs-on'], 'bridge')
        step = next(step for step in job['steps'] if step.get('id') == 'remote')
        # Budget + 120 s poll/cancel/cleanup fits the step; the job fits the 1h runner ceiling.
        self.assertGreaterEqual(int(step['timeout-minutes']) * 60, 53 * 60 + 120)
        self.assertGreater(int(job['timeout-minutes']), int(step['timeout-minutes']))
        self.assertLessEqual(int(job['timeout-minutes']), 60)

    def test_aggregate_counts_actual_lanes_not_mutable_variable(self):
        # The hosted lane is the only Linux lane (Okilum left baldr, 14.11).
        workflow = (ROOT / '.forgejo/workflows/ci.yml').read_text()
        block = re.search(r'^  linux:\n(.*?)(?=^  [\w-]+:)', workflow, re.M | re.S)[1]
        import textwrap
        script = textwrap.dedent(block.split('        run: |\n')[1])
        for hosted in ['success', 'skipped', 'failure', 'cancelled', '']:
            for result in ['success', 'failure', 'unavailable', '']:
                env = dict(os.environ, HOSTED_JOB=hosted, HOSTED_RESULT=result,
                           OKILUM_LINUX_LANE='changed-mid-flight')
                code = subprocess.run(['bash', '-c', script], env=env, capture_output=True).returncode
                self.assertEqual(code == 0, hosted == result == 'success', (hosted, result))

    def test_hosted_workflow_has_no_secrets_or_cache_writes(self):
        workflow = (ROOT / '.github/workflows/forgejo-linux.yml').read_text()
        for forbidden in ['secrets.', 'actions/cache/save', 'SCCACHE_']:
            self.assertNotIn(forbidden, workflow)
        self.assertIn("branches: ['forgejo-linux-pr/**']", workflow)
        self.assertIn('actions/cache/restore@v4', workflow)
        # The beta producer restores main's dependency cache; it saves only on main,
        # which write-once beta refs and PR proxies never are (#2881).
        self.assertIn('uses: Swatinem/rust-cache@v2', workflow)
        self.assertIn("save-if: ${{ github.ref == 'refs/heads/main' }}", workflow)
        self.assertIn('persist-credentials: false', workflow)
        self.assertIn('bash scripts/ci/check-linux.sh', workflow)

    def test_full_gate_retains_all_existing_command_families(self):
        script = (ROOT / 'scripts/ci/check-linux.sh').read_text()
        self.assertIn('bash scripts/ci/linux-rust-tests.sh', script)
        script += (ROOT / 'scripts/ci/linux-rust-tests.sh').read_text()
        self.assertIn('suite workspace-full 1320 python3 scripts/ci/workspace-rust-tests.py', script)
        workspace_spec = importlib.util.spec_from_file_location(
            'workspace_tests', ROOT / 'scripts/ci/workspace-rust-tests.py')
        workspace = importlib.util.module_from_spec(workspace_spec)
        workspace_spec.loader.exec_module(workspace)
        self.assertEqual(workspace.COMMAND, [
            'cargo', 'test', '--locked', '-p', 'okilum-core', '-p', 'okilum-pdf', '-p', 'okilum-shell', '-p', 'okilum-shell-kit',
            '-p', 'okilum-shell-platform', '-p', 'okilum-shell-text', '-p', 'okilum-shell-viewers', '-p', 'okilum-shell-logs', '-p', 'okilum-shell-sync', '-p', 'okilum-shell-project', '-p', 'okilum-shell-brain', '-p', 'okilum-shell-editor', '-p', 'okilum-sync', '-p', 'okilum-t3',
            '--features', 'okilum-shell/reader-test-support', '--no-fail-fast', '--'])
        for command in ['cargo fmt --check', 'cargo clippy --workspace --all-targets -- -D warnings',
                        'cargo check -p okilum-shell --no-default-features',
                        'cargo test -p okilum-core --no-default-features --test portable_reader',
                        'python3 scripts/test-maintenance-matrix.py', 'python3 scripts/brand-assets.py verify',
                        'python3 scripts/test-third-party-notices.py']:
            self.assertIn(command, script)
        for directory in ['updater', 'arch', 'windows', 'releases', 'ci']:
            self.assertIn(f"python3 -m unittest discover -s scripts/{directory} -p 'test_*.py'", script)


class CanaryRoutingTests(unittest.TestCase):
    def test_real_guards_run_hosted_for_trusted_code_and_never_locally(self):
        # Okilum left baldr (14.11): no local Linux lane remains, the variable no
        # longer routes, and fork code still never reaches the hosted bridge.
        workflow = (ROOT / '.forgejo/workflows/ci.yml').read_text()
        self.assertNotIn('vars.OKILUM_LINUX_LANE', workflow)
        self.assertNotIn('\n  linux-local:\n', workflow)
        block = re.search(r'^  linux-github:\n(.*?)(?=^  [\w-]+:)', workflow, re.M | re.S)[1]
        expression = re.search(r'    if: >-\n(.*?)(?=^    [a-z])', block, re.M | re.S)[1]
        for event, fork, hosted in [('schedule', False, True), ('workflow_dispatch', False, True),
                                    ('push', False, True), ('pull_request', False, True),
                                    ('pull_request', True, False)]:
            replacements = {
                'github.event.pull_request.head.repo.full_name': 'fork/repo' if fork else 'BeFeast/okilum',
                'github.event_name': event,
                'github.repository': 'BeFeast/okilum',
            }
            text = expression
            for key, item in replacements.items():
                text = text.replace(key, repr(item))
            text = ' '.join(text.split()).replace('&&', ' and ').replace('||', ' or ')
            self.assertEqual(eval(text, {'__builtins__': {}}), hosted, (event, fork))


class HourlyAppImageProductionBuild(unittest.TestCase):
    def test_hourly_producer_ref_builds_production_not_acceptance_harness(self):
        # The beta publisher rejects acceptance-harness provenance; the write-once
        # forgejo-linux-pr/hourly-<sha> ref must build and describe production bytes.
        cases = {'forgejo-linux-pr/1': True, 'forgejo-linux-pr/issue-2100-xdg': True,
                 'forgejo-linux-pr/hourly-' + SHA: False, 'main': False, '': False}
        script = (ROOT / 'scripts/appimage/build.sh').read_text()
        condition = next(line for line in script.splitlines() if 'build_features=(--features' in line
                         or line.startswith('if [[ "${GITHUB_REF_NAME'))
        provenance = (ROOT / 'scripts/appimage/provenance.py').read_text()
        expression = provenance.split("'acceptance_harness': ", 1)[1].split('),\n', 1)[0] + ')'
        for ref, harness in cases.items():
            shell = subprocess.run(['bash', '-c', condition + ' echo yes; else echo no; fi'],
                                   env={'GITHUB_REF_NAME': ref, 'PATH': os.environ['PATH']},
                                   capture_output=True, text=True, check=True).stdout.strip()
            self.assertEqual(shell == 'yes', harness, ref)
            with patch.dict(os.environ, {'GITHUB_REF_NAME': ref}):
                self.assertEqual(eval(expression, {'os': os}), harness, ref)
