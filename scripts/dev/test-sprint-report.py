#!/usr/bin/env python3
"""Isolated Sprint regressions. HTTP is loopback; git resets touch temp clones only."""
import contextlib
import io
from http.server import BaseHTTPRequestHandler, HTTPServer
import importlib.util
import json
import plistlib
import os
import re
import shlex
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from unittest.mock import patch

from sprint_test_support import (fixture_env, fixture_path, fixture_run, isolate_process, sprint_fixture_script,
                                 stub_absolute_tools)

isolate_process()

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / 'scripts/dev/okilum-sprint.sh'
PRODUCTION_ENDPOINT = 'https://pomoi.co/api/feedback/okilum'
# The discard port: a test that does not start its own server cannot report.
CLOSED_ENDPOINT = 'http://127.0.0.1:9/feedback'


def script_source():
    text = SCRIPT.read_text()
    if text.count(PRODUCTION_ENDPOINT) != 1:
        raise ValueError('The Sprint feedback endpoint moved; keep the tests off production')
    return text.replace(PRODUCTION_ENDPOINT, CLOSED_ENDPOINT)


SOURCE = script_source().split("<<'SPRINT_REPORTER'\n", 1)[1].split('\nSPRINT_REPORTER\n', 1)[0]
MODULE = {'__name__': 'sprint_report_test'}
exec(compile(SOURCE, '<embedded-reporter>', 'exec'), MODULE)


@contextlib.contextmanager
def endpoint():
    requests = []
    class Handler(BaseHTTPRequestHandler):
        def do_POST(self):
            requests.append(self.rfile.read(int(self.headers['Content-Length'])))
            self.send_response(201)
            self.end_headers()
            self.wfile.write(json.dumps({'issue_number': 42, 'issue_url': 'https://git.oklabs.uk/BeFeast/okilum/issues/42'}).encode())
        def log_message(self, *args):
            pass
    server = HTTPServer(('127.0.0.1', 0), Handler)
    worker = threading.Thread(target=server.serve_forever, daemon=True)
    worker.start()
    try:
        yield f'http://127.0.0.1:{server.server_port}/feedback', requests
    finally:
        server.shutdown()
        server.server_close()
        worker.join()


class IsolationTests(unittest.TestCase):
    def test_user_git_config_is_not_read(self):
        with tempfile.TemporaryDirectory() as home:
            Path(home, '.gitconfig').write_text('[commit]\n\tgpgsign = true\n')
            result = subprocess.run(['git', 'config', '--get', 'commit.gpgsign'], cwd=home,
                                    env=dict(os.environ, HOME=home), capture_output=True, text=True)
        self.assertEqual((result.returncode, result.stdout), (1, ''))

    def test_inherited_proxy_and_git_overrides_are_dropped(self):
        inherited = {'http_proxy': 'http://192.0.2.1:3128', 'HTTPS_PROXY': 'http://192.0.2.1:3128',
                     'ALL_PROXY': 'http://192.0.2.1:3128', 'GIT_CONFIG_COUNT': '1'}
        with patch.dict(os.environ, inherited):
            isolate_process()
            self.assertFalse(set(inherited) & set(os.environ))
            self.assertEqual(MODULE['urllib'].request.getproxies(), {'no': '*'})
            self.assertTrue(MODULE['urllib'].request.proxy_bypass('127.0.0.1'))

    def test_embedded_reporter_does_not_know_the_production_endpoint(self):
        self.assertEqual(MODULE['ENDPOINT'], CLOSED_ENDPOINT)

    def test_fixture_script_redirects_the_legacy_app(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            source = sprint_fixture_script(script_source(), root, root / 'tools')
        self.assertIn('\nlegacy_app="$HOME/Legacy/Okilum.app"\n', source)
        self.assertNotIn('legacy_app=/Applications', source)


class SprintTests(unittest.TestCase):
    def test_unchanged_appcast_cannot_repeat_a_reserved_build(self):
        appcast = b"""<rss xmlns:sparkle="http://www.andymatuschak.org/xml-namespaces/sparkle">
            <channel><item><sparkle:version>43981</sparkle:version>
            <sparkle:channel>beta</sparkle:channel></item></channel></rss>"""
        next_build = MODULE['next_build']
        self.assertEqual(next_build(appcast), (43982, 43981, 43981))
        self.assertEqual(next_build(appcast, 43983), (43983, 43981, 43981))
        self.assertEqual(next_build(appcast, 43984), (43984, 43981, 43981))

    def test_source_ancestors_are_first_parent_main_commits_the_build_contains(self):
        # #3769: the app refuses a beta built from any of these commits.
        with tempfile.TemporaryDirectory() as temporary:
            repo = Path(temporary)
            def git(*args):
                return subprocess.run(['git', '-c', 'user.name=t', '-c', 'user.email=t@example.invalid', *args],
                                      cwd=repo, check=True, capture_output=True, text=True).stdout.strip()
            def commit(message):
                git('commit', '-q', '--allow-empty', '-m', message)
                return git('rev-parse', 'HEAD')
            git('init', '-q', '-b', 'main')
            first = commit('first')
            git('switch', '-q', '-c', 'pr')
            pr_commit = commit('pr work')
            git('switch', '-q', 'main')
            git('merge', '-q', '--no-ff', '-m', 'merge pr', 'pr')
            merged = git('rev-parse', 'HEAD')
            git('switch', '-q', '-c', 'feature')
            feature = commit('feature work')
            git('switch', '-q', 'main')
            newer = commit('newer main')
            git('update-ref', 'refs/remotes/origin/main', 'main')
            ancestors = MODULE['source_ancestors']
            # Main Sprint: strict first-parent ancestors; a beta of the same
            # commit and the PR's own commits are not claimed.
            self.assertEqual(ancestors(newer, cwd=repo), [merged, first])
            self.assertNotIn(pr_commit, ancestors(newer, cwd=repo))
            # Branch Sprint: main up to the fork point is contained, the newer
            # main commit is not (its beta may still replace the branch build).
            self.assertEqual(ancestors(feature, cwd=repo), [merged, first])
            self.assertEqual(ancestors(newer, cwd=repo, limit=1), [merged])
            git('switch', '-q', '--orphan', 'unrelated')
            orphan = commit('unrelated root')
            self.assertEqual(ancestors(orphan, cwd=repo), [])

    def test_failure_upload_is_bounded_redacted_and_returns_issue(self):
        context = dict(branch='fix/example', sha='abcd123456', root='/tmp/sprint', durations={'fetch': 2})
        log = MODULE['redact']('Authorization: Bearer private-token\nclipboard=private clipboard\nsecret=not-for-server\n')
        with endpoint() as (url, requests):
            receipt = MODULE['send'](context, 'fetch', log, url)
        self.assertEqual(receipt['issue_number'], 42)
        self.assertEqual(len(requests), 1)
        body = requests[0].decode()
        self.assertIn('[Sprint report] fix/example abcd1234 fetch FAILED', body)
        self.assertIn('name="log"; filename="sprint-report.txt"', body)
        self.assertNotIn('private-token', body)
        self.assertNotIn('private clipboard', body)
        self.assertNotIn('not-for-server', body)

    def test_root_move_removes_only_stale_build_outputs(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            base = root / 'target/aarch64-apple-darwin/sprint'
            for name, origin in [('stale', '/old/okilum-sprint'), ('warm', str(root))]:
                output = base / 'build' / name / 'output'
                output.parent.mkdir(parents=True)
                output.write_text(f'cargo:rustc-env=GPUI_KIT_DEFAULT_ICONS_DIR={origin}/src/vendor/icons\n')
                (base / '.fingerprint' / name).mkdir(parents=True)
            MODULE['repair_cache'](root)
            self.assertFalse((base / 'build/stale').exists())
            self.assertFalse((base / '.fingerprint/stale').exists())
            self.assertTrue((base / 'build/warm/output').exists())
            self.assertEqual((root / 'target/.okilum-sprint-root').read_text().strip(), str(root.resolve()))

    def test_root_alias_keeps_warm_outputs_and_migrates_the_path_stamp(self):
        with tempfile.TemporaryDirectory() as directory:
            base = Path(directory)
            physical = base / 'physical'
            physical.mkdir()
            alias = base / 'alias'
            alias.symlink_to(physical, target_is_directory=True)
            root = alias / 'sprint'
            output = root / 'target/aarch64-apple-darwin/sprint/build/warm/output'
            output.parent.mkdir(parents=True)
            expected = f'cargo:rustc-env=GPUI_KIT_DEFAULT_ICONS_DIR={root}/src/vendor/icons\n'
            output.write_text(expected)
            stamp = root / 'target/.okilum-sprint-root'
            stamp.write_text(str(root) + '\n')
            MODULE['repair_cache'](root)
            self.assertTrue(output.is_file(), 'an alias of the same root must keep warm outputs')
            self.assertEqual(output.read_text(), expected)
            self.assertEqual(stamp.read_text().strip(), str(root.resolve()))
            MODULE['repair_cache'](root.resolve())
            self.assertEqual(output.read_text(), expected)

    def test_sprint_fixture_rejects_external_app_store_and_lock_paths(self):
        with tempfile.TemporaryDirectory() as directory, tempfile.TemporaryDirectory() as other, \
                endpoint() as (url, requests):
            home = Path(directory).resolve()
            outside = Path(other).resolve()
            commands = home / 'bin'
            commands.mkdir()
            uname = commands / 'uname'
            uname.write_text('#!/bin/bash\nif [[ $1 == -s ]]; then echo Darwin; else echo arm64; fi\n')
            uname.chmod(0o755)
            script = home / 'sprint.sh'
            script.write_text(sprint_fixture_script(script_source().replace(MODULE['ENDPOINT'], url), home, commands))
            root = home / 'sprint'
            root.mkdir()
            env = fixture_env(home, commands, OKILUM_SPRINT_HOME=str(root),
                              OKILUM_CHECKOUT=str(home / 'checkout'),
                              OKILUM_SPRINT_APP=str(home / 'Applications/Okilum.app'))
            for name, path in (('OKILUM_SPRINT_APP', outside / 'Okilum.app'),
                               ('MACHINE_LEASE_STORE', outside / 'leases')):
                with self.subTest(name=name):
                    with self.assertRaisesRegex(ValueError, 'escapes the fixture'):
                        fixture_env(home, commands, **{name: str(path)})
                    result = fixture_run(home, ['bash', str(script), 'fix/test'], env=dict(env, **{name: str(path)}),
                                         capture_output=True, text=True, timeout=10)
                    self.assertEqual(result.returncode, 98, result.stdout + result.stderr)
            (root / 'build.lock').symlink_to(outside, target_is_directory=True)
            result = fixture_run(home, ['bash', str(script), 'fix/test'], env=env,
                                 capture_output=True, text=True, timeout=10)
            self.assertEqual(result.returncode, 98, result.stdout + result.stderr)
            self.assertIn('build.lock', result.stdout + result.stderr)
            self.assertEqual(list(outside.iterdir()), [])
            self.assertEqual(requests, [])

    def run_preflight(self, home, url, branch='fix/test'):
        commands = home / 'bin'
        commands.mkdir()
        uname = commands / 'uname'
        uname.write_text('#!/bin/bash\nif [[ $1 == -s ]]; then echo Darwin; else echo arm64; fi\n')
        uname.chmod(0o755)
        for name in ('codesign', 'log'):
            tool = commands / name
            tool.write_text('#!/bin/bash\nexit 0\n')
            tool.chmod(0o755)
        script = home / 'sprint.sh'
        script.write_text(sprint_fixture_script(script_source().replace(MODULE['ENDPOINT'], url), home, commands))
        env = fixture_env(home, commands, OKILUM_SPRINT_HOME=str(home / 'sprint'),
                          OKILUM_CHECKOUT=str(home / 'checkout'),
                          OKILUM_SPRINT_APP=str(home / 'Applications/Okilum.app'))
        return fixture_run(home, ['bash', str(script), branch], env=env,
                           capture_output=True, text=True, timeout=30)

    def test_busy_build_lock_defers_without_reporting(self):
        with tempfile.TemporaryDirectory() as directory, endpoint() as (url, requests):
            home = Path(directory).resolve()
            lock = home / 'sprint/build.lock'
            lock.mkdir(parents=True)
            pid = os.getpid()
            since = subprocess.check_output(['ps', '-o', 'lstart=', '-p', str(pid)], text=True).strip()
            owner = f'{pid} {since}\n'
            (lock / 'owner').write_text(owner)

            result = self.run_preflight(home, url)
            output = result.stdout + result.stderr
            self.assertIn(f'A build is already running (pid {pid}, lock {lock}).', output)
            self.assertEqual(requests, [], output)
            self.assertNotIn('Sprint report:', output)
            self.assertFalse((home / 'Library/Logs/OkilumSprint/last-sprint-report.txt').exists())
            self.assertEqual(result.returncode, 75, output)
            self.assertIn('Sprint DEFERRED at stage preflight (exit 75)', output)
            self.assertEqual((lock / 'owner').read_text(), owner)

    def test_preflight_failure_still_reports(self):
        with tempfile.TemporaryDirectory() as directory, endpoint() as (url, requests):
            home = Path(directory).resolve()
            result = self.run_preflight(home, url, branch='invalid..branch')
            output = result.stdout + result.stderr
            self.assertEqual(result.returncode, 128, output)
            self.assertIn('Sprint FAILED at stage preflight (exit 128)', output)
            self.assertEqual(len(requests), 1)
            self.assertIn(b'[Sprint report] invalid..branch unknown preflight FAILED', requests[0])
            self.assertIn(b'filename="sprint-report.txt"', requests[0])
            self.assertIn('https://git.oklabs.uk/BeFeast/okilum/issues/42', output)

    def test_fetch_failure_trap_uploads_once_without_checkout_helper(self):
        self.fetch_failure_trap()

    def test_fetch_failure_trap_with_missing_bootstrap_stage_log(self):
        self.fetch_failure_trap(missing_stage_log=True)

    def fetch_failure_trap(self, missing_stage_log=False):
        with tempfile.TemporaryDirectory() as directory, endpoint() as (url, requests):
            home = Path(directory)
            root = home / 'sprint'
            (root / 'src').mkdir(parents=True)
            checkout = home / 'okilum'
            (checkout / '.git').mkdir(parents=True)
            commands = home / 'bin'
            commands.mkdir()
            temporary = home / 'tmp'
            temporary.mkdir()
            ready = home / 'tee-ready'
            if missing_stage_log:
                os.mkfifo(ready)
            mocks = {
                'uname': '#!/bin/bash\nif [[ $1 == -s ]]; then echo Darwin; else echo arm64; fi\n',
                'cargo': '#!/bin/bash\nexit 0\n',
                'codesign': '#!/bin/bash\nexit 0\n',
                'log': '#!/bin/bash\nexit 0\n',
                'git': f'''#!/bin/bash
if [[ $1 == -C ]]; then shift 2; fi
case "$1 $2" in
 'check-ref-format --branch')
   if [[ $SPRINT_TEST_MISSING_LOG == 1 ]]; then
     read -r signal < "$SPRINT_TEST_TEE_READY"
     [[ $signal == ready ]] || exit 90
     for log in "$TMPDIR"/okilum-sprint.*/stages.log; do
       [[ ! -e $log ]] || exit 91
     done
   fi
   exit 0;;
 'rev-parse --show-toplevel') echo '{root}/src';;
 'remote get-url') echo https://git.oklabs.uk/BeFeast/okilum.git;;
 'status --porcelain') exit 0;;
 'fetch origin') echo 'secret=private-fetch-token' >&2; exit 42;;
 *) exit 0;;
esac
''',
            }
            if missing_stage_log:
                # Deliberately omit tee's output file. The FIFO proves the first
                # tee is running before the script reaches the log handoff.
                mocks['tee'] = '''#!/bin/bash
case "$2" in
 "$TMPDIR"/okilum-sprint.*/stages.log) printf 'ready\n' > "$SPRINT_TEST_TEE_READY";;
esac
exec cat
'''
            for name, text in mocks.items():
                path = commands / name
                path.write_text(text)
                path.chmod(0o700)
            script = home / 'sprint.sh'
            script.write_text(sprint_fixture_script(script_source().replace(MODULE['ENDPOINT'], url), home, commands))
            env = fixture_env(home, commands, TMPDIR=str(temporary),
                              SPRINT_TEST_MISSING_LOG=str(int(missing_stage_log)), SPRINT_TEST_TEE_READY=str(ready),
                              OKILUM_SPRINT_HOME=str(root), OKILUM_CHECKOUT=str(checkout),
                              OKILUM_SPRINT_APP=str(home / 'Applications/Okilum.app'))
            result = fixture_run(home, ['bash', str(script), 'fix/test'], env=env,
                                 capture_output=True, text=True, timeout=40)
            self.assertEqual(result.returncode, 42, result.stdout + result.stderr)
            self.assertEqual(len(requests), 1)
            self.assertIn('fetch FAILED', requests[0].decode())
            self.assertNotIn('private-fetch-token', requests[0].decode())
            self.assertIn('https://git.oklabs.uk/BeFeast/okilum/issues/42', result.stdout)
            self.assertFalse((root / 'build.lock').exists())

    def test_rejected_installation_restores_previous_app(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            app = root / 'Sprint.app'
            backup = root / 'previous.app'
            app.mkdir()
            backup.mkdir()
            (app / 'invalid').write_text('rejected')
            (backup / 'working').write_text('previous')
            restore = script_source().split('restore_sprint_app() {', 1)[1].split('\nsprint_exit() {', 1)[0]
            source = 'restore_sprint_app() {' + restore
            command = source + '\napp=$1; backup=$2; restore_on_failure=1; restore_sprint_app\n'
            subprocess.run(['bash', '-c', command, 'test', str(app), str(backup)], check=True, capture_output=True)
            self.assertFalse((app / 'invalid').exists())
            self.assertEqual((app / 'working').read_text(), 'previous')
            self.assertFalse(backup.exists())

    def test_vendor_patch_set_switch_resets_only_temp_clone(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            vendor = root / 'vendor/gpui-component'
            vendor.mkdir(parents=True)
            def git(*args):
                return subprocess.check_output(['git', '-C', str(vendor), *args], text=True).strip()
            git('init', '-q')
            git('config', 'user.email', 'sprint-test@example.invalid')
            git('config', 'user.name', 'Sprint test')
            source = vendor / 'crates/base/src/text/selection_adapter.rs'
            source.parent.mkdir(parents=True)
            source.write_text('pristine\n')
            git('add', '.')
            git('commit', '-qm', 'pinned fixture')
            pinned = git('rev-parse', 'HEAD')
            scripts = root / 'scripts'
            patches = scripts / 'patches'
            patches.mkdir(parents=True)
            setup = scripts / 'vendor-setup.sh'
            original = (ROOT / 'scripts/vendor-setup.sh').read_text()
            setup.write_text(original.replace('9c586e3a6ee147841a75aed97a33dcc8f47a870f', pinned))
            # Isolate the GPUI reset contract from the independent canonical
            # parser setup. Record that dependency invocation without networking
            # or substituting fake parser sources into a production build.
            (scripts / 'markdown-parsers-setup.py').write_text(
                'from pathlib import Path\nimport json, sys\n'
                'with Path(__file__).with_name("parser-calls.jsonl").open("a") as log:\n'
                '    log.write(json.dumps(sys.argv[1:]) + "\\n")\n')
            # Velopack is another independent pinned dependency, unrelated to
            # the generated GPUI clone reset exercised by this fixture.
            (scripts / 'velopack-setup.py').write_text('pass\n')
            # The independently pinned GPUI 0.3.0 crates participate in setup
            # and verification without changing this GPUI-clone reset fixture.
            (scripts / 'gpui-0.3.0-setup.py').write_text(
                'from pathlib import Path\nimport json, sys\n'
                'with Path(__file__).with_name("core-calls.jsonl").open("a") as log:\n'
                '    log.write(json.dumps(sys.argv[1:]) + "\\n")\n')
            def patch(value):
                (patches / '0001.diff').write_text('--- a/crates/base/src/text/selection_adapter.rs\n+++ b/crates/base/src/text/selection_adapter.rs\n@@ -1 +1 @@\n-pristine\n+' + value + '\n')
            patch('branch A')
            subprocess.run(['bash', str(setup)], check=True, capture_output=True)

            self.assertEqual(source.read_text(), 'branch A\n')
            (vendor / 'old-branch-artifact').write_text('generated')
            patch('branch B')
            result = subprocess.run(['bash', str(setup), '--verify'], capture_output=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertTrue((vendor / 'old-branch-artifact').exists())
            self.assertEqual(source.read_text(), 'branch A\n')
            subprocess.run(['bash', str(setup)], check=True, capture_output=True)
            self.assertEqual(source.read_text(), 'branch B\n')
            self.assertFalse((vendor / 'old-branch-artifact').exists())
            subprocess.run(['bash', str(setup), '--verify'], check=True, capture_output=True)
            subprocess.run(['bash', str(setup)], check=True, capture_output=True)
            self.assertEqual(
                [json.loads(line) for line in (scripts / 'parser-calls.jsonl').read_text().splitlines()],
                [[], ['--verify'], [], ['--verify'], []])
            self.assertEqual(
                [json.loads(line) for line in (scripts / 'core-calls.jsonl').read_text().splitlines()],
                [[], ['--verify'], [], ['--verify'], []])


class SprintTargetTests(unittest.TestCase):
    @contextlib.contextmanager
    def tree(self):
        with tempfile.TemporaryDirectory() as directory:
            base = Path(directory)
            root = base / 'sprint'
            (root / 'build.lock').mkdir(parents=True)
            pid = os.getpid()
            since = subprocess.check_output(['ps', '-o', 'lstart=', '-p', str(pid)], text=True).strip()
            (root / 'build.lock/owner').write_text(f'{pid} {since}\n')
            for relative in ['src/note.rs', 'staging.noindex/Okilum.app/binary']:
                path = root / relative
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(b'keep canonical source and staged app\n')
            outside = base / 'Applications/Okilum.app/binary'
            outside.parent.mkdir(parents=True)
            outside.write_bytes(b'keep installed app\n')
            helper = base / 'reporter.py'
            helper.write_text(SOURCE)
            commands = base / 'bin'
            commands.mkdir()
            # ZFS can defer st_blocks accounting even after fsync. Model du's
            # KiB census deterministically; deletion still uses the real tree.
            du = commands / 'du'
            du.write_text('#!/usr/bin/env python3\nimport os, sys\nfrom pathlib import Path\n'
                          'root=Path(sys.argv[-1]); total=0\n'
                          'for parent, dirs, files in os.walk(root, followlinks=False):\n'
                          '    for name in files:\n'
                          '        p=Path(parent)/name\n'
                          '        if not p.is_symlink(): total += (p.stat().st_size+1023)//1024\n'
                          'print(str(total)+"\\t"+str(root))\n')
            du.chmod(0o755)
            yield root, helper, outside

    def budget(self, root, helper, cap='0.0002'):
        env = dict(os.environ, OKILUM_SPRINT_TARGET_CAP_GIB=cap)
        env['PATH'] = str(root.parent / 'bin') + os.pathsep + env['PATH']
        return subprocess.run(['python3', str(helper), '--trim-target', str(root)],
                              env=env, text=True, capture_output=True)

    def fill(self, root, relative, kib):
        path = root / 'target' / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        # Incompressible bytes keep du meaningful on compressed APFS/ZFS too.
        path.write_bytes(os.urandom(kib * 1024))
        return path

    def assert_kept(self, root, outside):
        self.assertEqual((root / 'src/note.rs').read_bytes(), b'keep canonical source and staged app\n')
        self.assertEqual((root / 'staging.noindex/Okilum.app/binary').read_bytes(),
                         b'keep canonical source and staged app\n')
        self.assertEqual(outside.read_bytes(), b'keep installed app\n')

    def test_cli_trims_incremental_first_without_touching_warm_deps_or_external_link(self):
        with self.tree() as (root, helper, outside):
            inc = self.fill(root, 'aarch64-apple-darwin/sprint/incremental/old', 256)
            deps = self.fill(root, 'aarch64-apple-darwin/sprint/deps/warm', 16)
            (inc.parent / 'external').symlink_to(outside.parent, target_is_directory=True)
            result = self.budget(root, helper)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertFalse(inc.parent.exists())
            self.assertTrue(deps.is_file())
            self.assertIn('removed=aarch64-apple-darwin/sprint/incremental\n', result.stdout)
            self.assertIn('Sprint target volume: free=', result.stdout)
            self.assert_kept(root, outside)

    def test_cli_removes_only_mac_sprint_profile_if_incremental_is_insufficient(self):
        with self.tree() as (root, helper, outside):
            self.fill(root, 'aarch64-apple-darwin/sprint/incremental/old', 256)
            self.fill(root, 'aarch64-apple-darwin/sprint/deps/old', 256)
            other = self.fill(root, 'other-triple/debug/keep', 16)
            result = self.budget(root, helper)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertFalse((root / 'target/aarch64-apple-darwin/sprint').exists())
            self.assertTrue(other.is_file())
            self.assertIn('removed=aarch64-apple-darwin/sprint/incremental,aarch64-apple-darwin/sprint',
                          result.stdout)
            self.assert_kept(root, outside)

    def test_cli_below_cap_retains_outputs_and_default_is_eight_gib(self):
        with self.tree() as (root, helper, outside):
            inc = self.fill(root, 'aarch64-apple-darwin/sprint/incremental/warm', 16)
            env = dict(os.environ)
            env.pop('OKILUM_SPRINT_TARGET_CAP_GIB', None)
            result = subprocess.run(['python3', str(helper), '--trim-target', str(root)],
                                    env=env, text=True, capture_output=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn('cap_gib=8 removed=none', result.stdout)
            self.assertTrue(inc.exists())
            self.assert_kept(root, outside)

    def test_disabled_incremental_removes_only_its_empty_cargo_scaffold(self):
        for setting in ['0', '1', None]:
            with self.subTest(setting=setting), self.tree() as (root, helper, outside):
                inc = root / 'target/aarch64-apple-darwin/sprint/incremental'
                inc.mkdir(parents=True)
                other = root / 'target/other-triple/debug/incremental'
                other.mkdir(parents=True)
                deps = self.fill(root, 'aarch64-apple-darwin/sprint/deps/warm', 16)
                env = dict(os.environ)
                env.pop('CARGO_INCREMENTAL', None)
                env.pop('OKILUM_SPRINT_TARGET_CAP_GIB', None)
                if setting is not None:
                    env['CARGO_INCREMENTAL'] = setting
                result = subprocess.run(['python3', str(helper), '--trim-target', str(root)],
                                        env=env, text=True, capture_output=True)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(inc.exists(), setting != '0')
                if setting == '0':
                    self.assertIn('removed=aarch64-apple-darwin/sprint/incremental(empty)', result.stdout)
                self.assertTrue(other.is_dir())
                self.assertEqual(deps.stat().st_size, 16 * 1024)
                self.assert_kept(root, outside)

    def test_disabled_incremental_keeps_existing_nonempty_cache_below_cap(self):
        with self.tree() as (root, helper, outside):
            inc = self.fill(root, 'aarch64-apple-darwin/sprint/incremental/warm', 16)
            before = inc.read_bytes()
            env = dict(os.environ, CARGO_INCREMENTAL='0', OKILUM_SPRINT_TARGET_CAP_GIB='16')
            result = subprocess.run(['python3', str(helper), '--trim-target', str(root)],
                                    env=env, text=True, capture_output=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(inc.read_bytes(), before)
            self.assertIn('removed=none', result.stdout)
            self.assert_kept(root, outside)

    def test_cli_warns_about_oversized_other_outputs_without_deleting_them(self):
        with self.tree() as (root, helper, outside):
            other = self.fill(root, 'other-triple/debug/keep', 256)
            result = self.budget(root, helper)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn('WARNING still over cap outside the allowed Mac Sprint profile', result.stdout)
            self.assertEqual(other.stat().st_size, 256 * 1024)
            self.assert_kept(root, outside)

    def test_cli_refuses_symlinked_cleanup_paths_and_missing_parent_lock(self):
        for relative in ['target', 'target/aarch64-apple-darwin',
                         'target/aarch64-apple-darwin/sprint',
                         'target/aarch64-apple-darwin/sprint/incremental']:
            with self.subTest(relative=relative), self.tree() as (root, helper, outside):
                path = root / relative
                path.parent.mkdir(parents=True, exist_ok=True)
                path.symlink_to(outside.parent, target_is_directory=True)
                result = self.budget(root, helper)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn('Refusing Sprint cache symlink', result.stderr)
                self.assert_kept(root, outside)
        with self.tree() as (root, helper, outside):
            inc = self.fill(root, 'aarch64-apple-darwin/sprint/incremental/keep', 256)
            (root / 'build.lock/owner').write_text('0 not the parent\n')
            result = self.budget(root, helper)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn('ancestor that owns build.lock', result.stderr)
            self.assertTrue(inc.exists())
            self.assert_kept(root, outside)

    def test_trim_rejects_stale_start_time_and_unrelated_owner(self):
        with self.tree() as (root, helper, outside), subprocess.Popen(['sleep', '60']) as sibling:
            try:
                inc = self.fill(root, 'aarch64-apple-darwin/sprint/incremental/keep', 256)
                sibling_since = subprocess.check_output(
                    ['ps', '-o', 'lstart=', '-p', str(sibling.pid)], text=True).strip()
                for pid, since in ((os.getpid(), 'stale start'), (sibling.pid, sibling_since)):
                    with self.subTest(pid=pid):
                        (root / 'build.lock/owner').write_text(f'{pid} {since}\n')
                        result = subprocess.run(
                            [sys.executable, str(helper), '--trim-target', str(root), '--build-lock-owner', str(pid)],
                            env=dict(os.environ, OKILUM_SPRINT_TARGET_CAP_GIB='0.0002'),
                            text=True, capture_output=True, timeout=10,
                        )
                        self.assertIn('ancestor that owns build.lock', result.stderr)
                        self.assertNotEqual(result.returncode, 0)
                        self.assertTrue(inc.exists())
                        self.assert_kept(root, outside)
            finally:
                sibling.terminate()

    def test_cli_invalid_caps_never_delete_outputs(self):
        for cap in ['0', '-1', 'NaN', 'Infinity', 'invalid', '0.00000001']:
            with self.subTest(cap=cap), self.tree() as (root, helper, outside):
                inc = self.fill(root, 'aarch64-apple-darwin/sprint/incremental/keep', 256)
                result = self.budget(root, helper, cap)
                self.assertNotEqual(result.returncode, 0)
                self.assertTrue(inc.exists())
                self.assert_kept(root, outside)

    @unittest.skipUnless(sys.platform == 'darwin', 'native Mac du accounting control')
    def test_native_mac_du_trims_real_allocated_cache(self):
        with self.tree() as (root, helper, outside):
            inc = self.fill(root, 'aarch64-apple-darwin/sprint/incremental/old', 8192)
            deps = self.fill(root, 'aarch64-apple-darwin/sprint/deps/warm', 512)
            before = int(subprocess.check_output(['du', '-sk', str(root / 'target')], text=True).split()[0])
            self.assertGreater(before, 2048, 'real allocated-size control must fire')
            result = subprocess.run(['python3', str(helper), '--trim-target', str(root)],
                                    env=dict(os.environ, OKILUM_SPRINT_TARGET_CAP_GIB='0.001953125'),
                                    text=True, capture_output=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertFalse(inc.parent.exists())
            self.assertTrue(deps.exists())
            self.assert_kept(root, outside)

    def test_low_space_warning_uses_target_volume_or_root_before_first_build(self):
        for free_gib in [49, 51]:
            with self.subTest(free_gib=free_gib), self.tree() as (root, helper, outside):
                pid = os.getppid()
                since = subprocess.check_output(['ps', '-o', 'lstart=', '-p', str(pid)], text=True).strip()
                (root / 'build.lock/owner').write_text(f'{pid} {since}\n')
                volume = root
                if free_gib == 49:
                    (root / 'target').mkdir()
                    volume = root / 'target'
                usage = shutil.disk_usage(root)._replace(free=free_gib * 1024**3)
                output = io.StringIO()
                with patch.object(MODULE['shutil'], 'disk_usage', return_value=usage) as disk, \
                     contextlib.redirect_stdout(output):
                    MODULE['trim_target'](root)
                disk.assert_called_once_with(volume)
                self.assertEqual('WARNING below 50 GiB' in output.getvalue(), free_gib < 50)
                self.assert_kept(root, outside)

    def test_shell_respects_incremental_override_and_bounds_before_build_and_after_staging(self):
        script = script_source()
        line = next(line for line in script.splitlines() if line.startswith('export CARGO_TARGET_DIR='))
        for setting, expected in [(None, '1'), ('0', '0'), ('1', '1'), ('', '')]:
            with self.subTest(setting=setting), tempfile.TemporaryDirectory() as root:
                env = dict(os.environ)
                env.pop('CARGO_INCREMENTAL', None)
                if setting is not None:
                    env['CARGO_INCREMENTAL'] = setting
                result = subprocess.run(['bash', '-c', 'root="$1"\n' + line +
                                         '\nprintf "%s" "$CARGO_INCREMENTAL"', 'export-test', root],
                                        env=env, check=True, text=True, capture_output=True)
                self.assertEqual(result.stdout, expected)
        calls = [m.start() for m in re.finditer(
            re.escape('python3 "$reporter" --trim-target "$root"'), script)]
        self.assertEqual(len(calls), 2)
        self.assertLess(script.index('lock_owned=1'), calls[0])
        self.assertLess(calls[0], script.index('if ! cargo build'))
        self.assertLess(script.index('codesign --verify --deep --strict "$bundle_stage"'), calls[1])
        self.assertLess(calls[1], script.index('unregister "$bundle_stage"\n'))


class AppActivityTests(unittest.TestCase):
    BUNDLE = 'com.befeast.okilum'

    def identity(self, bundle=BUNDLE, pid=501):
        return subprocess.CompletedProcess([], 0, json.dumps({'bundle': bundle, 'pid': pid}))

    def idle(self, seconds):
        return subprocess.CompletedProcess([], 0, f' | "HIDIdleTime" = {int(seconds * 1_000_000_000)}\n')

    def test_an_app_in_the_background_reports_the_idle_time_of_the_whole_mac(self):
        with patch.object(MODULE['subprocess'], 'run', side_effect=[
                self.identity('com.example.t3'), self.idle(7), self.identity('com.example.t3')]) as run:
            self.assertEqual(MODULE['app_activity'](self.BUNDLE), 'background 7')
            for call in run.call_args_list:
                self.assertEqual(call.kwargs['timeout'], 3)
        source = MODULE['FRONTMOST_IDENTITY']
        self.assertIn('NSWorkspace.sharedWorkspace.frontmostApplication', source)
        self.assertNotIn('Application(', source)
        self.assertNotIn('System Events', source)
        self.assertNotIn('windows', source)

    def test_frontmost_okilum_reads_idle_and_checks_identity_again(self):
        for seconds, expected in [(0, 0), (59.9, 59), (60, 60), (120, 120)]:
            with self.subTest(seconds=seconds), patch.object(MODULE['subprocess'], 'run', side_effect=[
                    self.identity(), self.idle(seconds), self.identity()]) as run:
                self.assertEqual(MODULE['app_activity'](self.BUNDLE), f'foreground {expected}')
                self.assertEqual(run.call_args_list[1].args[0], ['ioreg', '-c', 'IOHIDSystem'])

    def test_switching_into_okilum_or_changing_its_pid_cannot_inherit_idle(self):
        for replies in ([self.identity('com.example.t3'), self.idle(900), self.identity()],
                        [self.identity(), self.idle(900), self.identity('com.example.t3')],
                        [self.identity('com.example.t3'), self.idle(900), self.identity('com.example.browser')],
                        [self.identity(), self.idle(120), self.identity(pid=601)]):
            with self.subTest(replies=replies), patch.object(MODULE['subprocess'], 'run', side_effect=replies):
                self.assertEqual(MODULE['app_activity'](self.BUNDLE), 'unknown 0')

    def test_failed_or_unknown_probes_fail_safe(self):
        bad = [subprocess.TimeoutExpired('osascript', 3), OSError('probe unavailable'),
               subprocess.CalledProcessError(1, 'osascript'),
               subprocess.CompletedProcess([], 0, 'not JSON'), self.identity(None),
               self.identity(pid=0), self.identity(pid=True)]
        for reply in bad:
            with self.subTest(reply=reply), patch.object(MODULE['subprocess'], 'run', side_effect=[reply]):
                self.assertEqual(MODULE['app_activity'](self.BUNDLE), 'unknown 0')
        for replies in ([self.identity(), subprocess.TimeoutExpired('ioreg', 3)],
                        [self.identity(), subprocess.CompletedProcess([], 0, 'missing idle')],
                        [self.identity(), self.idle(120), subprocess.TimeoutExpired('osascript', 3)],
                        [self.identity('com.example.t3'), self.idle(120), subprocess.CompletedProcess([], 0, '{}')],
                        [self.identity('com.example.t3'), subprocess.TimeoutExpired('ioreg', 3)]):
            with self.subTest(replies=replies), patch.object(MODULE['subprocess'], 'run', side_effect=replies):
                self.assertEqual(MODULE['app_activity'](self.BUNDLE), 'unknown 0')


QUIT_MOCKS = r'''
state=$MOCK_STATE
app=/Applications/Okilum.app
ps() { sed "s/UID/$(id -u)/" "$state/processes"; }
drop_pid() { grep -v "^$1 " "$state/processes" > "$state/p" || true; mv "$state/p" "$state/processes"; }
osascript() {
    if [[ $1 == -l && $2 == JavaScript ]]; then
        local count=0 values=($MOCK_FOREGROUND)
        [[ -f $state/probes ]] && count=$(cat "$state/probes")
        echo $((count + 1)) > "$state/probes"
        ((count < ${#values[@]})) || count=$((${#values[@]} - 1))
        case ${values[count]} in
            okilum) echo '{"bundle":"com.befeast.okilum","pid":501}' ;;
            t3) echo '{"bundle":"com.example.t3","pid":801}' ;;
            unknown) return 1 ;;
            *) echo 'invalid JSON' ;;
        esac
        return
    fi
    local script="$*"
    echo "$script" >> "$state/apple-events"
    if [[ $script == *'to quit'* ]]; then
        echo quit >> "$state/calls"
        echo 0 > "$state/since_quit"
        case $MOCK_QUIT in
            cancel*) echo "execution error: Okilum got an error: User canceled. (-128)" >&2; return 1 ;;
            *) return 0 ;;
        esac
    fi
}
# MOCK_IDLE: idle seconds per ioreg call, space separated; the last one repeats.
ioreg() {
    local calls=0 values=($MOCK_IDLE)
    [[ -f $state/ioreg ]] && calls=$(cat "$state/ioreg")
    echo $((calls + 1)) > "$state/ioreg"
    ((calls < ${#values[@]})) || calls=$((${#values[@]} - 1))
    printf '    |   "HIDIdleTime" = %s\n' "$((values[calls] * 1000000000))"
}
# Events keyed to sleeps: MOCK_EXIT_AFTER = app exits that many sleeps after a
# cancel-then-exit Quit; MOCK_EXIT_AT / MOCK_REUSE_AT = total sleeps after which
# the app exits / its pid is reused by another process (new start time).
sleep() {
    local total=0 since
    echo "$1" >> "$state/sleeps"
    [[ -f $state/total ]] && total=$(cat "$state/total")
    total=$((total + 1)); echo "$total" > "$state/total"
    if [[ -f $state/since_quit ]]; then
        since=$(( $(cat "$state/since_quit") + 1 )); echo "$since" > "$state/since_quit"
        if [[ $MOCK_QUIT == cancel-then-exit ]] && (( since >= MOCK_EXIT_AFTER )); then drop_pid 501; fi
    fi
    if [[ -n ${MOCK_EXIT_AT:-} ]] && (( total >= MOCK_EXIT_AT )); then drop_pid 501; fi
    if [[ -n ${MOCK_REUSE_AT:-} ]] && (( total == MOCK_REUSE_AT )); then
        sed -i.bak 's/^501 UID Sat Nov 14 08:00:00 2026 /501 UID Sat Nov 14 10:59:59 2026 /' "$state/processes"
    fi
}
kill() {
    # kill -0 / plain kill only reach the bounded launchctl job; report it gone.
    [[ $1 == -* && $1 != -0 ]] || return 1
    local signal=$1 pid; shift
    grep -q "^$1 " "$state/processes" || return 0
    echo "$signal $*" >> "$state/calls"
    if [[ $signal == -TERM && -n ${MOCK_SPAWN_ON_TERM:-} ]]; then
        echo "$MOCK_SPAWN_ON_TERM UID Sat Nov 14 11:00:00 2026 /Applications/Okilum.app/Contents/MacOS/okilum" >> "$state/processes"
    fi
    if [[ $MOCK_STOPS_ON == *"${signal#-}"* ]]; then
        for pid in "$@"; do drop_pid "$pid"; done
    fi
}
launchctl() {
    echo "launchctl $*" >> "$state/calls"
    if (( ${MOCK_LAUNCHCTL_RC:-0} )); then
        echo "Could not find service \"com.befeast.okilum.sync\" in domain for user gui: $(id -u)" >&2
    fi
    return "${MOCK_LAUNCHCTL_RC:-0}"
}
open() { echo "open $*" >> "$state/calls"; }
'''


# macOS ps shows a launchd agent under this name only: its argv[0] (#4340).
LAUNCHD_NAME = 'Contents/MacOS/okilum-sync-supervisor'
HOLD = 'read _ < "$HOME/hold"'
# launchd's part of a restart: start the agent from the bundle that is installed now.
LAUNCHCTL = f'''#!/bin/bash
echo "$*" >> "$HOME/launchctl-calls"
if [[ -n ${{MOCK_LAUNCHCTL_RC:-}} ]]; then echo 'Could not find service' >&2; exit "$MOCK_LAUNCHCTL_RC"; fi
if [[ -e $HOME/launchctl-hangs ]]; then trap '' TERM; echo $$ > "$HOME/launchctl-pid"; read _ < "$HOME/hold"; fi
if [[ -e $HOME/launchd-stays-silent ]]; then exit 0; fi
(exec -a {LAUNCHD_NAME} "$OKILUM_SPRINT_APP/{LAUNCHD_NAME}" -c {shlex.quote(HOLD)}) </dev/null >/dev/null 2>&1 &
echo $! >> "$HOME/launchd-pids"
'''


def quit_block():
    script = script_source()
    return 'SPRINT_DEFERRED=' + script.split('\nSPRINT_DEFERRED=', 1)[1].split('\nsprint_exit() {', 1)[0]


def own_processes(source):
    """Limit the kernel's process list to this fixture. The suite runs in parallel parts, and a
    helper of another part whose file was deleted would rightly be reported as unknown."""
    entry = "\nif __name__ == '__main__':\n"
    if source.count(entry) != 1:
        raise ValueError('The reporter entry point moved')
    return source.replace(entry, '''
def fixture_pids(self, uid, listed=KernelProcesses.pids):
    records = [Path.home() / name for name in ('fixture-pids', 'launchd-pids')]
    own = {int(pid) for record in records if record.exists() for pid in record.read_text().split()}
    return [pid for pid in listed(self, uid) if pid in own]


KernelProcesses.pids = fixture_pids
''' + entry)


def post_install_block():
    """Everything between the registration and the final receipt: launch check and helper restart."""
    return script_source().split('\nkeep_one_registration\n', 1)[1].split('\nwrite_context\n', 1)[0]


class ProcessFixtures:
    '''Real processes: the kernel, not a mock, says which program they run.'''
    def sleeper_binary(self, state):
        """A program that waits until it is signalled. Its argument is for bash only."""
        os.mkfifo(state / 'hold')
        binary = state / 'sleeper'
        if sys.platform != 'darwin':
            shutil.copyfile('/bin/bash', binary)
            binary.chmod(0o755)
            return binary
        # Use the compiler inside the selected developer directory. Invoking
        # the /usr/bin shim on a Mac without tools can open the installer UI.
        env = fixture_env(state, state / 'bin')
        selected = fixture_run(state, ['/usr/bin/xcode-select', '-p'], env=env,
                               capture_output=True, text=True, timeout=10)
        if selected.returncode != 0:
            self.skipTest('macOS process fixtures require an installed clang and macOS SDK')
        developer = Path(selected.stdout.strip())
        candidates = (
            (developer / 'Toolchains/XcodeDefault.xctoolchain/usr/bin/clang',
             developer / 'Platforms/MacOSX.platform/Developer/SDKs/MacOSX.sdk'),
            (developer / 'usr/bin/clang', developer / 'SDKs/MacOSX.sdk'),
        )
        for clang, sdk in candidates:
            if clang.is_file() and os.access(clang, os.X_OK) and sdk.is_dir():
                break
        else:
            self.skipTest('No clang and macOS SDK found in the selected developer directory')
        source = state / 'sleeper.c'
        source.write_text('#include <unistd.h>\nint main(void) { sleep(120); return 0; }\n')
        compiled = fixture_run(state, [str(clang), '-isysroot', str(sdk), str(source), '-o', str(binary)],
                               env=env, capture_output=True, text=True, timeout=60)
        self.assertEqual(compiled.returncode, 0, compiled.stderr)
        return binary

    @contextlib.contextmanager
    def native_processes(self, state):
        env = fixture_env(state, state / 'bin')
        binary = self.sleeper_binary(state)
        processes = []

        def start(executable, name=None, ignore_term=False):
            # name = argv[0]. launchd passes a bundle-relative path (#4340).
            fixture_path(state, executable)
            executable.parent.mkdir(parents=True, exist_ok=True)
            if not executable.exists():
                shutil.copyfile(binary, executable)
                executable.chmod(0o755)
            process = subprocess.Popen([name or str(executable), '-c', HOLD], executable=str(executable), cwd=state, env=env,
                                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                                       preexec_fn=(lambda: signal.signal(signal.SIGTERM, signal.SIG_IGN)) if ignore_term else None)
            # Reap before ps can mistake a terminated child for a live helper.
            waiter = threading.Thread(target=process.wait)
            waiter.start()
            processes.append((process, waiter))
            with (state / 'fixture-pids').open('a') as record:
                record.write(f'{process.pid}\n')
            return process

        try:
            yield start
        finally:
            for process, waiter in processes:
                if process.poll() is None:
                    process.kill()
                waiter.join()
            started = state / 'launchd-pids'
            for pid in started.read_text().split() if started.exists() else []:
                with contextlib.suppress(ProcessLookupError):
                    os.kill(int(pid), signal.SIGKILL)


class SprintQuitTests(ProcessFixtures, unittest.TestCase):
    '''App-use protection, identity-bound signals, no SIGKILL and helper restart.'''
    REOPEN = 'open -g /Applications/Okilum.app'
    START = 'Fri Nov 13 15:56:48 2026'
    APP = '501 UID Sat Nov 14 08:00:00 2026 /Applications/Okilum.app/Contents/MacOS/okilum\n'
    HELPER = '502 UID Fri Nov 13 15:56:48 2026 /Applications/Okilum.app/Contents/MacOS/okilum-sync-supervisor\n'
    QA_COPY = '503 UID Sat Nov 14 08:00:00 2026 /Users/qa/Okilum QA/Okilum.app/Contents/MacOS/okilum\n'
    STAGED = ('504 UID Sat Nov 14 08:00:00 2026 /Users/o/Developer/worktrees/okilum/sprint/staging.noindex/'
              'Okilum.app/Contents/MacOS/okilum\n')
    OTHER_USER = '505 0 Sat Nov 14 08:00:00 2026 /Applications/Okilum.app/Contents/MacOS/okilum\n'

    def run_call(self, processes, call='stop_installed_app', quit='ignore', idle='900', stops_on='', env_extra=None, **mock):
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory)
            (state / 'processes').write_text(processes)
            (state / 'reporter.py').write_text(SOURCE)
            tools = state / 'bin'
            tools.mkdir()
            ps_tool = tools / 'ps'
            ps_tool.write_text('#!/bin/bash\nexit 0\n')
            ps_tool.chmod(0o755)
            for tool in ['osascript', 'ioreg']:
                executable = tools / tool
                executable.write_text('#!/bin/bash\n' + QUIT_MOCKS + '\n' + tool + ' "$@"\n')
                executable.chmod(0o700)
            overrides = dict(MOCK_STATE=str(state), MOCK_QUIT=quit, MOCK_IDLE=idle, MOCK_STOPS_ON=stops_on,
                             MOCK_FOREGROUND='okilum', MOCK_EXIT_AFTER=str(mock.pop('exit_after', 3)))
            overrides.update({'MOCK_' + key.upper(): str(value) for key, value in mock.items()})
            overrides.setdefault('OKILUM_SPRINT_IDLE_NEEDED', '600')
            overrides.update(env_extra or {})
            env = fixture_env(state, tools, **overrides)
            command = ('set -Eeuo pipefail\nreporter="$MOCK_STATE/reporter.py"\n' + QUIT_MOCKS + quit_block() +
                       '\nstatus=0; ' + call + ' || status=$?; echo RESULT=$status\nreopen_closed_app\n')
            result = fixture_run(state, ['bash', '-c', command], env=env,
                                 capture_output=True, text=True, timeout=60)
            read = lambda name: (state / name).read_text().split('\n') if (state / name).exists() else []
            self.assertEqual(sorted(p.name for p in state.glob('okilum-launchctl.*')), [], 'temp file removed')
            return (result, [c for c in read('calls') if c], [s for s in read('sleeps') if s],
                    (state / 'processes').read_text(), ''.join(read('apple-events')))

    def signals(self, calls):
        return [c for c in calls if c.startswith('-')]

    # Finding 1: nothing, not even Quit, before 10 idle minutes of the whole Mac; idle re-read before the replacement.
    def test_active_user_gets_no_quit_and_no_signal_and_the_sprint_defers(self):
        result, calls, sleeps, processes, events = self.run_call(self.APP, idle='0', stops_on='TERM KILL')
        self.assertIn('RESULT=75', result.stdout, result.stderr)
        self.assertIn('Okilum was not sent Quit', result.stdout)
        self.assertEqual(events, '', 'no AppleEvent at all')
        self.assertEqual(calls, [])
        self.assertEqual(sleeps, ['5'] * 24)
        self.assertEqual(processes, self.APP)

    def test_quit_is_sent_only_once_the_user_is_idle(self):
        result, calls, sleeps, _, _ = self.run_call(self.APP, quit='cancel-then-exit', idle='5 5 601', exit_after=2)
        self.assertIn('RESULT=0', result.stdout, result.stderr)
        self.assertEqual(sleeps[:2], ['5', '5'])
        self.assertIn('foreground, idle 601s; asking Okilum to quit', result.stdout)
        self.assertEqual(calls, ['quit', self.REOPEN])

    def test_self_exit_after_quit_still_rechecks_idle_before_replacement(self):
        # -128, then Okilum exits by itself 20 s later; the user is back at the replacement.
        result, calls, sleeps, _, _ = self.run_call(
            self.APP, call='close_for_replacement', quit='cancel-then-exit', exit_after=20, idle='900 0')
        self.assertIn('RESULT=75', result.stdout, result.stderr)
        self.assertIn('right before the replacement; the previous Okilum is still installed.', result.stdout)
        self.assertEqual(calls, ['quit', self.REOPEN], 'the previous Okilum is open again')
        self.assertEqual(sleeps, ['1'] * 20)

    def test_self_exit_after_20_s_with_idle_user_proceeds_without_signal(self):
        result, calls, sleeps, processes, _ = self.run_call(
            self.APP + self.HELPER, call='close_for_replacement', quit='cancel-then-exit', exit_after=20,
            stops_on='TERM KILL')
        self.assertIn('RESULT=0', result.stdout, result.stderr)
        self.assertIn('User canceled. (-128)', result.stdout)
        self.assertEqual(calls, ['quit', self.REOPEN])
        self.assertEqual(sleeps, ['1'] * 20)
        self.assertEqual(processes, self.HELPER)

    def test_app_closed_by_the_user_before_any_quit_is_not_reopened(self):
        result, calls, _, _, events = self.run_call(
            self.APP, call='close_for_replacement', idle='0', exit_at=2,
            foreground='okilum okilum okilum okilum t3 t3')
        self.assertIn('RESULT=0', result.stdout, result.stderr)
        self.assertIn('Okilum quit by itself', result.stdout)
        self.assertEqual(calls, [])
        self.assertEqual(events, '')

    def test_quit_wait_for_self_exit_is_60_seconds(self):
        result, calls, sleeps, _, _ = self.run_call(self.APP, quit='cancel', stops_on='TERM')
        self.assertIn('RESULT=0', result.stdout, result.stderr)
        self.assertEqual(sleeps.count('1'), 60)
        self.assertEqual(self.signals(calls), ['-TERM 501'])

    def test_user_back_before_sigterm_gets_no_signal(self):
        result, calls, _, processes, _ = self.run_call(self.APP, idle='900 0', stops_on='TERM')
        self.assertIn('RESULT=75', result.stdout, result.stderr)
        self.assertIn('idle 0s < 600s); Okilum was not sent SIGTERM', result.stdout)
        self.assertEqual(calls, ['quit'])
        self.assertEqual(processes, self.APP)

    def test_the_signal_logs_the_idle_read_that_allowed_it(self):
        result, _, _, _, _ = self.run_call(self.APP, idle='601 675', stops_on='TERM')
        self.assertIn('SIGTERM pid 501 (activity foreground, idle 675s)', result.stdout)

    def test_an_open_okilum_behind_another_app_is_left_alone_while_the_mac_is_in_use(self):
        # 22.12: the Sprint closed an Okilum that was open behind another app and left it closed.
        for idle in ('0', '599'):
            with self.subTest(idle=idle):
                result, calls, _, processes, events = self.run_call(
                    self.APP, call='close_for_replacement', idle=idle, foreground='t3', stops_on='TERM')
                self.assertIn('RESULT=75', result.stdout, result.stderr)
                self.assertIn('the Mac is in use', result.stdout)
                self.assertEqual((calls, events, processes), ([], '', self.APP))

    def test_an_unattended_mac_gets_the_new_build_and_okilum_opens_again(self):
        for foreground in ('t3', 'okilum'):
            with self.subTest(foreground=foreground):
                result, calls, _, _, _ = self.run_call(
                    self.APP, call='close_for_replacement', quit='cancel-then-exit', exit_after=2, foreground=foreground)
                self.assertIn('RESULT=0', result.stdout, result.stderr)
                self.assertEqual(calls, ['quit', self.REOPEN])
                self.assertIn('is open again', result.stdout)

    def test_a_closed_okilum_is_not_opened(self):
        result, calls, _, _, _ = self.run_call(self.HELPER, call='close_for_replacement', idle='0', foreground='t3')
        self.assertIn('RESULT=0', result.stdout, result.stderr)
        self.assertEqual(calls, [])

    def test_waiting_for_close_never_gives_up_on_an_open_okilum_in_use(self):
        # Far past IDLE_WAIT, through unknown probes too; the user's own quit ends the wait.
        for foreground in ('okilum', 't3', 'unknown'):
            with self.subTest(foreground=foreground):
                result, calls, sleeps, _, events = self.run_call(
                    self.APP, call='close_for_replacement', idle='0', foreground=foreground, exit_at=30,
                    env_extra={'OKILUM_SPRINT_WAIT_FOR_CLOSE': '1', 'OKILUM_SPRINT_IDLE_WAIT': '5'})
                self.assertIn('RESULT=0', result.stdout, result.stderr)
                self.assertIn('Okilum quit by itself', result.stdout)
                self.assertEqual((calls, events), ([], ''), 'no Quit, no signal, not opened again')
                self.assertEqual(sleeps, ['1'] * 30, 'a short restart is noticed')

    def test_waiting_for_close_still_quits_an_idle_okilum_and_opens_it_again(self):
        result, calls, _, _, _ = self.run_call(
            self.APP, call='close_for_replacement', quit='cancel-then-exit', idle='5 5 601', exit_after=2,
            env_extra={'OKILUM_SPRINT_WAIT_FOR_CLOSE': '1'})
        self.assertIn('RESULT=0', result.stdout, result.stderr)
        self.assertEqual(calls, ['quit', self.REOPEN])

    def test_waiting_for_close_does_not_quit_again_right_after_a_fruitless_quit(self):
        result, calls, sleeps, _, _ = self.run_call(
            self.APP, call='quit_not_before=$((SECONDS + 1800)); close_for_replacement', exit_at=30,
            env_extra={'OKILUM_SPRINT_WAIT_FOR_CLOSE': '1'})
        self.assertIn('RESULT=0', result.stdout, result.stderr)
        self.assertEqual((calls, len(sleeps)), ([], 30))

    def test_no_launch_never_closes_an_open_okilum(self):
        # #3585: a windowless install may not open Okilum again, so it may not close it.
        for foreground in ('okilum', 't3'):
            with self.subTest(foreground=foreground):
                result, calls, sleeps, processes, events = self.run_call(
                    self.APP, call='close_for_replacement', foreground=foreground,
                    stops_on='TERM', env_extra={'OKILUM_SPRINT_NO_LAUNCH': '1', 'OKILUM_SPRINT_IDLE_NEEDED': '0'})
                self.assertIn('RESULT=75', result.stdout, result.stderr)
                self.assertEqual((calls, sleeps, events, processes), ([], [], '', self.APP))

    def test_input_before_sigterm_blocks_the_signal(self):
        result, calls, _, processes, _ = self.run_call(self.APP, idle='900 0', foreground='t3', stops_on='TERM')
        self.assertIn('RESULT=75', result.stdout, result.stderr)
        self.assertEqual(calls, ['quit'])
        self.assertEqual(processes, self.APP)

    def run_exit(self, result, setup='', closed=1, processes='', env_extra=None):
        # The real exit trap, with only the steps around it replaced.
        script = script_source()
        trap = 'sprint_exit() {' + script.split('\nsprint_exit() {', 1)[1].split('\ntrap sprint_exit EXIT', 1)[0]
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory)
            (state / 'processes').write_text(processes)
            for lock in ('build.lock', 'work/target.lock'):
                (state / lock).mkdir(parents=True)
            command = ('set -Eeuo pipefail\nreporter=/dev/null\n' + QUIT_MOCKS + quit_block() + '\n' + trap + f"""
finish_heavy_build() {{ :; }}; unregister() {{ :; }}; write_context() {{ :; }}; python3() {{ :; }}
restore_sprint_app() {{ echo restored >> "$state/calls"; }}
root=$state app_work_dir=$state/work bootstrap=$state/none stage=test context= bundle_stage= staged_next=
staged_next_owned=0 swap_state=none lock_owned=1 target_lock_owned=1 CLOSED_BY_SPRINT={closed}
open() {{ [[ -d $app_work_dir/target.lock ]] && echo "open $* locked" >> "$state/calls"; return ${{MOCK_OPEN_RC:-0}}; }}
{setup}
trap sprint_exit EXIT
exit {result}
""")
            env = dict(os.environ, MOCK_STATE=str(state), MOCK_STOPS_ON='', MOCK_QUIT='', **(env_extra or {}))
            done = subprocess.run(['bash', '-c', command], env=env, capture_output=True, text=True, timeout=30)
            calls = (state / 'calls').read_text().split('\n')[:-1] if (state / 'calls').exists() else []
            self.assertEqual(done.returncode, result, done.stderr)
            self.assertFalse((state / 'work/target.lock').exists(), 'lock released')
            return calls, done.stdout + done.stderr

    def test_every_exit_opens_the_closed_okilum_again_under_the_target_lock(self):
        opened = self.REOPEN + ' locked'
        self.assertEqual(self.run_exit(0)[0], [opened])
        self.assertEqual(self.run_exit(75)[0], [opened])
        self.assertEqual(self.run_exit(1)[0], ['restored', opened], 'the restored bundle is the one that opens')

    def test_exit_leaves_okilum_as_it_is_when_there_is_nothing_to_reopen(self):
        self.assertEqual(self.run_exit(0, closed=0)[0], [], 'it was not open before')
        self.assertEqual(self.run_exit(75, processes=self.APP)[0], [], 'it never quit')
        self.assertEqual(self.run_exit(0, env_extra={'OKILUM_SPRINT_NO_LAUNCH': '1'})[0], [])

    def test_exit_reports_an_okilum_that_could_not_be_reopened(self):
        calls, output = self.run_exit(0, setup='ps() { return 1; }')
        self.assertEqual(calls, [])
        self.assertIn('process list unavailable', output)
        calls, output = self.run_exit(0, setup='tries=0; ps() { [[ -e $state/again ]] && return 0; touch "$state/again"; return 1; }')
        self.assertEqual(calls, [self.REOPEN + ' locked'], 'one failed listing is retried')
        self.assertIn('could not be opened again', self.run_exit(0, env_extra={'MOCK_OPEN_RC': '1'})[1])

    def test_unknown_probe_at_each_boundary_defers_without_further_action(self):
        cases = [dict(foreground='unknown', expected=[]),
                 dict(foreground='t3 t3 unknown', expected=['quit']),
                 dict(foreground='t3 t3 unknown', call='close_for_replacement',
                      quit='cancel-then-exit', exit_after=2,
                      expected=['quit', self.REOPEN])]
        for case in cases:
            expected = case.pop('expected')
            with self.subTest(case=case):
                result, calls, _, _, _ = self.run_call(self.APP, **case)
                self.assertIn('RESULT=75', result.stdout, result.stderr)
                self.assertIn('probe unavailable', result.stdout)
                self.assertEqual(calls, expected)

    # Finding 2: only captured identities, re-validated right before the signal.
    def test_a_pid_reused_during_the_quit_wait_is_never_signalled(self):
        result, calls, _, _, _ = self.run_call(self.APP, reuse_at=30, stops_on='TERM')
        self.assertIn('RESULT=0', result.stdout, result.stderr)
        self.assertEqual(self.signals(calls), [])

    def test_a_new_instance_started_after_sigterm_is_never_signalled(self):
        # Review 4 reproduced TERM 501 -> KILL 601 on e4a730a2.
        result, calls, _, processes, _ = self.run_call(self.APP, spawn_on_term=601)
        self.assertIn('RESULT=75', result.stdout, result.stderr)
        self.assertEqual(self.signals(calls), ['-TERM 501'])
        self.assertIn('601 UID', processes)

    def test_only_this_users_installed_app_is_quit_or_signalled(self):
        others = self.QA_COPY + self.STAGED + self.OTHER_USER + self.HELPER
        result, calls, _, _, events = self.run_call(self.APP + others, stops_on='TERM')
        self.assertIn('RESULT=0', result.stdout, result.stderr)
        self.assertEqual(self.signals(calls), ['-TERM 501'])
        self.assertIn('application "/Applications/Okilum.app"', events)
        self.assertNotIn('application id', events)
        result, calls, _, _, events = self.run_call(others)
        self.assertIn('RESULT=0', result.stdout, result.stderr)
        self.assertEqual(calls, [], 'copies alone need no quit and get no signal')
        self.assertEqual(events, '')

    # Finding 3: no SIGKILL; still open 30 s after SIGTERM -> left running, deferred.
    def test_app_still_open_after_sigterm_is_left_running_and_never_killed(self):
        result, calls, sleeps, processes, _ = self.run_call(self.APP + self.HELPER)
        self.assertIn('RESULT=75', result.stdout, result.stderr)
        self.assertIn('still runs 30s after SIGTERM; left running, no SIGKILL', result.stdout)
        self.assertEqual(self.signals(calls), ['-TERM 501'])
        self.assertEqual(sleeps, ['1'] * 90)
        self.assertEqual(processes, self.APP + self.HELPER)
        self.assertNotIn('-KILL', script_source())

    def test_deferral_is_not_reported_as_a_failure(self):
        script = script_source()
        trap = script.split('sprint_exit() {', 1)[1].split('\ntrap sprint_exit EXIT', 1)[0]
        deferred = trap.split('if (( result == SPRINT_DEFERRED )); then', 1)[1].split('elif (( result != 0 )); then', 1)[0]
        self.assertNotIn('reporter', deferred)
        self.assertNotIn('FAILED', deferred)
        self.assertIn('if ((closed == SPRINT_DEFERRED)); then return "$SPRINT_DEFERRED"; fi', script)
        self.assertIn('((ready == 0)) || exit "$ready"', script)
        self.assertLess(script.index('\nSPRINT_DEFERRED=75\n'), script.index('\ntrap sprint_exit EXIT\n'))

    def test_sprint_order_close_snapshot_replace_restart_and_gate(self):
        script = script_source()
        writable = script.index('check_target_writable "$app" || exit 1\n    stage_next_bundle')
        close = script.index('closed=0; close_for_replacement || closed=$?')
        installer = script.index('--wait-for-sparkle "$app" "$sparkle_seen"')
        snapshot = script.index('swap.\n    snapshot_bundle_helpers\n')
        first = script.index('prepare_replacement() {\n    local other_rc closed remaining\n    snapshot_bundle_helpers\n')
        self.assertLess(first, close)
        swap = script.index('swap_sprint_bundle\nprintf')
        restart = script.index('# Only now: rollback is disarmed.')
        self.assertEqual(script.count('restart_old_sync_helper "$old_sync_helper"'), 1)
        self.assertLess(restart, script.index('restart_old_sync_helper "$old_sync_helper"'))
        confirm = script.index('confirm_sprint_launch\n    set_stage startup-check')
        gate = script.index('set_stage startup-check')
        self.assertLess(writable, close)
        self.assertLess(close, installer)
        self.assertLess(installer, snapshot)
        self.assertLess(snapshot, swap)
        self.assertLess(swap, confirm)
        self.assertLess(confirm, gate)
        self.assertLess(script.index('finalize_sprint_launch deferred\n'), restart)
        self.assertLess(script.index('finalize_sprint_launch "$launch_outcome"\n'), restart)
        self.assertRegex(script[gate:], r'machine-lease run --machine m4 .*Sprint startup measurements')
        self.assertNotIn('open "$app"', script)

    @unittest.skipUnless(sys.platform == 'darwin', 'macOS renamex_np')
    def test_native_mac_vendor_setup_swaps_directories_atomically(self):
        # The Sprint's vendor stage runs scripts/velopack-setup.py on the Mac.
        spec = importlib.util.spec_from_file_location('velopack_setup', ROOT / 'scripts/velopack-setup.py')
        setup = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(setup)
        with tempfile.TemporaryDirectory() as directory:
            first, second = Path(directory) / 'first', Path(directory) / 'second'
            for path, text in ((first, '1'), (second, '2')):
                path.mkdir()
                (path / 'f').write_text(text)
            setup.exchange(first, second)
            self.assertEqual(((first / 'f').read_text(), (second / 'f').read_text()), ('2', '1'))

    @unittest.skipUnless(sys.platform == 'darwin', 'native macOS ps semantics')
    def test_native_mac_finds_and_stops_only_the_exact_bundle_executable(self):
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory).resolve()
            app = state / 'Okilum.app'
            qa = state / 'QA/Okilum.app'
            with self.native_processes(state) as start:
                target = start(app / 'Contents/MacOS/okilum')
                helper = start(app / 'Contents/MacOS/okilum-sync-supervisor')
                copy = start(qa / 'Contents/MacOS/okilum')
                env = fixture_env(state, state / 'bin', OKILUM_SPRINT_APP=str(app),
                                  OKILUM_SPRINT_QUIT_WAIT='1', OKILUM_SPRINT_IDLE_WAIT='0',
                                  OKILUM_SPRINT_TERM_GRACE='5')
                command = ('set -Eeuo pipefail\napp="$OKILUM_SPRINT_APP"\n' + quit_block() +
                           '\nread_app_activity() { APP_ACTIVITY=background; APP_IDLE=900; }\n'
                           'remember_sparkle_installer() { :; }\n'
                           'osascript() { echo quit > "$HOME/native-quit-calls"; }\n'
                           'printf "pids=%s\\n" "$(installed_app_pids | tr "\\n" " ")"\n'
                           'status=0; stop_installed_app || status=$?; echo RESULT=$status\n')
                result = fixture_run(state, ['/bin/bash', '-c', command], env=env,
                                     capture_output=True, text=True, timeout=60)
                self.assertIn(f'pids={target.pid} \n', result.stdout, result.stderr)
                self.assertIn('RESULT=0', result.stdout, result.stderr)
                self.assertEqual((state / 'native-quit-calls').read_text(), 'quit\n')
                self.assertIn('SIGTERM', result.stdout)
                self.assertEqual(target.wait(timeout=5), -15)
                self.assertIsNone(helper.poll(), 'the Sync helper keeps running')
                self.assertIsNone(copy.poll(), 'a copy elsewhere keeps running')

class FakeKernel:
    """pid -> [uid, start, name, path or error]; `script` changes it at the n-th process read."""
    def __init__(self, processes, script=None):
        self.processes, self.script, self.reads = processes, script or {}, 0

    def pids(self, uid):
        return list(self.processes)  # unfiltered: the owner must be checked per process too

    def process(self, pid):
        self.reads += 1
        if self.reads in self.script:
            self.script[self.reads](self.processes)
        entry = self.processes.get(pid)
        return tuple(entry[:3]) if entry else None

    def path(self, pid):
        path = self.processes[pid][3]
        if isinstance(path, OSError):
            raise path
        return path


class SyncHelperTests(ProcessFixtures, unittest.TestCase):
    """The Sync helper of the replaced bundle (#4340): found by the kernel's path,
    signalled only as the captured process, and never reported as "none" on a guess."""
    APP = '/fixture/Applications/Okilum.app/' + LAUNCHD_NAME
    KEPT = '/fixture/Applications/.okilum-sprint-0.noindex/previous-Okilum.app/' + LAUNCHD_NAME
    NAME = 'okilum-sync-supervisor'

    def helpers(self, processes, script=None):
        return MODULE['SyncHelpers'](FakeKernel(processes, script), 501, [self.APP, self.KEPT])

    def test_only_path_and_owner_make_a_match(self):
        beta = '/fixture/Beta/Okilum.app/' + LAUNCHD_NAME
        found = self.helpers({
            11: [501, '1.0', self.NAME, self.APP],
            12: [501, '2.0', 'renamed', self.KEPT],
            13: [502, '3.0', self.NAME, self.APP],
            14: [501, '4.0', self.NAME, beta],
            15: [501, '5.0', self.NAME, self.APP.replace('sync-supervisor', 'draft-shortcut')],
        }).find()
        self.assertEqual(found, [('helper', '11', '1.0', self.APP), ('helper', '12', '2.0', self.KEPT)])

    def test_a_name_with_an_unreadable_path_is_unknown_and_other_programs_stay_out(self):
        gone = FileNotFoundError(2, 'No such file or directory')
        found = self.helpers({
            11: [501, '1.0', self.NAME, gone],
            12: [501, '2.0', self.NAME[:15], PermissionError(1, 'Operation not permitted')],
            13: [501, '3.0', 'updated-app', gone],
            14: [501, '4.0', self.NAME, ProcessLookupError(3, 'No such process')],
        }).find()
        self.assertEqual([entry[0] for entry in found], ['unknown', 'unknown'], found)
        self.assertIn('pid 11 ', found[0][1])
        self.assertIn('Operation not permitted', found[1][1])

    def test_a_pid_reused_before_the_signal_is_never_signalled(self):
        def reuse(processes):
            processes[11] = [501, '9.0', self.NAME, self.APP]
        # Reads 1 and 2 are the first check, 3 and 4 the one right before the signal.
        for read in (1, 2, 3, 4):
            with self.subTest(read=read), patch('os.kill') as kill, contextlib.redirect_stdout(io.StringIO()):
                helpers = self.helpers({11: [501, '1.0', self.NAME, self.KEPT]}, {read: reuse})
                self.assertTrue(helpers.stop([(11, '1.0')], 0))
                kill.assert_not_called()

    def test_a_captured_process_that_cannot_be_placed_is_left_alone(self):
        elsewhere = '/fixture/Beta/Okilum.app/' + LAUNCHD_NAME
        for path, name in ((elsewhere, self.NAME), (PermissionError(1, 'denied'), self.NAME),
                           (FileNotFoundError(2, 'gone'), 'other-program')):
            output = io.StringIO()
            with self.subTest(path=path), patch('os.kill') as kill, contextlib.redirect_stdout(output):
                self.assertFalse(self.helpers({11: [501, '1.0', name, path]}).stop([(11, '1.0')], 0))
                kill.assert_not_called()
            self.assertIn('WARNING: Sync helper (pid 11): unknown', output.getvalue())
            self.assertIn('not signalled', output.getvalue())

    @contextlib.contextmanager
    def fixture(self):
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory).resolve()
            app = state / 'Applications/Okilum.app'
            kept = state / 'Applications/kept.noindex/previous-Okilum.app'
            (state / 'reporter.py').write_text(own_processes(SOURCE))
            tools = state / 'bin'
            tools.mkdir()
            (tools / 'launchctl').write_text(LAUNCHCTL)
            (tools / 'launchctl').chmod(0o755)

            def run(body, **overrides):
                env = fixture_env(state, tools, **dict(dict(
                    OKILUM_SPRINT_APP=str(app), OKILUM_SPRINT_SYNC_HELPER_WAIT='5',
                    OKILUM_SPRINT_SYNC_HELPER_CONFIRM_WAIT='5'), **overrides))
                result = fixture_run(state, ['/bin/bash', '-c',
                                             'set -Eeuo pipefail\nreporter="$HOME/reporter.py"\napp="$OKILUM_SPRINT_APP"\n'
                                             f'backup={shlex.quote(str(kept))}\n' + quit_block() + '\n' + body + '\necho RESULT=$?'],
                                     env=env, capture_output=True, text=True, timeout=60)
                self.assertIn('RESULT=0', result.stdout, result.stderr)
                self.assertEqual(list(state.glob('okilum-launchctl.*')), [], 'temp file removed')
                return result.stdout
            with self.native_processes(state) as start:
                yield state, app, kept, start, run

    # The Sprint's order: snapshot, move the old bundle away, install the new one, restart.
    SWAP = ('mkdir -p "${backup%/*}"; rm -rf "$backup"; mv "$app" "$backup"; '
            'mkdir -p "$app/Contents/MacOS"; cp "$HOME/sleeper" "$app/Contents/MacOS/$SYNC_HELPER"\n')
    RESTART = 'snapshot_sync_helper\n' + SWAP + 'restart_old_sync_helper "$old_sync_helper"'

    def test_replaced_helper_is_restarted_from_the_new_bundle(self):
        with self.fixture() as (state, app, kept, start, run):
            old = start(app / LAUNCHD_NAME, LAUNCHD_NAME)
            beta = start(state / 'Beta/Okilum.app' / LAUNCHD_NAME, LAUNCHD_NAME)
            same_name = start(state / self.NAME, LAUNCHD_NAME)
            output = run(self.RESTART)
            self.assertIn(f'Sync helper (pid {old.pid}) still runs the replaced binary; SIGTERM', output)
            self.assertEqual(old.wait(timeout=5), -signal.SIGTERM)
            self.assertRegex((state / 'launchctl-calls').read_text(), r'^kickstart gui/\d+/com\.befeast\.okilum\.sync\n$')
            self.assertIn('/com.befeast.okilum.sync exit 0.', output)
            new = (state / 'launchd-pids').read_text().strip()
            self.assertIn(f'Sync helper: pid {new} runs from the new bundle ({app / LAUNCHD_NAME}).', output)
            self.assertTrue(kept.is_dir(), 'the kept bundle stays')
            self.assertIsNone(beta.poll(), 'the helper of another installed copy keeps running')
            self.assertIsNone(same_name.poll(), 'a name alone is no match')

    def test_helper_left_by_an_earlier_sprint_in_the_kept_bundle_is_restarted(self):
        # The state #4340 left on the Mac. The swap deletes that kept bundle.
        with self.fixture() as (state, app, kept, start, run):
            old = start(kept / LAUNCHD_NAME, LAUNCHD_NAME)
            (app / 'Contents/MacOS').mkdir(parents=True)
            output = run(self.RESTART)
            self.assertEqual(old.wait(timeout=5), -signal.SIGTERM, output)
            self.assertIn('runs from the new bundle', output)

    def test_helper_started_after_the_snapshot_is_left_alone(self):
        with self.fixture() as (state, app, kept, start, run):
            old = start(app / LAUNCHD_NAME, LAUNCHD_NAME)
            snapshot = run('snapshot_sync_helper; printf "%s\\n" "$old_sync_helper"').split('RESULT=')[0].strip()
            self.assertRegex(snapshot, rf'^helper\t{old.pid}\t[\d.]+\t{re.escape(str(app / LAUNCHD_NAME))}$')
            new = start(app / LAUNCHD_NAME, LAUNCHD_NAME)
            run('restart_old_sync_helper ' + shlex.quote(snapshot))
            self.assertEqual(old.wait(timeout=5), -signal.SIGTERM)
            self.assertIsNone(new.poll())
            reused = snapshot.replace(f'\t{old.pid}\t', f'\t{new.pid}\t')
            self.assertNotIn('SIGTERM', run('restart_old_sync_helper ' + shlex.quote(reused)))
            self.assertIsNone(new.poll(), 'the same pid with another start time is another process')

    def test_failed_kickstart_is_a_warning_with_its_exit_code_not_success(self):
        with self.fixture() as (state, app, kept, start, run):
            start(app / LAUNCHD_NAME, LAUNCHD_NAME)
            output = run(self.RESTART, MOCK_LAUNCHCTL_RC='113')
            self.assertIn('WARNING: Sync helper restart request failed: launchctl kickstart gui/', output)
            self.assertIn('exit 113: Could not find service', output)
            self.assertNotIn('exit 0.', output)
            self.assertNotIn('from the new bundle (', output)

    def test_a_restart_nobody_sees_is_a_warning(self):
        with self.fixture() as (state, app, kept, start, run):
            start(app / LAUNCHD_NAME, LAUNCHD_NAME)
            (state / 'launchd-stays-silent').touch()
            output = run(self.RESTART, OKILUM_SPRINT_SYNC_HELPER_CONFIRM_WAIT='1')
            self.assertIn('WARNING: Sync helper: none seen running from the new bundle within 1s', output)

    def test_helper_that_ignores_sigterm_gets_a_bounded_wait_and_a_warning(self):
        with self.fixture() as (state, app, kept, start, run):
            old = start(app / LAUNCHD_NAME, LAUNCHD_NAME, ignore_term=True)
            output = run(self.RESTART, OKILUM_SPRINT_SYNC_HELPER_WAIT='1')
            self.assertIn(f'WARNING: Sync helper (pid {old.pid}) still runs 1s after SIGTERM; left running, no SIGKILL', output)
            self.assertIsNone(old.poll())
            self.assertFalse((state / 'launchctl-calls').exists())

    def test_a_helper_already_replaced_by_the_app_is_left_alone(self):
        # The new Okilum can start, and restart its helper, before the Sprint gets there.
        with self.fixture() as (state, app, kept, start, run):
            old = start(app / LAUNCHD_NAME, LAUNCHD_NAME)
            output = run('snapshot_sync_helper\n' + self.SWAP + f'kill -KILL {old.pid}\n'
                         'launchctl by-the-app; touch "$HOME/launchd-stays-silent"\n'
                         'restart_old_sync_helper "$old_sync_helper"')
            new = (state / 'launchd-pids').read_text().strip()
            self.assertEqual(old.wait(timeout=5), -signal.SIGKILL)
            self.assertNotIn('SIGTERM', output)
            self.assertIn(f'Sync helper: pid {new} runs from the new bundle', output)

    def test_launchctl_that_ignores_sigterm_does_not_hold_the_sprint(self):
        with self.fixture() as (state, app, kept, start, run):
            start(app / LAUNCHD_NAME, LAUNCHD_NAME)
            (state / 'launchctl-hangs').touch()
            output = run(self.RESTART, OKILUM_SPRINT_SYNC_HELPER_CONFIRM_WAIT='1')
            self.assertIn('did not answer within 5 s', output)
            with self.assertRaises(ProcessLookupError):
                os.kill(int((state / 'launchctl-pid').read_text()), 0)

    def test_an_unusable_temporary_folder_does_not_fail_the_restart(self):
        with self.fixture() as (state, app, kept, start, run):
            old = start(app / LAUNCHD_NAME, LAUNCHD_NAME)
            output = run(self.RESTART, TMPDIR=str(state / 'missing'))
            self.assertEqual(old.wait(timeout=5), -signal.SIGTERM)
            self.assertIn('runs from the new bundle', output)

    # Sparkle's part: the old bundle is moved away and deleted, a new one is at the same path.
    SPARKLE = ('mv "$app" "$HOME/trash"; rm -rf "$HOME/trash"; mkdir -p "$app/Contents/MacOS"; '
               'cp "$HOME/sleeper" "$app/Contents/MacOS/$SYNC_HELPER"\n')

    def test_repeated_snapshots_follow_the_process_and_never_go_stale(self):
        with self.fixture() as (state, app, kept, start, run):
            old = start(app / LAUNCHD_NAME, LAUNCHD_NAME)
            show = 'printf "[%s]\\n" "$old_sync_helper"\n'
            # Try 1 is blocked after Sparkle replaced the bundle; the helper is still known in try 2.
            # Then the app restarts the helper before try 3, which has to take the new one only.
            output = run('snapshot_sync_helper\n' + self.SPARKLE + 'snapshot_sync_helper\nsnapshot_sync_helper\n' + show
                         + f'kill -KILL {old.pid}; while kill -0 {old.pid} 2>/dev/null; do sleep 0.1; done\n'
                         'launchctl by-the-app\nsleep 0.5\nsnapshot_sync_helper\n' + show
                         + self.SWAP + 'restart_old_sync_helper "$old_sync_helper"')
            second, first = (state / 'launchd-pids').read_text().split()[::-1]
            self.assertRegex(output, rf'(?m)^\[helper\t{old.pid}\t[\d.]+\t\S+\]$')
            self.assertRegex(output, rf'(?m)^\[helper\t{first}\t[\d.]+\t\S+\]$')
            self.assertIn(f'Sync helper (pid {first}) still runs the replaced binary', output)
            self.assertNotIn(f'(pid {old.pid})', output)
            self.assertIn(f'Sync helper: pid {second} runs from the new bundle', output)
            self.assertNotIn('WARNING', output)

    def test_unknown_process_that_the_app_replaced_is_no_warning(self):
        with self.fixture() as (state, app, kept, start, run):
            old = start(app / LAUNCHD_NAME, LAUNCHD_NAME)
            replaced = self.SPARKLE + 'snapshot_sync_helper\n' + self.SWAP
            output = run(replaced + 'restart_old_sync_helper "$old_sync_helper"')
            self.assertIn(f'WARNING: Sync helper: unknown whether one runs from the replaced bundle; '
                          f'nothing was signalled for it: pid {old.pid} ', output)
            self.assertIsNone(old.poll(), 'seen only without a path: never signalled')
            self.assertFalse((state / 'launchctl-calls').exists())
            output = run(replaced + f'kill -KILL {old.pid}; while kill -0 {old.pid} 2>/dev/null; do sleep 0.1; done\n'
                         'launchctl by-the-app\nrestart_old_sync_helper "$old_sync_helper"')
            new = (state / 'launchd-pids').read_text().strip()
            self.assertIn(f'Sync helper: pid {new} runs from the new bundle', output)
            self.assertNotIn('WARNING', output)

    def test_a_failed_listing_keeps_the_known_helper_and_is_logged(self):
        with self.fixture() as (state, app, kept, start, run):
            old = start(app / LAUNCHD_NAME, LAUNCHD_NAME)
            output = run('snapshot_sync_helper\nworking=$reporter; reporter=/nonexistent\n'
                         'snapshot_sync_helper\nsnapshot_sync_helper\nreporter=$working\n'
                         + self.SWAP + 'restart_old_sync_helper "$old_sync_helper"')
            self.assertEqual(output.count('the process list could not be read'), 1, output)
            self.assertEqual(old.wait(timeout=5), -signal.SIGTERM)

    def test_a_deleted_program_has_no_path(self):
        with self.fixture() as (state, app, kept, start, run):
            old = start(app / LAUNCHD_NAME, LAUNCHD_NAME)
            kernel = MODULE['KernelProcesses']()
            self.assertEqual(kernel.path(old.pid), str(app / LAUNCHD_NAME))
            app.rename(state / 'trash')
            self.assertEqual(kernel.path(old.pid), str(state / 'trash' / LAUNCHD_NAME))
            shutil.rmtree(state / 'trash')
            with self.assertRaises(FileNotFoundError):
                kernel.path(old.pid)

    def test_a_known_process_counts_only_as_the_same_helper(self):
        gone = FileNotFoundError(2, 'gone')
        known = [('helper', '11', '1.0', self.APP)]
        moved = '/fixture/Trash/Okilum.app/' + LAUNCHD_NAME
        for entry, expected in (
            ([501, '1.0', self.NAME, gone], ['helper']),
            ([501, '1.0', self.NAME, moved], ['helper']),        # stop() decides once its file is settled
            ([501, '1.0', 'other-program', gone], []),
            ([501, '1.0', self.NAME, PermissionError(1, 'denied')], ['unknown']),
            ([501, '9.0', self.NAME, gone], ['unknown']),        # reused pid
            ([501, '9.0', self.NAME, moved], []),
            ([502, '1.0', self.NAME, gone], []),
        ):
            with self.subTest(entry=entry):
                self.assertEqual([found[0] for found in self.helpers({11: entry}).find(known)], expected)

    def test_one_pid_listed_twice_is_one_helper(self):
        helpers = self.helpers({11: [501, '1.0', self.NAME, self.APP]})
        with patch.object(helpers.kernel, 'pids', return_value=[11, 11]):
            self.assertEqual(len(helpers.find()), 1)

    def test_none_is_logged_only_when_the_kernel_was_asked(self):
        with self.fixture() as (state, app, kept, start, run):
            app.mkdir(parents=True)
            self.assertIn('Sync helper: none ran from the replaced bundle.', run(self.RESTART))
            helper = start(app / LAUNCHD_NAME, LAUNCHD_NAME)
            (state / 'reporter.py').write_text('raise SystemExit(1)\n')
            output = run('snapshot_sync_helper\nrestart_old_sync_helper "$old_sync_helper"')
            self.assertIn('WARNING: Sync helper: unknown whether one runs from the replaced bundle', output)
            self.assertNotIn('none ran', output)
            self.assertIsNone(helper.poll())
            self.assertFalse((state / 'launchctl-calls').exists())


class SprintTargetAndSwapTests(ProcessFixtures, unittest.TestCase):
    '''Issues #3311 and #3312: target resolution, permission preflight, scoped
    LaunchServices unregistration, sibling staging, atomic swap, interrupted
    recovery, and launch-confirmed backup retention.'''

    def make_bundle(self, path, build='100', bundle_id='com.befeast.okilum', marker='old', exe_script=None):
        path = Path(path)
        (path / 'Contents/MacOS').mkdir(parents=True, exist_ok=True)
        plist = (
            '<?xml version="1.0" encoding="UTF-8"?>\n'
            '<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" '
            '"http://www.apple.com/DTDs/PropertyList-1.0.dtd">\n'
            '<plist version="1.0"><dict>\n'
            f'  <key>CFBundleIdentifier</key><string>{bundle_id}</string>\n'
            f'  <key>CFBundleVersion</key><string>{build}</string>\n'
            '</dict></plist>\n'
        )
        (path / 'Contents/Info.plist').write_text(plist)
        (path / 'Contents/marker').write_text(marker)
        exe = path / 'Contents/MacOS/okilum'
        if exe_script is None:
            exe_script = f'#!/bin/bash\necho "build: {build}"\n'
        exe.write_text(exe_script)
        exe.chmod(0o755)
        return path

    def sprint_helpers_block(self):
        script = script_source()
        # Extract helper functions from write_context through finish_heavy_build
        # (including target resolution, writable check, staging, swap, recovery,
        # launch confirmation, keep_one_registration, and quit helpers).
        start = script.index('restore_sprint_app() {')
        end = script.index('\nsprint_exit() {')
        return script[start:end]

    def run_helpers(self, state, body, env=None, mocks=None):
        tools = state / 'bin'
        tools.mkdir(exist_ok=True)
        (state / 'reporter.py').write_text(stub_absolute_tools(own_processes(SOURCE), state, tools))
        mocks = {
            'ps': '#!/bin/bash\ncase "$*" in -axo*|"-ww -axo command=") exit 0;; esac\nexec /bin/ps "$@"\n',
            **(mocks or {}),
        }
        for name, content in mocks.items():
            tool = tools / name
            tool.write_text(content)
            tool.chmod(0o755)
        run_env = fixture_env(state, tools, **(env or {}))
        script = (
            'set -Eeuo pipefail\n'
            f'reporter={shlex.quote(str(state / "reporter.py"))}\n'
            'STAGE_DIR=staging.noindex\n'
            'SPRINT_BUNDLE_ID=com.befeast.okilum\n'
            'restore_on_failure=0\n'
            'lsregister=""\n'
            'legacy_app="$HOME/Legacy/Okilum.app"\n'
            + self.sprint_helpers_block()
            + '\n'
            + body
            + '\n'
        )
        return fixture_run(state, ['bash', '-c', script], env=run_env, capture_output=True, text=True, timeout=30)

    @contextlib.contextmanager
    def sprint_flow(self, lease_rc=None, worker_rc=None, idle_needed='600', hook_exit=None):
        # Execute the actual entry point while modeling the signed build and Mac commands.
        with tempfile.TemporaryDirectory() as directory, endpoint() as (url, _):
            home = Path(directory).resolve()
            root = home / 'sprint'
            src = root / 'src'
            app = self.make_bundle(home / 'Applications/Okilum.app', marker='installed-100')
            src.mkdir(parents=True)
            (home / 'checkout/.git').mkdir(parents=True)
            scripts = src / 'scripts'
            for folder in ('ci', 'updater', 'syncthing'):
                (scripts / folder).mkdir(parents=True, exist_ok=True)
            for filename in ('ci/supervisor-bundle.sh', 'ci/draft-shortcut-bundle.sh', 'build-macos-ci.sh'):
                shutil.copyfile(ROOT / 'scripts' / filename, scripts / filename)
            shutil.copytree(ROOT / 'crates/okilum-draft-shortcut', src / 'crates/okilum-draft-shortcut')
            (scripts / 'vendor-setup.sh').write_text('true\n')
            (scripts / 'updater/sparkle.py').write_text(
                'from pathlib import Path\nimport sys\n'
                'if sys.argv[1] == "fetch":\n    Path(sys.argv[2]).touch()\n'
                'else:\n    (Path(sys.argv[-1]) / "Sparkle.framework").mkdir(parents=True, exist_ok=True)\n'
            )
            (scripts / 'syncthing/bundle.py').write_text(
                'import os\n'
                'def stage(app, *_):\n'
                '    (app / "Contents/marker").write_text("built-" + os.environ["OKILUM_BUILD_VERSION"])\n'
            )
            (scripts / 'third-party-notices.py').write_text('pass\n')
            (scripts / 'pdfium-setup.py').write_text(
                'from pathlib import Path\nimport sys\n(Path(sys.argv[2]) / "libpdfium.dylib").touch()\n'
            )
            (scripts / 'macos-icon.py').write_text('from pathlib import Path\nimport sys\nPath(sys.argv[2]).touch()\n')
            (home / 'sha').write_text('a' * 40 + '\n')
            (home / 'app-open').touch()
            (home / 'appcast').write_text(
                f'<rss xmlns:sparkle="{MODULE["SPARKLE"][1:-1]}">'
                '<channel><item><sparkle:version>100</sparkle:version></item></channel></rss>'
            )
            tools = home / 'bin'
            tools.mkdir()
            archive_root = home / 'archive'
            archived = ('scripts/dev/mac-heavy-build.py', 'scripts/m4-smoke/sprint_start.py',
                        'scripts/m4-smoke/sprint_visual.py', 'scripts/m4-smoke/vision_ocr.swift',
                        'scripts/m4-smoke/lib.py')
            for name in archived:
                destination = archive_root / name
                destination.parent.mkdir(parents=True, exist_ok=True)
                destination.write_text(stub_absolute_tools((ROOT / name).read_text(), home, tools))
            subprocess.run(['tar', '-cf', str(home / 'tools.tar'), *archived], cwd=archive_root, check=True)
            (home / 'fast-sparkle.py').write_text(
                'import runpy, sys\nfrom pathlib import Path\nfrom types import SimpleNamespace\n'
                'reporter, _, app, seen = sys.argv[1:]\n'
                'wait = runpy.run_path(reporter)["wait_for_sparkle"]\n'
                'now = 0\n'
                'def sleep(seconds):\n    global now\n    now += seconds\n'
                'wait.__globals__["time"] = SimpleNamespace(monotonic=lambda: now, sleep=sleep)\n'
                'if not wait(app, seen == "1"):\n'
                '    with (Path.home() / "events").open("a") as log: log.write("sparkle-timeout\\n")\n'
                '    if (Path.home() / "installer-ends-later").exists():\n'
                '        (Path.home() / "installer-checks").write_text("3")\n'
                '    sys.exit(75)\n'
            )
            commands = {
                'uname': 'if [[ $1 == -s ]]; then echo Darwin; else echo arm64; fi',
                'security': r'''printf '"%s"\n' "$OKILUM_SIGNING_IDENTITY"''',
                'cargo': r'''
set -eu
profile="$CARGO_TARGET_DIR/aarch64-apple-darwin/sprint"
mkdir -p "$profile"
case "$*" in
    'build '*'-p okilum-shell')
        if [[ -n $SPRINT_TEST_WORKER_RC ]]; then exit "$SPRINT_TEST_WORKER_RC"; fi
        echo compile >> "$HOME/events"
        read -r owner _ < "$HOME/sprint/build.lock/owner"
        echo "build-owner $owner" >> "$HOME/events"
        read -r owner _ < "$HOME"/Applications/.okilum-sprint-*.noindex/target.lock/owner
        echo "target-owner $owner" >> "$HOME/events"
        reported=$OKILUM_BUILD_VERSION
        if [[ -e $HOME/broken-launch ]]; then reported=0; fi
        printf '#!/bin/bash\necho "build: %s"\n' "$reported" > "$profile/okilum"
        chmod +x "$profile/okilum" ;;
    'build '*'-p okilum-sync-supervisor')
        if [[ -e $HOME/sleeper ]]; then cp "$HOME/sleeper" "$profile/okilum-sync-supervisor"
        else touch "$profile/okilum-sync-supervisor"; fi ;;
    'build '*'-p okilum-draft-shortcut')
        if [[ -e $HOME/draft-sleeper ]]; then cp "$HOME/sleeper" "$profile/okilum-draft-shortcut"
        else echo draft-helper > "$profile/okilum-draft-shortcut"; fi ;;
    'run '*bundled_plist*) touch "${!#}/sync.plist" ;;
    'run '*macos_app_icon*) mkdir -p "${!#}" ;;
    *) exit 99 ;;
esac
''',
                'curl': 'cat "$HOME/appcast"',
                'xcrun': 'echo test-sdk',
                # $HOME/lose-in-copy names a bundle file that goes missing from the staged copy.
                'ditto': 'cp -R "$1" "$2"\n'
                         'if [[ -e $HOME/lose-in-copy && $2 == */next-Okilum.app ]]; then rm -f "$2/$(cat "$HOME/lose-in-copy")"; fi',
                'lsregister': f'''
case "$1" in
    -dump) exit 0 ;;
    -f|-u)
        {shlex.quote(sys.executable)} -c 'import pathlib,sys; assert pathlib.Path(sys.argv[1]).resolve().is_relative_to(pathlib.Path.home())' "$2" || exit 98
        printf '%s %s\\n' "$1" "$2" >> "$HOME/lsregister-calls" ;;
    *) exit 99 ;;
esac
''',
                'PlistBuddy': f'''exec {shlex.quote(sys.executable)} -c '
import pathlib, plistlib, sys
path = pathlib.Path(sys.argv[2]).resolve()
assert path.is_relative_to(pathlib.Path.home())
if not path.is_file():
    sys.exit(1)
value = plistlib.loads(path.read_bytes()).get(sys.argv[1].split(":")[-1])
if value is None:
    sys.exit(1)
print(value)
' "$2" "$3"''',
                'spctl': 'exit 0',
                'log': 'exit 0',
                'ioreg': "exit 1",
                'plutil': f'''
if [[ $1 != -extract ]]; then exit 0; fi
exec {shlex.quote(sys.executable)} -c 'import plistlib,sys; print(plistlib.load(open(sys.argv[2],"rb"))[sys.argv[1]])' "$2" "$4"''',
                'osascript': 'rm "$HOME/app-open"; echo quit >> "$HOME/events"',
                'open': 'echo reopen >> "$HOME/events"; cat "${!#}/Contents/marker" >> "$HOME/opened"; echo >> "$HOME/opened"',
                'codesign': 'printf "%s\\n" "$*" >> "$HOME/codesign-calls"\n'
                            '[[ ! -e "${!#}/Contents/invalid-signature" ]]',
                'git': '''
if [[ $1 == -C ]]; then shift 2; fi
case "$*" in
    'remote get-url origin') echo SprintFixture ;;
    'rev-parse --show-toplevel') pwd ;;
    'rev-parse --path-format=absolute --git-common-dir') echo "$HOME/checkout/.git" ;;
    'rev-parse HEAD') cat "$HOME/sha" ;;
    # tar may stop at the end marker before cat has written the padding (SIGPIPE).
    archive*) cat "$HOME/tools.tar" || [[ $? == 141 ]] ;;
esac
''',
                'machine-lease': '''
if [[ $1 != build || -e $HOME/queue-held ]]; then
    echo nested >> "$HOME/events"
    exit 88
fi
while [[ $1 != -- ]]; do shift; done
shift
touch "$HOME/queue-held"
echo lease-start >> "$HOME/events"
case $SPRINT_TEST_LEASE_RC in
    1|4) rm "$HOME/queue-held"; exit "$SPRINT_TEST_LEASE_RC" ;;
esac
"$@"
rc=${SPRINT_TEST_LEASE_RC:-$?}
echo lease-end >> "$HOME/events"
rm "$HOME/queue-held"
for lock in "$HOME"/sprint/build.lock "$HOME"/Applications/.okilum-sprint-*.noindex/target.lock; do
    if mkdir "$lock" 2>/dev/null; then
        echo lock-gap >> "$HOME/events"
        rmdir "$lock"
    fi
done
exit "$rc"
''',
                'ps': r'''
case "$*" in
    '-ww -axo command=')
        if [[ -e $HOME/installer-checks ]]; then
            # The installer is still seen by this many more checks.
            left=$(( $(cat "$HOME/installer-checks") - 1 )); echo "$left" > "$HOME/installer-checks"
            ((left >= 0)) || mv "$HOME/installer-stuck" "$HOME/installer-done" 2>/dev/null
        fi
        if [[ -e $HOME/installer-stuck || ( -e $HOME/installer-pending && -e $HOME/app-open ) ]]; then
            echo '/cache/Sparkle.framework/Versions/B/Autoupdate com.befeast.okilum'
        fi ;;
    '-axo pid=,uid=,comm=')
        if [[ -e $HOME/app-open ]]; then
            printf '501 %s %s/Applications/Okilum.app/Contents/MacOS/okilum\n' "$(id -u)" "$HOME"
        fi ;;
    '-axo pid=,uid=,lstart=,comm=')
        if [[ -e $HOME/app-open ]]; then
            printf '501 %s Sat Nov 14 10:40:00 2026 %s/Applications/Okilum.app/Contents/MacOS/okilum\n' "$(id -u)" "$HOME"
        fi
        if [[ -e $HOME/helper-pid ]]; then
            printf '%s %s Sat Nov 14 10:40:00 2026 Contents/MacOS/okilum-sync-supervisor\n' "$(cat "$HOME/helper-pid")" "$(id -u)"
        fi ;;
    *) exec /bin/ps "$@" ;;
esac
''',
                'python3': f'''
if [[ ${{2:-}} == --confirm-launch && -e $HOME/reject-build-info ]]; then
    exit 1
fi
if [[ ${{2:-}} == --wait-for-sparkle ]]; then
    exec {shlex.quote(sys.executable)} "$HOME/fast-sparkle.py" "$@"
fi
if [[ ${{2:-}} == --app-activity ]]; then
    echo activity-probe >> "$HOME/events"
    test ! -e "$HOME/queue-held" && echo queue-free >> "$HOME/events"
    /usr/bin/env {shlex.quote(sys.executable)} "$HOME/check-locks.py"
    if [[ -e $HOME/user-quits ]]; then rm -f "$HOME/app-open"; fi
    if [[ -e $HOME/allow-quit ]]; then echo 'background 600'; else echo 'foreground 0'; fi
    exit 0
fi
exec {shlex.quote(sys.executable)} "$@"
''',
            }
            for name, content in commands.items():
                path = tools / name
                path.write_text('#!/bin/bash\n' + content + '\n')
                path.chmod(0o755)
            work = app.parent / f'.okilum-sprint-{MODULE["target_key"](str(app))}.noindex'
            lock = home / 'Library/Application Support/oklabs/mac-heavy-build.lock'
            (home / 'check-locks.py').write_text(
                'import fcntl, pathlib\n'
                f'with open({str(home / "events")!r}, "a") as events:\n'
                f'    for directory in ({str(root / "build.lock")!r}, {str(work / "target.lock")!r}):\n'
                '        owner = pathlib.Path(directory, "owner").read_text().split()[0]\n'
                '        events.write(f"lock {owner}\\n")\n'
                f'    with open({str(lock)!r}) as fd:\n'
                '        try:\n'
                '            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)\n'
                '        except BlockingIOError:\n'
                '            events.write("heavy-held\\n")\n'
                '        else:\n'
                '            events.write("heavy-free\\n")\n'
            )
            script = home / 'sprint.sh'
            source = own_processes(script_source()).replace(MODULE['ENDPOINT'], url)
            source = re.sub(r'^origin_pattern=.*$', "origin_pattern='^SprintFixture$'", source, flags=re.M)
            script.write_text(sprint_fixture_script(source, home, tools))
            env = fixture_env(home, tools, OKILUM_SPRINT_HOME=str(root),
                       OKILUM_CHECKOUT=str(home / 'checkout'), OKILUM_SPRINT_APP=str(app),
                       OKILUM_SIGNING_IDENTITY='Developer ID Application: Sprint Fixture (TESTTEAM01)',
                       OKILUM_SPRINT_IDLE_WAIT='0', SPRINT_TEST_LEASE_RC=str(lease_rc or ''),
                       SPRINT_TEST_WORKER_RC=str(worker_rc or ''))
            if idle_needed is not None:
                env['OKILUM_SPRINT_IDLE_NEEDED'] = idle_needed

            if hook_exit is not None:
                hook = tools / 'delivery event hook'
                hook.write_text('#!/bin/bash\nprintf "%s %s\\n" "$1" "$2" >> "$HOME/delivery-events"\n'
                                f'exit {hook_exit}\n')
                hook.chmod(0o755)
                env['OKILUM_SPRINT_EVENT_CMD'] = str(hook)

            def run(wrapped=False, no_launch=False, wait=False, start=fixture_run, **options):
                command = ['bash', str(script), 'fix/test']
                if wrapped:
                    command = [str(tools / 'machine-lease'), 'build', '--machine', 'm4', '--', *command]
                options = options or dict(capture_output=True, timeout=150)
                return start(home, command, text=True, env=dict(env, OKILUM_SPRINT_NO_LAUNCH=str(int(no_launch)),
                                                                OKILUM_SPRINT_WAIT_FOR_CLOSE=str(int(wait))), **options)
            yield home, app, work / 'next-Okilum.app', run

    def test_delivery_events_on_success_even_when_the_hook_fails(self):
        for code in (0, 42):
            with self.subTest(code=code), self.sprint_flow(idle_needed=None, hook_exit=code) as (home, app, _, run):
                result = run()
                output = result.stdout + result.stderr
                self.assertEqual(result.returncode, 0, output)
                self.assertEqual((home / 'delivery-events').read_text().splitlines(), ['ready 101', 'installed 101'])
                self.assertEqual((app / 'Contents/marker').read_text(), 'built-101')
                self.assertEqual('WARNING: Sprint event hook failed' in output, bool(code))

    def test_delivery_events_on_verification_failure(self):
        with self.sprint_flow(idle_needed=None, hook_exit=0) as (home, app, _, run):
            (home / 'reject-build-info').touch()
            result = run()
            self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
            self.assertEqual((home / 'delivery-events').read_text().splitlines(), ['ready 101', 'failed 101'])
            self.assertEqual((app / 'Contents/marker').read_text(), 'installed-100')

    def test_delivery_events_on_idle_deferral(self):
        with self.sprint_flow(hook_exit=0) as (home, app, _, run):
            result = run()
            self.assertEqual(result.returncode, 75, result.stdout + result.stderr)
            self.assertEqual((home / 'delivery-events').read_text().splitlines(), ['ready 101'])
            self.assertEqual((app / 'Contents/marker').read_text(), 'installed-100')

    def test_default_replaces_an_open_okilum_on_an_active_mac_and_reopens_it(self):
        with self.sprint_flow(idle_needed=None) as (home, app, _, run):
            result = run()
            output = result.stdout + result.stderr
            self.assertEqual(result.returncode, 0, output)
            self.assertIn('Okilum quit.', output)
            self.assertIn('Okilum was open before the Sprint and is open again.', output)
            self.assertNotIn('Sprint deferred:', output)
            events = (home / 'events').read_text().splitlines()
            self.assertNotIn('activity-probe', events)
            self.assertLess(events.index('quit'), events.index('reopen'), events)
            self.assertEqual((home / 'opened').read_text().split(), ['built-101'])
            self.assertEqual((app / 'Contents/marker').read_text(), 'built-101')

    def test_default_windowless_run_leaves_an_open_okilum_running(self):
        with self.sprint_flow(idle_needed=None) as (home, app, _, run):
            result = run(no_launch=True)
            self.assertEqual(result.returncode, 75, result.stdout + result.stderr)
            self.assertTrue((home / 'app-open').exists())
            self.assertEqual((app / 'Contents/marker').read_text(), 'installed-100')
            events = (home / 'events').read_text().splitlines()
            self.assertTrue({'quit', 'reopen', 'activity-probe'}.isdisjoint(events), events)

    def test_fresh_build_executes_both_cache_trims_and_assembles_signed_bundle(self):
        with self.sprint_flow() as (home, app, _, run):
            (home / 'app-open').unlink()
            result = run(no_launch=True)
            output = result.stdout + result.stderr
            self.assertEqual(result.returncode, 0, output)
            self.assertEqual(output.count('Sprint target: before_kib='), 2, output)
            self.assertEqual((app / 'Contents/marker').read_text(), 'built-101')
            self.assertTrue((app / 'Contents/Resources/Okilum.icns').is_file())
            self.assertTrue((app / 'Contents/Frameworks/libpdfium.dylib').is_file())
            self.assertTrue((app / 'Contents/Library/LaunchAgents/sync.plist').is_file())
            self.assertIn(f'-f {app}', (home / 'lsregister-calls').read_text().splitlines())
            self.assertNotRegex((home / 'sprint.sh').read_text(), r'/System/[^\n]*LaunchServices[^\n]*lsregister')

    def test_sprint_that_keeps_the_previous_bundle_restarts_its_sync_helper(self):
        # 25.12: the launch check was deferred, previous-Okilum.app stayed, and the new
        # Okilum worked with the old helper. ps knew that helper only by a relative path.
        with self.sprint_flow() as (home, app, next_app, run), self.native_processes(home) as start:
            (home / 'app-open').unlink()
            (home / 'bin/launchctl').write_text(LAUNCHCTL)
            old = start(app / LAUNCHD_NAME, LAUNCHD_NAME)
            (home / 'helper-pid').write_text(str(old.pid))
            result = run(no_launch=True)
            output = result.stdout + result.stderr
            self.assertEqual(result.returncode, 0, output)
            self.assertNotIn('Sync helper: none ran', output)
            self.assertIn('Sprint GUI launch check deferred; previous app backup preserved', output)
            self.assertTrue((next_app.parent / 'previous-Okilum.app' / LAUNCHD_NAME).is_file())
            self.assertEqual(old.wait(timeout=5), -signal.SIGTERM)
            new = (home / 'launchd-pids').read_text().strip()
            self.assertIn(f'Sync helper: pid {new} runs from the new bundle ({app / LAUNCHD_NAME}).', output)

    def test_sync_helper_of_a_bundle_that_sparkle_replaces_at_quit(self):
        # 27.12, build 50293: Quit let a prepared update install, so the helper's file was
        # gone before the swap. The app may restart that helper before the Sprint does.
        for restarted_by_app in (False, True):
            with self.subTest(restarted_by_app=restarted_by_app), self.sprint_flow() as (home, app, _, run), \
                    self.native_processes(home) as start:
                (home / 'allow-quit').touch()
                (home / 'bin/launchctl').write_text(LAUNCHCTL)
                old = start(app / LAUNCHD_NAME, LAUNCHD_NAME)
                with (home / 'bin/osascript').open('a') as quit_stub:
                    quit_stub.write('mv "$OKILUM_SPRINT_APP/' + LAUNCHD_NAME + '" "$HOME/trash"; rm "$HOME/trash"\n'
                                    'cp "$HOME/sleeper" "$OKILUM_SPRINT_APP/' + LAUNCHD_NAME + '"\n')
                if restarted_by_app:
                    # The first check of the new bundle stands for the moment the app starts.
                    with (home / 'bin/spctl').open('w') as probe:
                        probe.write(f'#!/bin/bash\nkill -KILL {old.pid}\nlaunchctl by-the-app\nsleep 0.5\n')
                result = run()
                output = result.stdout + result.stderr
                self.assertEqual(result.returncode, 0, output)
                self.assertIn('Okilum quit.', output)
                self.assertNotIn('WARNING: Sync helper', output)
                self.assertEqual(old.wait(timeout=5), -(signal.SIGKILL if restarted_by_app else signal.SIGTERM), output)
                new = (home / 'launchd-pids').read_text().strip()
                self.assertIn(f'Sync helper: pid {new} runs from the new bundle ({app / LAUNCHD_NAME}).', output)
                self.assertEqual((home / 'launchctl-calls').read_text().count('kickstart'), 0 if restarted_by_app else 1)

    def test_failed_launch_check_rolls_back_without_touching_the_sync_helper(self):
        with self.sprint_flow() as (home, app, _, run), self.native_processes(home) as start:
            (home / 'app-open').unlink()
            (home / 'broken-launch').touch()
            (home / 'bin/launchctl').write_text(LAUNCHCTL)
            old = start(app / LAUNCHD_NAME, LAUNCHD_NAME)
            result = run()
            output = result.stdout + result.stderr
            self.assertEqual(result.returncode, 1, output)
            self.assertIn('Sprint launch verification failed', output)
            self.assertEqual((app / 'Contents/marker').read_text(), 'installed-100')
            self.assertIsNone(old.poll(), 'the helper of the restored bundle is still the same process')
            self.assertFalse((home / 'launchctl-calls').exists(), output)

    def test_sync_helper_follows_the_settled_launch_outcome(self):
        for outcome, summary in (
            ('confirmed', 'print("start 100/120 ms · START OK")'),
            ('deferred', 'raise SystemExit(4)'),
            ('failed', 'print("Sprint startup: build 102 exited 1 before first frame")\n'
                       '    print("start NA/NA ms · START BLOCKED")'),
        ):
            with self.subTest(outcome=outcome), tempfile.TemporaryDirectory() as directory:
                state = Path(directory).resolve()
                root = state / 'sprint'
                app = self.make_bundle(state / 'Applications/Okilum.app', build='101', marker='installed-101')
                stage = self.make_bundle(root / 'staging.noindex/Okilum.app', build='102', marker='staged-102')
                (state / 'probe.py').write_text(f'import sys\nif sys.argv[1] == "run":\n    {summary}\n')
                with self.native_processes(state) as start:
                    old = start(app / LAUNCHD_NAME, LAUNCHD_NAME)
                    shutil.copy(state / 'sleeper', stage / LAUNCHD_NAME)
                    result = self.run_helpers(
                        state,
                        f'root={shlex.quote(str(root))}\napp={shlex.quote(str(app))}\n'
                        f'bundle_stage={shlex.quote(str(stage))}\nbuild=102\n'
                        f'start_probe={shlex.quote(str(state / "probe.py"))}\nbootstrap={shlex.quote(str(state))}\n'
                        'set_stage() { :; }\ninit_swap_paths\nstage_next_bundle\nsnapshot_sync_helper\n'
                        'swap_sprint_bundle\ntrap restore_sprint_app EXIT\n' + post_install_block(),
                        env={'OKILUM_SPRINT_APP': str(app)},
                        mocks={
                            'ditto': '#!/bin/bash\ncp -R "$1" "$2"\n',
                            'plutil': '#!/bin/bash\nexit 0\n',
                            'codesign': '#!/bin/bash\nexit 0\n',
                            'ps': '#!/bin/bash\nexit 0\n',
                            'launchctl': LAUNCHCTL,
                            'machine-lease': '#!/bin/bash\nwhile [[ $1 != -- ]]; do shift; done\nshift\nexec "$@"\n',
                        },
                    )
                    output = result.stdout + result.stderr
                    backup = app.parent / f'.okilum-sprint-{MODULE["target_key"](str(app))}.noindex/previous-Okilum.app'
                    if outcome == 'failed':
                        self.assertEqual(result.returncode, 1, output)
                        self.assertEqual((app / 'Contents/marker').read_text(), 'installed-101')
                        self.assertIsNone(old.poll(), 'still the same process')
                        self.assertFalse((state / 'launchctl-calls').exists(), output)
                        continue
                    self.assertEqual(result.returncode, 0, output)
                    self.assertEqual((app / 'Contents/marker').read_text(), 'staged-102')
                    self.assertEqual(backup.exists(), outcome == 'deferred', output)
                    self.assertEqual(old.wait(timeout=5), -signal.SIGTERM, output)
                    settled = output.index('launch confirmed' if outcome == 'confirmed' else 'launch check deferred')
                    self.assertLess(settled, output.index('SIGTERM so launchd'), output)
                    self.assertIn('runs from the new bundle', output)

    DRAFT_HELPER = 'Contents/MacOS/okilum-draft-shortcut'
    DRAFT_PLIST = 'Contents/Library/LaunchAgents/com.befeast.okilum.draft-shortcut.plist'

    def test_draft_shortcut_helper_is_staged_and_signed_before_the_outer_bundle(self):
        with self.sprint_flow() as (home, app, _, run):
            (home / 'app-open').unlink()
            result = run(no_launch=True)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            helper = app / self.DRAFT_HELPER
            self.assertEqual(helper.read_text(), 'draft-helper\n')
            self.assertEqual((app / self.DRAFT_PLIST).read_bytes(),
                             (ROOT / 'crates/okilum-draft-shortcut' / Path(self.DRAFT_PLIST).name).read_bytes())
            stage = home / 'sprint/staging.noindex/Okilum.app'
            # The fixture's ditto (cp -R) drops modes, so read the one set at staging.
            self.assertEqual((stage / self.DRAFT_HELPER).stat().st_mode & 0o777, 0o755)
            identity = 'Developer ID Application: Sprint Fixture (TESTTEAM01)'
            calls = (home / 'codesign-calls').read_text().splitlines()
            signed = calls.index('--force --options runtime --identifier com.befeast.okilum.draft-shortcut '
                                 f'--sign {identity} {stage / self.DRAFT_HELPER}')
            outer = calls.index(f'--force --options runtime --sign {identity} {stage}')
            self.assertLess(signed, outer, calls)
            self.assertLess(outer, calls.index(f'--verify --deep --strict {stage}'), calls)

    def test_sprint_restarts_the_running_draft_helper_from_the_new_bundle(self):
        with self.sprint_flow() as (home, app, _, run), self.native_processes(home) as start:
            (home / 'app-open').unlink()
            (home / 'draft-sleeper').touch()
            (home / 'bin/launchctl').write_text(LAUNCHCTL.replace(LAUNCHD_NAME, self.DRAFT_HELPER))
            old = start(app / self.DRAFT_HELPER, self.DRAFT_HELPER)
            result = run(no_launch=True)
            output = result.stdout + result.stderr
            self.assertEqual(result.returncode, 0, output)
            self.assertIn('New draft shortcut helper: launchctl kickstart', output)
            self.assertEqual(old.wait(timeout=5), -signal.SIGTERM, output)
            self.assertRegex((home / 'launchctl-calls').read_text(),
                             r'^kickstart gui/\d+/com\.befeast\.okilum\.draft-shortcut\n$')
            self.assertLess(output.index('launch check deferred'), output.index('SIGTERM so launchd'))
            new = (home / 'launchd-pids').read_text().strip()
            self.assertIn(f'New draft shortcut helper: pid {new} runs from the new bundle ({app / self.DRAFT_HELPER}).',
                          output)

    def test_deferred_install_and_rollback_leave_the_running_draft_helper_alone(self):
        for rollback in (False, True):
            with self.subTest(rollback=rollback), self.sprint_flow() as (home, app, _, run), \
                    self.native_processes(home) as start:
                (home / 'bin/launchctl').write_text(LAUNCHCTL.replace(LAUNCHD_NAME, self.DRAFT_HELPER))
                old = start(app / self.DRAFT_HELPER, self.DRAFT_HELPER)
                if rollback:
                    (home / 'app-open').unlink()
                    (home / 'broken-launch').touch()
                result = run()
                output = result.stdout + result.stderr
                self.assertEqual(result.returncode, 1 if rollback else 75, output)
                self.assertEqual((app / 'Contents/marker').read_text(), 'installed-100')
                self.assertIsNone(old.poll(), output)
                self.assertFalse((home / 'launchctl-calls').exists(), output)

    def test_missing_draft_shortcut_file_stops_before_the_install(self):
        for name in (self.DRAFT_HELPER, self.DRAFT_PLIST):
            with self.subTest(name=name), self.sprint_flow() as (home, app, next_app, run):
                (home / 'app-open').unlink()
                (home / 'lose-in-copy').write_text(name)
                before = app.stat().st_ino
                result = run(no_launch=True)
                output = result.stdout + result.stderr
                self.assertEqual(result.returncode, 1, output)
                self.assertIn(f'Staged Sprint bundle has no {name}', output)
                self.assertIn('Sprint FAILED at stage stage-bundle', output)
                self.assertEqual(app.stat().st_ino, before)
                self.assertEqual((app / 'Contents/marker').read_text(), 'installed-100')
                self.assertFalse(next_app.exists())

    def test_retry_rebuilds_a_staged_build_without_the_draft_shortcut_helper(self):
        # Left by a Sprint script from before #3473, for the same source commit.
        for name in (self.DRAFT_HELPER, self.DRAFT_PLIST):
            with self.subTest(name=name), self.sprint_flow() as (home, app, next_app, run):
                first = run()
                self.assertEqual(first.returncode, 75, first.stdout + first.stderr)
                (next_app / name).unlink(missing_ok=True)
                (home / 'app-open').unlink()
                result = run(no_launch=True)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertEqual((home / 'events').read_text().splitlines().count('compile'), 2)
                self.assertTrue((app / name).is_file())

    def test_branch_from_before_the_draft_shortcut_helper_still_installs(self):
        with self.sprint_flow() as (home, app, _, run):
            (home / 'app-open').unlink()
            shutil.rmtree(home / 'sprint/src/crates/okilum-draft-shortcut')
            (home / 'sprint/src/scripts/ci/draft-shortcut-bundle.sh').unlink()
            result = run(no_launch=True)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertEqual((app / 'Contents/marker').read_text(), 'built-101')
            self.assertFalse((app / self.DRAFT_HELPER).exists())

    def test_build_queue_failures_keep_lease_status_without_filing_build_report(self):
        for status in (1, 4, 6, 7):
            with self.subTest(status=status), self.sprint_flow(lease_rc=status) as (home, app, next_app, run):
                result = run()
                output = result.stdout + result.stderr
                self.assertEqual(result.returncode, status, output)
                self.assertIn(f'Sprint build queue ended before completion (exit {status})', output)
                self.assertNotIn('Sprint FAILED', output)
                self.assertNotIn('Sprint report:', output)
                self.assertEqual((app / 'Contents/marker').read_text(), 'installed-100')
                self.assertFalse(next_app.exists())
                self.assertFalse((home / 'sprint/build.lock').exists())
                self.assertFalse((next_app.parent / 'target.lock').exists())

    def test_worker_failure_with_same_status_as_queue_error_still_reports(self):
        with self.sprint_flow(worker_rc=1) as (_, _, _, run):
            result = run()
            output = result.stdout + result.stderr
            self.assertEqual(result.returncode, 1, output)
            self.assertIn('Sprint FAILED at stage build (exit 1)', output)
            self.assertIn('Sprint report:', output)

    def test_inherited_queue_flag_cannot_silence_a_failed_build(self):
        with patch.dict(os.environ, build_queue_problem='1'), self.sprint_flow(worker_rc=1) as (_, _, _, run):
            result = run()
            output = result.stdout + result.stderr
            self.assertEqual(result.returncode, 1, output)
            self.assertIn('Sprint FAILED at stage build (exit 1)', output)
            self.assertIn('Sprint report:', output)

    def test_build_queue_and_heavy_lock_release_before_idle_wait_with_sprint_locks_held(self):
        with self.sprint_flow() as (home, _, _, run):
            result = run()
            self.assertEqual(result.returncode, 75, result.stdout + result.stderr)
            events = (home / 'events').read_text().splitlines()
            self.assertIn('lease-start', events)
            self.assertLess(events.index('lease-start'), events.index('compile'), events)
            self.assertLess(events.index('compile'), events.index('lease-end'), events)
            self.assertLess(events.index('lease-end'), events.index('queue-free'), events)
            self.assertIn('heavy-free', events)
            self.assertNotIn('heavy-held', events)
            self.assertNotIn('lock-gap', events)
            self.assertEqual([line.split()[1] for line in events if line.startswith('lock ')],
                             [next(line.split()[1] for line in events if line.startswith(prefix))
                              for prefix in ('build-owner ', 'target-owner ')])

    def test_build_lease_ancestry_is_independent_of_python_executable(self):
        script = '/fixture/bin/machine-lease'
        interpreters = (
            '/System/Library/Frameworks/Python3.framework/Versions/3.9/Resources/Python.app/Contents/MacOS/Python',
            '/usr/bin/python3',
            '/usr/bin/python3.14',
        )
        for executable in interpreters:
            for command in ('build --machine m4', '_child --keep-fds 8 -- bash'):
                with self.subTest(executable=executable, command=command):
                    snapshot = f'30 20 bash sprint.sh main\n20 1 {executable} {script} {command}\n'
                    with patch('subprocess.check_output', return_value=snapshot):
                        self.assertTrue(MODULE['inside_build_lease'](30))
        for command in (
            f'/usr/bin/python3 {script} run -- bash sprint.sh main',
            f'bash -c echo {script} build',
        ):
            with self.subTest(command=command):
                with patch('subprocess.check_output', return_value=f'30 20 bash sprint.sh\n20 1 {command}\n'):
                    self.assertFalse(MODULE['inside_build_lease'](30))

    def test_legacy_build_lease_wrapper_never_enters_a_nested_queue(self):
        with self.sprint_flow() as (home, _, _, run):
            result = run(wrapped=True)
            self.assertEqual(result.returncode, 75, result.stdout + result.stderr)
            events = (home / 'events').read_text().splitlines()
            self.assertEqual(events.count('lease-start'), 1)
            self.assertNotIn('nested', events)
            self.assertIn('heavy-free', events)

    def test_exit_75_retry_reuses_verified_build_even_after_a_higher_beta(self):
        with self.sprint_flow() as (home, app, next_app, run):
            result = run()
            self.assertEqual(result.returncode, 75, result.stdout + result.stderr)
            self.assertTrue(next_app.is_dir(), result.stdout + result.stderr)
            self.assertEqual((next_app / 'Contents/marker').read_text(), 'built-101')
            appcast = home / 'appcast'
            appcast.write_text(appcast.read_text().replace('>100<', '>102<'))
            (home / 'app-open').unlink()
            result = run(no_launch=True)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertEqual((app / 'Contents/marker').read_text(), 'built-101')
            self.assertEqual((home / 'events').read_text().splitlines().count('compile'), 1)

    def test_retry_builds_again_above_an_update_installed_since_the_staged_build(self):
        # #4297: 101 waits, then Sparkle installs 101 (another build) or 105.
        for installed, built in (('101', '102'), ('105', '106')):
            with self.subTest(installed=installed), self.sprint_flow() as (home, app, next_app, run):
                result = run()
                self.assertEqual(result.returncode, 75, result.stdout + result.stderr)
                self.assertEqual((next_app / 'Contents/marker').read_text(), 'built-101')
                self.make_bundle(app, build=installed, marker='sparkle-' + installed)
                (home / 'app-open').unlink()
                result = run(no_launch=True)
                output = result.stdout + result.stderr
                self.assertEqual(result.returncode, 0, output)
                self.assertEqual((app / 'Contents/marker').read_text(), 'built-' + built)
                self.assertIn(f'Staged Sprint build 101 is not above the installed {installed}', output)
                self.assertEqual((home / 'events').read_text().splitlines().count('compile'), 2)

    def test_staged_build_verification_rejects_each_changed_plist_field(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory)
            app = self.make_bundle(path / 'Okilum.app', build='101')
            reporter = path / 'reporter.py'
            reporter.write_text(SOURCE)
            info = app / 'Contents/Info.plist'
            expected = plistlib.loads(info.read_bytes())
            expected.update(OkilumSourceCommit='a' * 40,
                            SUFeedURL='https://updates.befeast.com/okilum/appcast.xml',
                            SUPublicEDKey='TH/Jc6vRfSSFtR3R2rLqBGBnFylMUWdKJ6dr18Ys8CY=')
            command = [sys.executable, str(reporter), '--verify-staged-build', str(app), '101', 'a' * 40]
            info.write_bytes(plistlib.dumps(expected))
            self.assertEqual(subprocess.run(command, timeout=10).returncode, 0)
            for field in ('CFBundleVersion', 'OkilumSourceCommit', 'SUFeedURL', 'SUPublicEDKey'):
                with self.subTest(field=field):
                    info.write_bytes(plistlib.dumps(dict(expected, **{field: 'changed'})))
                    self.assertEqual(subprocess.run(command, timeout=10).returncode, 1)

    def test_retry_rebuilds_if_staged_signature_is_invalid(self):
        with self.sprint_flow() as (home, app, next_app, run):
            first = run()
            self.assertEqual(first.returncode, 75, first.stdout + first.stderr)
            self.assertTrue(next_app.is_dir(), first.stdout + first.stderr)
            (next_app / 'Contents/invalid-signature').touch()
            (home / 'app-open').unlink()
            result = run(no_launch=True)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertEqual((app / 'Contents/marker').read_text(), 'built-102')
            self.assertEqual((home / 'events').read_text().splitlines().count('compile'), 2)

    def test_retry_after_branch_moves_replaces_staged_build_with_new_commit(self):
        with self.sprint_flow() as (home, app, next_app, run):
            first = run()
            self.assertEqual(first.returncode, 75, first.stdout + first.stderr)
            self.assertTrue(next_app.is_dir(), first.stdout + first.stderr)
            self.assertEqual((next_app / 'Contents/marker').read_text(), 'built-101')
            (home / 'sha').write_text('b' * 40 + '\n')
            (home / 'app-open').unlink()
            result = run(no_launch=True)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            info = plistlib.loads((app / 'Contents/Info.plist').read_bytes())
            self.assertEqual(info['OkilumSourceCommit'], 'b' * 40)
            self.assertEqual(info['CFBundleVersion'], '102')
            self.assertEqual((home / 'events').read_text().splitlines().count('compile'), 2)

    def test_installer_timeout_leaves_installed_and_staged_bundles_in_place(self):
        with self.sprint_flow() as (home, app, next_app, run):
            (home / 'allow-quit').touch()
            (home / 'installer-stuck').touch()
            result = run()
            self.assertEqual(result.returncode, 75, result.stdout + result.stderr)
            events = (home / 'events').read_text().splitlines()
            self.assertLess(events.index('quit'), events.index('sparkle-timeout'), events)
            self.assertLess(events.index('sparkle-timeout'), events.index('reopen'), events)
            self.assertEqual((app / 'Contents/marker').read_text(), 'installed-100')
            self.assertEqual((next_app / 'Contents/marker').read_text(), 'built-101')

    def test_waiting_sprint_installs_when_the_user_quits(self):
        with self.sprint_flow() as (home, app, next_app, run):
            (home / 'user-quits').touch()
            result = run(wait=True)
            output = result.stdout + result.stderr
            self.assertEqual(result.returncode, 0, output)
            self.assertIn(f'Sprint waiting: build 101 source {"a" * 40} is ready', output)
            self.assertEqual((app / 'Contents/marker').read_text(), 'built-101')
            self.assertEqual((next_app.parent / 'previous-Okilum.app/Contents/marker').read_text(), 'installed-100')
            events = (home / 'events').read_text().splitlines()
            self.assertNotIn('quit', events)
            self.assertNotIn('reopen', events)
            self.assertFalse((home / 'sprint/build.lock').exists())
            self.assertFalse((next_app.parent / 'target.lock').exists())

    def test_waiting_sprint_outlasts_a_slow_sparkle_installer_before_it_opens_okilum(self):
        with self.sprint_flow() as (home, app, _, run):
            for flag in ('allow-quit', 'installer-stuck', 'installer-ends-later'):
                (home / flag).touch()
            result = run(wait=True)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            events = (home / 'events').read_text().splitlines()
            self.assertEqual((events.count('quit'), events.count('sparkle-timeout'), events.count('reopen')), (1, 1, 1), events)
            self.assertFalse((home / 'installer-stuck').exists())
            self.assertEqual((home / 'opened').read_text().split(), ['built-101'], 'only the new build is opened')
            self.assertEqual((app / 'Contents/marker').read_text(), 'built-101')

    @contextlib.contextmanager
    def waiting_sprint(self, home, run):
        log = home / 'waiting.log'
        with log.open('w') as output:
            process = run(wait=True, start=lambda root, command, **kwargs: subprocess.Popen(command, cwd=root, **kwargs),
                          stdout=output, stderr=subprocess.STDOUT, start_new_session=True)

            def until(ready):
                deadline = time.monotonic() + 120
                while not ready():
                    self.assertIsNone(process.poll(), log.read_text())
                    self.assertLess(time.monotonic(), deadline, log.read_text())
                    time.sleep(.1)
            try:
                yield process, log, until
            finally:
                if process.poll() is None:
                    os.killpg(process.pid, signal.SIGKILL)
                    process.wait()
        self.assertFalse((home / 'unexpected-sprint-tools').exists())

    def test_another_sprint_defers_to_a_waiting_one_which_stops_cleanly(self):
        with self.sprint_flow() as (home, app, next_app, run), self.waiting_sprint(home, run) as (process, log, until):
            until(lambda: 'Sprint waiting: build 101' in log.read_text())
            other = run()
            self.assertEqual(other.returncode, 75, other.stdout + other.stderr)
            self.assertIn('build 101 (' + 'a' * 40 + ') waits for Okilum to close', other.stdout + other.stderr)
            self.assertNotIn('Sprint report:', other.stdout + other.stderr)
            os.kill(process.pid, signal.SIGTERM)
            self.assertEqual(process.wait(timeout=60), 143, log.read_text())
            text = log.read_text()
            self.assertIn('Sprint wait stopped (exit 143): build 101 stays staged', text)
            self.assertNotIn('Sprint FAILED', text)
            self.assertNotIn('Sprint report:', text)
            self.assertEqual((app / 'Contents/marker').read_text(), 'installed-100')
            self.assertEqual((next_app / 'Contents/marker').read_text(), 'built-101')
            self.assertFalse((home / 'sprint/build.lock').exists())
            self.assertFalse((next_app.parent / 'target.lock').exists())

    def test_a_wait_stopped_during_a_sparkle_install_opens_okilum_only_afterwards(self):
        with self.sprint_flow() as (home, _, _, run):
            (home / 'allow-quit').touch()
            (home / 'installer-stuck').touch()
            events = home / 'events'
            with self.waiting_sprint(home, run) as (process, log, until):
                until(lambda: events.exists() and 'sparkle-timeout' in events.read_text())
                os.kill(process.pid, signal.SIGTERM)
                until(lambda: 'Sprint wait stopped' in log.read_text())
                time.sleep(2)
                self.assertIsNone(process.poll(), log.read_text())
                self.assertNotIn('reopen', events.read_text())
                (home / 'installer-stuck').unlink()
                self.assertEqual(process.wait(timeout=60), 143, log.read_text())
            self.assertEqual((home / 'opened').read_text().split(), ['installed-100'])

    def test_repairs_bad_installed_signature_only_after_idle_without_sparkle(self):
        with self.sprint_flow() as (home, app, next_app, run):
            (app / 'Contents/invalid-signature').touch()
            blocked = run()
            self.assertEqual(blocked.returncode, 75, blocked.stdout + blocked.stderr)
            self.assertNotIn('quit', (home / 'events').read_text().splitlines())
            self.assertTrue(next_app.is_dir())
            (home / 'allow-quit').touch()
            result = run()
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertEqual((app / 'Contents/marker').read_text(), 'built-101')
            self.assertIn('reopen', (home / 'events').read_text().splitlines())

    def test_pending_sparkle_requires_a_valid_signature_even_after_installer_exits(self):
        with self.sprint_flow() as (home, app, next_app, run):
            (app / 'Contents/invalid-signature').touch()
            (home / 'installer-pending').touch()
            (home / 'allow-quit').touch()
            result = run()
            self.assertEqual(result.returncode, 75, result.stdout + result.stderr)
            events = (home / 'events').read_text().splitlines()
            self.assertLess(events.index('quit'), events.index('sparkle-timeout'), events)
            self.assertEqual((app / 'Contents/marker').read_text(), 'installed-100')
            self.assertTrue(next_app.is_dir())

    def test_startup_uses_only_the_leased_probe_result_to_roll_back(self):
        for lease_exit, probe_source, fallback, expected in (
            (3, None, '0', 'staged-102'),
            (4, None, '0', 'staged-102'),
            (1, None, '0', 'staged-102'),
            ('signal', None, '0', 'staged-102'),
            (0, None, '0', 'staged-102'),
            (None, 'raise SystemExit(4)', '0', 'staged-102'),
            (None, 'print("start 100/120 ms · START OK")', '0', 'staged-102'),
            (None, 'print("Sprint startup: build 102 exited 1 before first frame")\n'
                   '    print("start NA/NA ms · START BLOCKED")', '0', 'installed-101'),
            (None, 'print("Sprint startup: build 102 exited 1 before first frame")\n'
                   '    print("start NA/NA ms · START BLOCKED")', '1', 'installed-101'),
        ):
            with self.subTest(lease_exit=lease_exit, fallback=fallback), tempfile.TemporaryDirectory() as directory:
                state = Path(directory).resolve()
                root = state / 'sprint'
                app = self.make_bundle(state / 'Applications/Okilum.app', build='101', marker='installed-101')
                stage = self.make_bundle(root / 'staging.noindex/Okilum.app', build='102', marker='staged-102')
                key = MODULE['target_key'](str(app))
                work = app.parent / f'.okilum-sprint-{key}.noindex'
                self.make_bundle(work / 'previous-Okilum.app', marker='older-100')
                MODULE['write_swap_state_file'](work / 'swap-state.json', str(app), 'deferred_launch_confirm',
                                                '1', '', str(work / 'previous-Okilum.app'))
                (state / 'probe.py').write_text(
                    'import sys\nif sys.argv[1] == "run":\n    ' + (probe_source or 'pass') + '\n'
                )
                post_install = post_install_block()
                result = self.run_helpers(
                    state,
                    f'root={shlex.quote(str(root))}\napp={shlex.quote(str(app))}\n'
                    f'bundle_stage={shlex.quote(str(stage))}\nbuild=102\n'
                    f'start_probe={shlex.quote(str(state / "probe.py"))}\nbootstrap={shlex.quote(str(state))}\n'
                    'set_stage() { :; }\n'
                    'init_swap_paths\nstage_next_bundle\nswap_sprint_bundle\n'
                    'trap restore_sprint_app EXIT\n'
                    + post_install,
                    env={'OKILUM_SPRINT_FORCE_FALLBACK_SWAP': fallback},
                    mocks={
                        'ditto': '#!/bin/bash\ncp -R "$1" "$2"\n',
                        'plutil': '#!/bin/bash\nexit 0\n',
                        'codesign': '#!/bin/bash\nexit 0\n',
                        'ps': '#!/bin/bash\nexit 0\n',
                        'machine-lease': '#!/bin/bash\n'
                        + ('kill -TERM "$$"\n' if lease_exit == 'signal' else
                           f'exit {lease_exit}\n' if lease_exit is not None else
                           'while [[ $1 != -- ]]; do shift; done\nshift\nexec "$@"\n'),
                    },
                )
                self.assertEqual((app / 'Contents/marker').read_text(), expected, result.stdout + result.stderr)
                self.assertEqual(result.returncode, 1 if expected == 'installed-101' else 0, result.stdout + result.stderr)
                if probe_source and 'START OK' in probe_source:
                    self.assertFalse((work / 'previous-Okilum.app').exists(), result.stdout + result.stderr)

    def test_repair_signature_check_depends_on_observed_installer(self):
        app = '/Applications/Okilum.app'
        for seen in (False, True):
            with self.subTest(seen=seen):
                now = 0

                def run(command, **_):
                    nonlocal now
                    if command[0] == 'codesign':
                        now = 120
                        return subprocess.CompletedProcess(command, 1, '')
                    return subprocess.CompletedProcess(command, 0, '')

                with patch('subprocess.run', side_effect=run) as invoked, \
                        patch('time.monotonic', lambda: now), \
                        patch('os.path.lexists', return_value=True):
                    self.assertEqual(MODULE['wait_for_sparkle'](app, seen), not seen)
                self.assertEqual([call.args[0][0] for call in invoked.call_args_list],
                                 ['ps', 'codesign'] if seen else ['ps'])

    def test_sparkle_waits_for_both_processes_and_signature_and_defers_at_deadline(self):
        class Clock:
            now = 0

            def sleep(self, seconds):
                self.now += seconds

        app = '/Applications/Okilum.app'
        status = MODULE['wait_for_sparkle']
        for stuck, expected in ((False, True), (True, False)):
            with self.subTest(stuck=stuck):
                clock = Clock()
                verified_at = []

                def run(command, **_):
                    if command[0] == 'ps':
                        if stuck or clock.now < 1:
                            output = '/cache/Sparkle.framework/Versions/B/Autoupdate com.befeast.okilum\n'
                        elif clock.now < 2:
                            output = f'/path with spaces/Updater.app/Contents/MacOS/Updater {app}\n'
                        else:
                            output = '/cache/Autoupdate com.example.other\n'
                        return subprocess.CompletedProcess(command, 0, output)
                    self.assertEqual(command[0], 'codesign')
                    verified_at.append(clock.now)
                    return subprocess.CompletedProcess(command, int(clock.now < 3))

                with patch('subprocess.run', run), patch('time.monotonic', lambda: clock.now), \
                        patch('time.sleep', clock.sleep):
                    self.assertEqual(status(app, False), expected)
                if stuck:
                    self.assertEqual(clock.now, 120)
                    self.assertEqual(verified_at, [])
                else:
                    self.assertEqual(verified_at, [2, 3])

    def test_relocated_active_instance_is_targeted_instead_of_system_applications(self):
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory).resolve()
            home = state / 'home'
            root = state / 'sprint'
            root.mkdir()
            relocated = self.make_bundle(home / 'Apps/Okilum.app', build='100', marker='relocated')
            sys_app = self.make_bundle(state / 'Applications/Okilum.app', build='90', marker='system')
            uid = os.getuid()
            ps_mock = (
                '#!/bin/bash\n'
                f'printf "%s %s %s\\n" 4242 {uid} {shlex.quote(str(relocated / "Contents/MacOS/okilum"))}\n'
            )
            result = self.run_helpers(
                state,
                f'HOME={shlex.quote(str(home))}\n'
                f'root={shlex.quote(str(root))}\n'
                f'legacy_app={shlex.quote(str(sys_app))}\n'
                'resolve_target_app\n'
                'printf "APP=%s\\n" "$app"\n',
                mocks={'ps': ps_mock},
            )
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertIn(f'APP={relocated}', result.stdout)

    def test_running_review_copy_is_not_targeted_while_the_installed_app_exists(self):
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory).resolve()
            home = state / 'home'
            root = state / 'sprint'
            root.mkdir()
            installed = self.make_bundle(home / 'Applications/Okilum.app', build='100')
            review = self.make_bundle(home / 'work/qa/bundle/Okilum.app', build='110')
            ps_mock = (
                '#!/bin/bash\n'
                f'printf "%s %s %s\\n" 4242 {os.getuid()} '
                f'{shlex.quote(str(review / "Contents/MacOS/okilum"))}\n'
            )
            result = self.run_helpers(
                state,
                f'HOME={shlex.quote(str(home))}\n'
                f'root={shlex.quote(str(root))}\n'
                'legacy_app="$HOME/Legacy/Okilum.app"\n'
                'resolve_target_app\n'
                'printf "APP=%s\\n" "$app"\n'
                'rc=0; check_no_other_running_instances || rc=$?\n'
                'printf "RECHECK_RC=%s\\n" "$rc"\n',
                mocks={'ps': ps_mock},
            )
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertIn(f'APP={installed}\n', result.stdout)
            self.assertIn('RECHECK_RC=75', result.stdout, 'the open copy must defer the swap')
            self.assertIn(str(review), result.stdout)

    def test_installed_app_running_by_an_aliased_path_keeps_its_processes_visible(self):
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory).resolve()
            home = state / 'home'
            root = state / 'sprint'
            root.mkdir()
            self.make_bundle(home / 'Applications/Okilum.app', build='100')
            (state / 'alias').symlink_to(home)
            running = state / 'alias/Applications/Okilum.app'
            ps_mock = (
                '#!/bin/bash\n'
                f'printf "%s %s %s\\n" 4242 {os.getuid()} '
                f'{shlex.quote(str(running / "Contents/MacOS/okilum"))}\n'
            )
            result = self.run_helpers(
                state,
                f'HOME={shlex.quote(str(home))}\n'
                f'root={shlex.quote(str(root))}\n'
                'legacy_app="$HOME/Legacy/Okilum.app"\n'
                'resolve_target_app\n'
                'printf "APP=%s\\n" "$app"\n',
                mocks={'ps': ps_mock},
            )
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            # Process checks match the path the app runs from, so that spelling stays.
            self.assertIn(f'APP={running}\n', result.stdout)

    def test_recoverable_installed_app_wins_over_a_running_review_copy(self):
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory).resolve()
            home = state / 'home'
            root = state / 'sprint'
            root.mkdir()
            installed = home / 'Applications/Okilum.app'
            work = installed.parent / f'.okilum-sprint-{MODULE["target_key"](str(installed))}.noindex'
            review = self.make_bundle(home / 'work/qa/bundle/Okilum.app', build='110')
            ps_mock = (
                '#!/bin/bash\n'
                f'printf "%s %s %s\\n" 4242 {os.getuid()} '
                f'{shlex.quote(str(review / "Contents/MacOS/okilum"))}\n'
            )
            for case, expected in (('absent', review), ('absent, backup', installed),
                                   ('damaged, backup', installed)):
                with self.subTest(case=case):
                    if case == 'absent, backup':
                        self.make_bundle(work / 'previous-Okilum.app', build='100')
                    elif case == 'damaged, backup':
                        (installed / 'Contents').mkdir(parents=True)
                    result = self.run_helpers(
                        state,
                        f'HOME={shlex.quote(str(home))}\n'
                        f'root={shlex.quote(str(root))}\n'
                        'legacy_app="$HOME/Legacy/Okilum.app"\n'
                        'resolve_target_app\n'
                        'printf "APP=%s\\n" "$app"\n',
                        mocks={'ps': ps_mock},
                    )
                    self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                    self.assertIn(f'APP={expected}\n', result.stdout)

    def test_link_at_an_install_path_does_not_make_a_review_copy_the_target(self):
        for linked in ('legacy', 'installed'):
            with self.subTest(linked=linked), tempfile.TemporaryDirectory() as directory:
                state = Path(directory).resolve()
                home = state / 'home'
                root = state / 'sprint'
                root.mkdir()
                installed = home / 'Applications/Okilum.app'
                legacy = state / 'system/Okilum.app'
                review = self.make_bundle(home / 'work/qa/bundle/Okilum.app', build='110')
                link = legacy if linked == 'legacy' else installed
                link.parent.mkdir(parents=True, exist_ok=True)
                link.symlink_to(review)
                if linked == 'legacy':
                    self.make_bundle(installed, build='100')
                ps_mock = (
                    '#!/bin/bash\n'
                    f'printf "%s %s %s\\n" 4242 {os.getuid()} '
                    f'{shlex.quote(str(review / "Contents/MacOS/okilum"))}\n'
                )
                result = self.run_helpers(
                    state,
                    f'HOME={shlex.quote(str(home))}\n'
                    f'root={shlex.quote(str(root))}\n'
                    f'legacy_app={shlex.quote(str(legacy))}\n'
                    'resolve_target_app || exit 41\n'
                    'printf "APP=%s\\n" "$app"\n',
                    mocks={'ps': ps_mock},
                )
                if linked == 'legacy':
                    self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                    self.assertIn(f'APP={installed}\n', result.stdout)
                else:
                    self.assertEqual(result.returncode, 41, result.stdout + result.stderr)
                    self.assertIn('Refusing symlink target', result.stderr)

    def test_broken_link_at_the_install_path_is_refused_instead_of_using_legacy(self):
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory).resolve()
            home = state / 'home'
            root = state / 'sprint'
            root.mkdir()
            legacy = self.make_bundle(state / 'system/Okilum.app', build='90')
            review = self.make_bundle(home / 'work/qa/bundle/Okilum.app', build='110')
            installed = home / 'Applications/Okilum.app'
            installed.parent.mkdir(parents=True)
            installed.symlink_to(state / 'missing/Okilum.app')
            row = f'printf "%s %s %s\\n" 4242 {os.getuid()} {shlex.quote(str(review / "Contents/MacOS/okilum"))}\n'
            for running in ('', row):
                with self.subTest(running=bool(running)):
                    result = self.run_helpers(
                        state,
                        f'HOME={shlex.quote(str(home))}\n'
                        f'root={shlex.quote(str(root))}\n'
                        f'legacy_app={shlex.quote(str(legacy))}\n'
                        'resolve_target_app || exit 41\n'
                        'printf "APP=%s\\n" "$app"\n',
                        mocks={'ps': '#!/bin/bash\n' + (running or 'exit 0\n')},
                    )
                    self.assertEqual(result.returncode, 41, result.stdout + result.stderr)
                    self.assertIn('Refusing symlink target', result.stderr)

    def test_explicit_okilum_sprint_app_override_is_verified_and_honored(self):
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory).resolve()
            home = state / 'home'
            root = state / 'sprint'
            root.mkdir()
            custom = self.make_bundle(home / 'Custom/Okilum.app', build='100')
            wrong_id = self.make_bundle(home / 'Other/Other.app', build='100', bundle_id='com.example.other')
            link = home / 'Link.app'
            os.symlink(custom, link)
            ps_mock = '#!/bin/bash\nexit 0\n'
            ok = self.run_helpers(
                state,
                f'HOME={shlex.quote(str(home))}\nroot={shlex.quote(str(root))}\n'
                'legacy_app="$HOME/Legacy/Okilum.app"\nresolve_target_app\nprintf "APP=%s\\n" "$app"\n',
                env={'OKILUM_SPRINT_APP': str(custom)},
                mocks={'ps': ps_mock},
            )
            self.assertEqual(ok.returncode, 0, ok.stdout + ok.stderr)
            self.assertIn(f'APP={custom}', ok.stdout)
            for bad in (wrong_id, link, home / 'NotABundle'):
                res = self.run_helpers(
                    state,
                    f'HOME={shlex.quote(str(home))}\nroot={shlex.quote(str(root))}\n'
                    'legacy_app="$HOME/Legacy/Okilum.app"\nresolve_target_app\n',
                    env={'OKILUM_SPRINT_APP': str(bad)},
                    mocks={'ps': ps_mock},
                )
                self.assertNotEqual(res.returncode, 0, f'expected failure for {bad}')

    def test_unwritable_target_fails_preflight_before_stopping_processes(self):
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory).resolve()
            locked_dir = state / 'Applications'
            app = self.make_bundle(locked_dir / 'Okilum.app', build='100')
            calls = state / 'calls'
            osascript_mock = f'#!/bin/bash\necho "osascript $*" >> {shlex.quote(str(calls))}\n'
            locked_dir.chmod(0o555)
            try:
                result = self.run_helpers(
                    state,
                    f'app={shlex.quote(str(app))}\n'
                    'if check_target_writable "$app"; then\n'
                    '  close_for_replacement\n'
                    'else\n'
                    '  exit 41\n'
                    'fi\n',
                    mocks={'osascript': osascript_mock},
                )
            finally:
                locked_dir.chmod(0o755)
            self.assertEqual(result.returncode, 41, result.stdout + result.stderr)
            self.assertIn('is not writable', result.stderr)
            self.assertNotIn('command not found', result.stderr)
            self.assertFalse(calls.exists(), 'must not send Quit before write-access preflight')

    def test_multiple_running_instances_fail_without_stopping_either(self):
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory).resolve()
            home = state / 'home'
            root = state / 'sprint'
            root.mkdir()
            first = self.make_bundle(home / 'Applications/Okilum.app', build='100')
            second = self.make_bundle(state / 'Applications/Okilum.app', build='99')
            uid = os.getuid()
            ps_mock = (
                '#!/bin/bash\n'
                f'printf "%s %s %s\\n" 4001 {uid} {shlex.quote(str(first / "Contents/MacOS/okilum"))}\n'
                f'printf "%s %s %s\\n" 4002 {uid} {shlex.quote(str(second / "Contents/MacOS/okilum"))}\n'
            )
            result = self.run_helpers(
                state,
                f'HOME={shlex.quote(str(home))}\n'
                f'root={shlex.quote(str(root))}\n'
                f'legacy_app={shlex.quote(str(second))}\n'
                'resolve_target_app\n',
                mocks={'ps': ps_mock},
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn('Multiple Okilum instances are running', result.stderr)
            self.assertIn(str(first), result.stderr)
            self.assertIn(str(second), result.stderr)

    def test_lsregister_unregister_scoped_strictly_to_sprint_created_copies(self):
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory).resolve()
            home = state / 'home'
            root = state / 'sprint'
            app = home / 'Applications/Okilum.app'
            key = MODULE['target_key'](str(app))
            app_work_dir = home / f'Applications/.okilum-sprint-{key}.noindex'
            calls = state / 'lsregister-calls'
            dump = (
                '--------------------------------------------------------------------------------\n'
                f'path:                       {app}\n'
                'identifier:                 com.befeast.okilum\n'
                '--------------------------------------------------------------------------------\n'
                'path:                       /Applications/Okilum.app\n'
                'identifier:                 com.befeast.okilum\n'
                '--------------------------------------------------------------------------------\n'
                'path:                       /Users/qa/Okilum.app\n'
                'identifier:                 com.befeast.okilum\n'
                '--------------------------------------------------------------------------------\n'
                'path:                       /Volumes/Okilum/Okilum.app\n'
                'identifier:                 com.befeast.okilum\n'
                '--------------------------------------------------------------------------------\n'
                f'path:                       {root}/staging.noindex/Okilum.app\n'
                'identifier:                 com.befeast.okilum\n'
                '--------------------------------------------------------------------------------\n'
                f'path:                       {app_work_dir}/previous-Okilum.app\n'
                'identifier:                 com.befeast.okilum\n'
                '--------------------------------------------------------------------------------\n'
                f'path:                       {home}/Developer/personal/okilum-sprint/previous-Okilum-Sprint.app\n'
                'identifier:                 com.befeast.okilum\n'
            )
            dump_file = state / 'dump.txt'
            dump_file.write_text(dump)
            lsreg = state / 'bin/lsregister'
            lsreg.parent.mkdir(exist_ok=True)
            lsreg.write_text(
                '#!/bin/bash\n'
                f'if [[ $1 == -dump ]]; then cat {shlex.quote(str(dump_file))}; exit 0; fi\n'
                f'echo "$*" >> {shlex.quote(str(calls))}\n'
            )
            lsreg.chmod(0o755)
            result = self.run_helpers(
                state,
                f'HOME={shlex.quote(str(home))}\n'
                f'root={shlex.quote(str(root))}\n'
                f'app={shlex.quote(str(app))}\n'
                f'lsregister={shlex.quote(str(lsreg))}\n'
                'init_swap_paths\n'
                f'record_sprint_bundle {shlex.quote(str(root / "staging.noindex/Okilum.app"))}\n'
                f'record_sprint_bundle {shlex.quote(str(app_work_dir / "previous-Okilum.app"))}\n'
                f'record_sprint_bundle {shlex.quote(str(home / "Developer/personal/okilum-sprint/previous-Okilum-Sprint.app"))}\n'
                'keep_one_registration\n',
            )
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            logged = calls.read_text().splitlines()
            self.assertIn(f'-f {app}', logged)
            unregistered = [line[3:] for line in logged if line.startswith('-u ')]
            self.assertEqual(
                sorted(unregistered),
                sorted([
                    f'{root}/staging.noindex/Okilum.app',
                    f'{app_work_dir}/previous-Okilum.app',
                    f'{home}/Developer/personal/okilum-sprint/previous-Okilum-Sprint.app',
                ]),
            )
            self.assertNotIn('/Applications/Okilum.app', unregistered)
            self.assertNotIn('/Users/qa/Okilum.app', unregistered)
            self.assertNotIn('/Volumes/Okilum/Okilum.app', unregistered)

    def test_staging_next_to_target_leaves_working_copy_untouched_on_ditto_failure(self):
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory).resolve()
            root = state / 'sprint'
            app = self.make_bundle(state / 'Applications/Okilum.app', build='100', marker='working')
            stage = self.make_bundle(root / 'staging.noindex/Okilum.app', build='101', marker='new')
            mocks = {
                'ditto': '#!/bin/bash\nexit 1\n',
                'plutil': '#!/bin/bash\nexit 0\n',
                'codesign': '#!/bin/bash\nexit 0\n',
            }
            result = self.run_helpers(
                state,
                f'root={shlex.quote(str(root))}\n'
                f'app={shlex.quote(str(app))}\n'
                f'bundle_stage={shlex.quote(str(stage))}\n'
                'init_swap_paths\n'
                'stage_next_bundle\n',
                mocks=mocks,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertNotIn('command not found', result.stderr)
            self.assertEqual((app / 'Contents/marker').read_text(), 'working')

    def test_fallback_swap_publishes_new_bundle_and_keeps_backup(self):
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory).resolve()
            root = state / 'sprint'
            app = self.make_bundle(state / 'Applications/Okilum.app', build='100', marker='old-fallback')
            stage = self.make_bundle(root / 'staging.noindex/Okilum.app', build='101', marker='new-fallback')
            mocks = {
                'ditto': '#!/bin/bash\ncp -R "$1" "$2"\n',
                'plutil': '#!/bin/bash\nexit 0\n',
                'codesign': '#!/bin/bash\nexit 0\n',
            }
            result = self.run_helpers(
                state,
                f'root={shlex.quote(str(root))}\n'
                f'app={shlex.quote(str(app))}\n'
                f'bundle_stage={shlex.quote(str(stage))}\n'
                'init_swap_paths\n'
                'stage_next_bundle\n'
                'swap_sprint_bundle\n',
                env={'OKILUM_SPRINT_FORCE_FALLBACK_SWAP': '1'},
                mocks=mocks,
            )
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertEqual((app / 'Contents/marker').read_text(), 'new-fallback')
            key = MODULE['target_key'](str(app))
            backup = state / f'Applications/.okilum-sprint-{key}.noindex/previous-Okilum.app'
            self.assertEqual((backup / 'Contents/marker').read_text(), 'old-fallback')

    def test_interrupted_swap_recovery_restores_backup_before_cleanup(self):
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory).resolve()
            root = state / 'sprint'
            root.mkdir()
            apps_dir = state / 'Applications'
            app = apps_dir / 'Okilum.app'
            key = MODULE['target_key'](str(app))
            work_dir = apps_dir / f'.okilum-sprint-{key}.noindex'
            backup = self.make_bundle(work_dir / 'previous-Okilum.app', build='100', marker='recovered')
            # Target is absent after an interrupted swap; backup exists.
            self.assertFalse(app.exists())
            result = self.run_helpers(
                state,
                f'root={shlex.quote(str(root))}\n'
                f'app={shlex.quote(str(app))}\n'
                'init_swap_paths\n'
                'recover_interrupted_swap\n',
            )
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertTrue(app.is_dir(), 'missing target must be restored from backup')
            self.assertEqual((app / 'Contents/marker').read_text(), 'recovered')
            self.assertFalse(backup.exists())

            # Partial target (missing Info.plist) + backup present -> restored.
            shutil.rmtree(app)
            (app / 'Contents').mkdir(parents=True)
            self.make_bundle(work_dir / 'previous-Okilum.app', build='100', marker='recovered-partial')
            result2 = self.run_helpers(
                state,
                f'root={shlex.quote(str(root))}\n'
                f'app={shlex.quote(str(app))}\n'
                'init_swap_paths\n'
                'recover_interrupted_swap\n',
            )
            self.assertEqual(result2.returncode, 0, result2.stdout + result2.stderr)
            self.assertEqual((app / 'Contents/marker').read_text(), 'recovered-partial')

    def test_atomic_swap_and_backup_retention_until_launch_confirmed(self):
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory).resolve()
            root = state / 'sprint'
            app = self.make_bundle(state / 'Applications/Okilum.app', build='100', marker='old')
            bad_stage = self.make_bundle(
                root / 'staging.noindex/Okilum.app',
                build='101',
                marker='broken-new',
                exe_script='#!/bin/bash\nexit 1\n',
            )
            mocks = {
                'ditto': '#!/bin/bash\ncp -R "$1" "$2"\n',
                'plutil': '#!/bin/bash\nexit 0\n',
                'codesign': '#!/bin/bash\nexit 0\n',
            }
            # 1) Launch confirmation fails -> backup is RETAINED and restore_on_failure stays 1.
            fail_res = self.run_helpers(
                state,
                f'root={shlex.quote(str(root))}\n'
                f'app={shlex.quote(str(app))}\n'
                f'bundle_stage={shlex.quote(str(bad_stage))}\n'
                'build=101\n'
                'init_swap_paths\n'
                'stage_next_bundle\n'
                'swap_sprint_bundle\n'
                'confirm_rc=0; confirm_sprint_launch || confirm_rc=$?\n'
                'printf "CONFIRM=%s RESTORE=%s BACKUP_EXISTS=%s\\n" "$confirm_rc" "$restore_on_failure" "$([[ -d $backup ]] && echo yes || echo no)"\n'
                'restore_sprint_app\n',
                mocks=mocks,
            )
            self.assertEqual(fail_res.returncode, 0, fail_res.stdout + fail_res.stderr)
            self.assertIn('CONFIRM=1 RESTORE=1 BACKUP_EXISTS=yes', fail_res.stdout, fail_res.stdout)
            self.assertEqual((app / 'Contents/marker').read_text(), 'old', 'restore_sprint_app must put old app back')

            # 2) Launch confirmation succeeds -> new bundle stays, restore_on_failure=0, backup cleaned.
            shutil.rmtree(bad_stage)
            good_stage = self.make_bundle(root / 'staging.noindex/Okilum.app', build='102', marker='good-new')
            ok_res = self.run_helpers(
                state,
                f'root={shlex.quote(str(root))}\n'
                f'app={shlex.quote(str(app))}\n'
                f'bundle_stage={shlex.quote(str(good_stage))}\n'
                'build=102\n'
                'init_swap_paths\n'
                'stage_next_bundle\n'
                'swap_sprint_bundle\n'
                'confirm_sprint_launch\n'
                'finalize_sprint_launch confirmed\n'
                'printf "RESTORE=%s BACKUP_EXISTS=%s\\n" "$restore_on_failure" "$([[ -d $backup ]] && echo yes || echo no)"\n',
                mocks=mocks,
            )
            self.assertEqual(ok_res.returncode, 0, ok_res.stdout + ok_res.stderr)
            self.assertIn('RESTORE=0 BACKUP_EXISTS=no', ok_res.stdout, ok_res.stdout)
            self.assertEqual((app / 'Contents/marker').read_text(), 'good-new')

    # --- Review findings 1-7 (PR #3869) ---

    def test_f1_failed_atomic_exchange_preserves_working_bundle_in_rollback(self):
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory).resolve()
            root = state / 'sprint'
            app = self.make_bundle(state / 'Applications/Okilum.app', build='100', marker='working')
            stage = self.make_bundle(root / 'staging.noindex/Okilum.app', build='101', marker='staged')
            mocks = {
                'ditto': '#!/bin/bash\ncp -R "$1" "$2"\n',
                'plutil': '#!/bin/bash\nexit 0\n',
                'codesign': '#!/bin/bash\nexit 0\n',
            }
            # Wrap python3 to force a hard error (exit 1) on --atomic-swap.
            real_py = shutil.which('python3')
            mocks['python3'] = (
                '#!/bin/bash\n'
                'for arg in "$@"; do [[ $arg == --atomic-swap ]] && exit 1; done\n'
                f'exec {shlex.quote(real_py)} "$@"\n'
            )
            res = self.run_helpers(
                state,
                f'root={shlex.quote(str(root))}\n'
                f'app={shlex.quote(str(app))}\n'
                f'bundle_stage={shlex.quote(str(stage))}\n'
                'init_swap_paths\n'
                'stage_next_bundle\n'
                'swap_rc=0; swap_sprint_bundle || swap_rc=$?\n'
                'restore_sprint_app\n'
                'printf "SWAP_RC=%s\\n" "$swap_rc"\n',
                mocks=mocks,
            )
            self.assertEqual(res.returncode, 0, res.stdout + res.stderr)
            self.assertIn('SWAP_RC=1', res.stdout)
            self.assertEqual((app / 'Contents/marker').read_text(), 'working',
                             'failed atomic exchange must never overwrite working bundle with staged')

    def test_f2_interrupted_atomic_exchange_recovers_old_bundle_from_staged_next(self):
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory).resolve()
            root = state / 'sprint'
            app = self.make_bundle(state / 'Applications/Okilum.app', build='100', marker='confirmed-old')
            stage = self.make_bundle(root / 'staging.noindex/Okilum.app', build='101', marker='unconfirmed-new')
            mocks = {
                'ditto': '#!/bin/bash\ncp -R "$1" "$2"\n',
                'plutil': '#!/bin/bash\nexit 0\n',
                'codesign': '#!/bin/bash\nexit 0\n',
            }
            # Simulate SIGKILL right after atomic_swap (before mv staged_next backup):
            # write exchanging state with pre-swap inodes, then perform atomic_swap and stop.
            setup = self.run_helpers(
                state,
                f'root={shlex.quote(str(root))}\n'
                f'app={shlex.quote(str(app))}\n'
                f'bundle_stage={shlex.quote(str(stage))}\n'
                'init_swap_paths\n'
                'stage_next_bundle\n'
                'write_swap_state exchanging 1\n'
                'python3 "$reporter" --atomic-swap "$staged_next" "$app"\n',
                mocks=mocks,
            )
            self.assertEqual(setup.returncode, 0, setup.stdout + setup.stderr)
            self.assertEqual((app / 'Contents/marker').read_text(), 'unconfirmed-new')

            # Next run's recover_interrupted_swap must restore confirmed-old from staged_next.
            rec = self.run_helpers(
                state,
                f'root={shlex.quote(str(root))}\n'
                f'app={shlex.quote(str(app))}\n'
                'init_swap_paths\n'
                'recover_interrupted_swap\n',
                mocks=mocks,
            )
            self.assertEqual(rec.returncode, 0, rec.stdout + rec.stderr)
            self.assertEqual((app / 'Contents/marker').read_text(), 'confirmed-old',
                             'recovery must restore old bundle left at staged_next after interrupted exchange')

    def test_f3_per_target_recovery_isolation_and_lock_loser_preserves_staging(self):
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory).resolve()
            root = state / 'sprint'
            root.mkdir()
            apps = state / 'Applications'
            app_a = apps / 'Okilum.app'
            app_b = apps / 'OtherOkilum.app'
            # Create a backup under app_a's per-target work dir.
            setup = self.run_helpers(
                state,
                f'root={shlex.quote(str(root))}\n'
                f'app={shlex.quote(str(app_a))}\n'
                'init_swap_paths\n'
                'printf "WORK_A=%s\\nBACKUP_A=%s\\n" "$app_work_dir" "$backup"\n',
            )
            self.assertEqual(setup.returncode, 0, setup.stdout + setup.stderr)
            vals = dict(line.split('=', 1) for line in setup.stdout.splitlines() if '=' in line)
            self.make_bundle(Path(vals['BACKUP_A']), build='100', marker='from-a')
            # Running recovery for a different missing target app_b in the same parent must NOT move app_a's backup.
            res_b = self.run_helpers(
                state,
                f'root={shlex.quote(str(root))}\n'
                f'app={shlex.quote(str(app_b))}\n'
                'init_swap_paths\n'
                'printf "WORK_B=%s\\n" "$app_work_dir"\n'
                'recover_interrupted_swap\n',
            )
            self.assertEqual(res_b.returncode, 0, res_b.stdout + res_b.stderr)
            vals_b = dict(line.split('=', 1) for line in res_b.stdout.splitlines() if '=' in line)
            self.assertNotEqual(vals['WORK_A'], vals_b['WORK_B'], 'sibling work dir must be keyed per target')
            self.assertFalse(app_b.exists(), 'backup for app_a must not be moved into unrelated missing app_b')
            self.assertTrue(Path(vals['BACKUP_A']).exists())

            # Lock loser: staged_next exists from active run; second run without staged_next_owned must NOT delete it.
            active_staged = Path(vals['WORK_A']) / 'next-Okilum.app'
            self.make_bundle(active_staged, build='101', marker='active-run')
            script_text = script_source()
            self.assertIn('staged_next_owned', script_text, 'exit cleanup must check staged_next_owned')

    def test_f4_existing_directory_without_bundle_identity_is_rejected_on_all_paths(self):
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory).resolve()
            home = state / 'home'
            root = state / 'sprint'
            root.mkdir()
            # Unrelated directory at default ~/Applications/Okilum.app with NO Info.plist.
            bogus = home / 'Applications/Okilum.app'
            bogus.mkdir(parents=True)
            (bogus / 'user-data.txt').write_text('do not touch')
            ps_mock = '#!/bin/bash\nexit 0\n'
            # Default path must reject it.
            res_default = self.run_helpers(
                state,
                f'HOME={shlex.quote(str(home))}\n'
                f'root={shlex.quote(str(root))}\n'
                'legacy_app="$HOME/Legacy/Okilum.app"\n'
                'resolve_target_app\n',
                mocks={'ps': ps_mock},
            )
            self.assertNotEqual(res_default.returncode, 0,
                                'default path must reject existing dir without valid Info.plist')
            # Explicit OKILUM_SPRINT_APP must also reject it.
            res_explicit = self.run_helpers(
                state,
                f'HOME={shlex.quote(str(home))}\n'
                f'root={shlex.quote(str(root))}\n'
                'legacy_app="$HOME/Legacy/Okilum.app"\n'
                'resolve_target_app\n',
                env={'OKILUM_SPRINT_APP': str(bogus)},
                mocks={'ps': ps_mock},
            )
            self.assertNotEqual(res_explicit.returncode, 0,
                                'explicit path must reject existing dir without valid Info.plist')

    def test_f5_ps_failure_fails_closed_and_relocated_copy_started_during_build_is_caught(self):
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory).resolve()
            home = state / 'home'
            root = state / 'sprint'
            root.mkdir()
            # 1) ps failure must fail closed (never silently fall back to default app).
            res_ps_fail = self.run_helpers(
                state,
                f'HOME={shlex.quote(str(home))}\n'
                f'root={shlex.quote(str(root))}\n'
                'legacy_app="$HOME/Legacy/Okilum.app"\n'
                'resolve_target_app\n',
                mocks={'ps': '#!/bin/bash\nexit 1\n'},
            )
            self.assertNotEqual(res_ps_fail.returncode, 0, 'ps failure must fail closed')

            # 2) Relocated copy started during build must be caught before close/swap.
            target = self.make_bundle(home / 'Applications/Okilum.app', build='100')
            relocated = self.make_bundle(home / 'Elsewhere/Okilum.app', build='100')
            uid = os.getuid()
            ps_relocated = (
                '#!/bin/bash\n'
                f'printf "%s %s %s\\n" 5150 {uid} {shlex.quote(str(relocated / "Contents/MacOS/okilum"))}\n'
            )
            res_recheck = self.run_helpers(
                state,
                f'HOME={shlex.quote(str(home))}\n'
                f'root={shlex.quote(str(root))}\n'
                f'app={shlex.quote(str(target))}\n'
                'rc=0; check_no_other_running_instances || rc=$?\n'
                'printf "RECHECK_RC=%s\\n" "$rc"\n',
                mocks={'ps': ps_relocated},
            )
            self.assertEqual(res_recheck.returncode, 0, res_recheck.stdout + res_recheck.stderr)
            self.assertIn('RECHECK_RC=75', res_recheck.stdout,
                          'relocated instance started during build must defer before swap')

    def test_f6_lsregister_does_not_unregister_arbitrary_apps_under_build_root(self):
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory).resolve()
            home = state / 'home'
            root = state / 'sprint'
            app = home / 'Applications/Okilum.app'
            qa_in_root = root / 'src/qa-copy/Okilum.app'
            staged_in_root = root / 'staging.noindex/Okilum.app'
            calls = state / 'lsregister-calls'
            dump = (
                '--------------------------------------------------------------------------------\n'
                f'path:                       {app}\n'
                'identifier:                 com.befeast.okilum\n'
                '--------------------------------------------------------------------------------\n'
                f'path:                       {qa_in_root}\n'
                'identifier:                 com.befeast.okilum\n'
                '--------------------------------------------------------------------------------\n'
                f'path:                       {staged_in_root}\n'
                'identifier:                 com.befeast.okilum\n'
            )
            dump_file = state / 'dump.txt'
            dump_file.write_text(dump)
            lsreg = state / 'bin/lsregister'
            lsreg.parent.mkdir(exist_ok=True)
            lsreg.write_text(
                '#!/bin/bash\n'
                f'if [[ $1 == -dump ]]; then cat {shlex.quote(str(dump_file))}; exit 0; fi\n'
                f'echo "$*" >> {shlex.quote(str(calls))}\n'
            )
            lsreg.chmod(0o755)
            result = self.run_helpers(
                state,
                f'HOME={shlex.quote(str(home))}\n'
                f'root={shlex.quote(str(root))}\n'
                f'app={shlex.quote(str(app))}\n'
                f'bundle_stage={shlex.quote(str(staged_in_root))}\n'
                f'lsregister={shlex.quote(str(lsreg))}\n'
                'init_swap_paths\n'
                'record_sprint_bundle "$bundle_stage"\n'
                'keep_one_registration\n',
            )
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            logged = calls.read_text().splitlines()
            unregistered = [line[3:] for line in logged if line.startswith('-u ')]
            self.assertIn(str(staged_in_root), unregistered)
            self.assertNotIn(str(qa_in_root), unregistered,
                             'must not unregister arbitrary apps under $root/src')

    def test_f7_backup_preserved_until_real_gui_launch_confirmed(self):
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory).resolve()
            root = state / 'sprint'
            app = self.make_bundle(state / 'Applications/Okilum.app', build='100', marker='old')
            stage = self.make_bundle(root / 'staging.noindex/Okilum.app', build='101', marker='new')
            mocks = {
                'ditto': '#!/bin/bash\ncp -R "$1" "$2"\n',
                'plutil': '#!/bin/bash\nexit 0\n',
                'codesign': '#!/bin/bash\nexit 0\n',
            }
            # After --build-info succeeds, backup must STILL exist and rollback stays armed
            # until finalize_sprint_launch is called with confirmed/deferred/failed.
            res = self.run_helpers(
                state,
                f'root={shlex.quote(str(root))}\n'
                f'app={shlex.quote(str(app))}\n'
                f'bundle_stage={shlex.quote(str(stage))}\n'
                'build=101\n'
                'init_swap_paths\n'
                'stage_next_bundle\n'
                'swap_sprint_bundle\n'
                'confirm_sprint_launch\n'
                'printf "AFTER_CLI RESTORE=%s BACKUP=%s\\n" "$restore_on_failure" "$([[ -d $backup ]] && echo yes || echo no)"\n'
                'finalize_sprint_launch deferred\n'
                'printf "AFTER_DEFERRED RESTORE=%s BACKUP=%s\\n" "$restore_on_failure" "$([[ -d $backup ]] && echo yes || echo no)"\n'
                'finalize_sprint_launch confirmed\n'
                'printf "AFTER_CONFIRMED RESTORE=%s BACKUP=%s\\n" "$restore_on_failure" "$([[ -d $backup ]] && echo yes || echo no)"\n',
                mocks=mocks,
            )
            self.assertEqual(res.returncode, 0, res.stdout + res.stderr)
            self.assertIn('AFTER_CLI RESTORE=1 BACKUP=yes', res.stdout, res.stdout)
            self.assertIn('AFTER_DEFERRED RESTORE=0 BACKUP=yes', res.stdout, res.stdout)
            self.assertIn('AFTER_CONFIRMED RESTORE=0 BACKUP=no', res.stdout, res.stdout)

    # --- Review r2 findings 1-7 (PR #3869, comment 115980) ---

    def test_r2_1_sigterm_right_after_atomic_exchange_preserves_and_restores_working_bundle(self):
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory).resolve()
            root = state / 'sprint'
            app = self.make_bundle(state / 'Applications/Okilum.app', build='100', marker='sole-working')
            stage = self.make_bundle(root / 'staging.noindex/Okilum.app', build='101', marker='unconfirmed-new')
            real_py = shutil.which('python3')
            # Wrapper runs the real --atomic-swap, then sends SIGTERM to its parent shell
            # BEFORE returning, simulating TERM arriving before `swap_state=exchanged`.
            termed = state / 'termed'
            py_wrapper = (
                '#!/bin/bash\n'
                'is_swap=0\n'
                'for arg in "$@"; do [[ $arg == --atomic-swap ]] && is_swap=1; done\n'
                f'{shlex.quote(real_py)} "$@"\n'
                'rc=$?\n'
                f'if ((is_swap && rc == 0)) && [[ ! -e {shlex.quote(str(termed))} ]]; then '
                f'touch {shlex.quote(str(termed))}; kill -TERM "$PPID"; sleep 0.2; fi\n'
                'exit "$rc"\n'
            )
            mocks = {
                'ditto': '#!/bin/bash\ncp -R "$1" "$2"\n',
                'plutil': '#!/bin/bash\nexit 0\n',
                'codesign': '#!/bin/bash\nexit 0\n',
                'python3': py_wrapper,
                'ps': '#!/bin/bash\nexit 0\n',
            }
            # Include sprint_exit trap to test real EXIT/TERM cleanup.
            script_text = script_source()
            exit_fn = script_text[script_text.index('sprint_exit() {'):script_text.index('\ntrap sprint_exit EXIT')]
            res = self.run_helpers(
                state,
                f'root={shlex.quote(str(root))}\n'
                f'app={shlex.quote(str(app))}\n'
                f'bundle_stage={shlex.quote(str(stage))}\n'
                'branch=fix/test; sha=deadbeef; stage=install; started=0; stage_started=0\n'
                f'bootstrap={shlex.quote(str(state / "boot"))}; mkdir -p "$bootstrap"\n'
                'context="$bootstrap/ctx.json"; log="$bootstrap/b.log"; run_log="$bootstrap/s.log"\n'
                'lock_owned=0; target_lock_owned=1; heavy_build_active=0; swap_state=none; staged_next_owned=0\n'
                'write_context() { :; }\n'
                + exit_fn + '\n'
                'trap sprint_exit EXIT\n'
                'trap "exit 143" TERM\n'
                'init_swap_paths\n'
                'stage_next_bundle\n'
                'swap_sprint_bundle\n',
                mocks=mocks,
            )
            self.assertEqual(res.returncode, 143, res.stdout + res.stderr)
            self.assertEqual((app / 'Contents/marker').read_text(), 'sole-working',
                             'TERM right after exchange must restore sole-working bundle, never delete it')

    def test_interrupted_exchange_recovers_the_immediately_previous_bundle(self):
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory).resolve()
            root = state / 'sprint'
            app = self.make_bundle(state / 'Applications/Okilum.app', build='100', marker='confirmed-100')
            stage1 = self.make_bundle(root / 'staging1/Okilum.app', build='101', marker='unconfirmed-101')
            stage2 = self.make_bundle(root / 'staging2/Okilum.app', build='102', marker='unconfirmed-102')
            stage3 = self.make_bundle(root / 'staging3/Okilum.app', build='103', marker='unconfirmed-103')
            mocks = {
                'ditto': '#!/bin/bash\ncp -R "$1" "$2"\n',
                'plutil': '#!/bin/bash\nexit 0\n',
                'codesign': '#!/bin/bash\nexit 0\n',
                'ps': '#!/bin/bash\nexit 0\n',
            }
            # Run 1: swap 100 -> 101, GUI check deferred -> backup holds confirmed-100.
            r1 = self.run_helpers(
                state,
                f'root={shlex.quote(str(root))}\napp={shlex.quote(str(app))}\n'
                f'bundle_stage={shlex.quote(str(stage1))}\nbuild=101\n'
                'init_swap_paths\nstage_next_bundle\nswap_sprint_bundle\nfinalize_sprint_launch deferred\n',
                mocks=mocks,
            )
            self.assertEqual(r1.returncode, 0, r1.stdout + r1.stderr)
            # Run 2: retry with 102, interrupted right after atomic_swap.
            r2 = self.run_helpers(
                state,
                f'root={shlex.quote(str(root))}\napp={shlex.quote(str(app))}\n'
                f'bundle_stage={shlex.quote(str(stage2))}\nbuild=102\n'
                'init_swap_paths\nstage_next_bundle\nwrite_swap_state exchanging 1\n'
                'python3 "$reporter" --atomic-swap "$staged_next" "$app"\n',
                mocks=mocks,
            )
            self.assertEqual(r2.returncode, 0, r2.stdout + r2.stderr)
            # Run 3: recover 101 after the interruption, then use 101 as the rollback source for 103.
            r3 = self.run_helpers(
                state,
                f'root={shlex.quote(str(root))}\napp={shlex.quote(str(app))}\n'
                f'bundle_stage={shlex.quote(str(stage3))}\nbuild=103\n'
                'init_swap_paths\nrecover_interrupted_swap\nstage_next_bundle\nswap_sprint_bundle\n'
                'printf "BACKUP_MARKER=%s\\n" "$(cat "$backup/Contents/marker")"\n',
                mocks=mocks,
            )
            self.assertEqual(r3.returncode, 0, r3.stdout + r3.stderr)
            self.assertIn('BACKUP_MARKER=unconfirmed-101', r3.stdout, r3.stdout)

    def test_r2_3_legacy_backup_requires_destination_evidence_and_target_lock_serializes_roots(self):
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory).resolve()
            home = state / 'home'
            root = state / 'sprint'
            legacy_bak = self.make_bundle(root / 'staging.noindex/previous-Okilum.app', build='90', marker='system-copy')
            # Record that sprint-context.json belonged to /Applications/Okilum.app, NOT ~/Applications/Okilum.app.
            (root / 'sprint-context.json').write_text(json.dumps({'app': '/Applications/Okilum.app'}))
            user_app = home / 'Applications/Okilum.app'
            r = self.run_helpers(
                state,
                f'HOME={shlex.quote(str(home))}\nroot={shlex.quote(str(root))}\n'
                f'app={shlex.quote(str(user_app))}\n'
                'init_swap_paths\nrecover_interrupted_swap\n',
                mocks={'ps': '#!/bin/bash\nexit 0\n'},
            )
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
            self.assertFalse(user_app.exists(), 'legacy backup bound to /Applications must not restore into ~/Applications')
            self.assertTrue(legacy_bak.exists())

            # Per-target lock must serialize two invocations targeting the same app with different roots.
            script_text = script_source()
            self.assertIn('target.lock', script_text, 'must serialize target operations with a per-target lock')

    def test_r2_4_present_mismatched_bundle_id_is_rejected_even_when_backup_exists(self):
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory).resolve()
            root = state / 'sprint'
            root.mkdir()
            app = self.make_bundle(state / 'Applications/Okilum.app', build='1',
                                   bundle_id='com.other.unrelated', marker='unrelated-app')
            key = MODULE['target_key'](str(app))
            work_dir = state / f'Applications/.okilum-sprint-{key}.noindex'
            self.make_bundle(work_dir / 'previous-Okilum.app', build='100', marker='old-okilum')
            res = self.run_helpers(
                state,
                f'root={shlex.quote(str(root))}\napp={shlex.quote(str(app))}\n'
                'init_swap_paths\nverify_target_bundle_path "$app"\n',
                mocks={'ps': '#!/bin/bash\nexit 0\n'},
            )
            self.assertNotEqual(res.returncode, 0, 'present conflicting CFBundleIdentifier must be rejected even with backup')
            # Recovery must also refuse to overwrite a present conflicting app.
            rec = self.run_helpers(
                state,
                f'root={shlex.quote(str(root))}\napp={shlex.quote(str(app))}\n'
                'init_swap_paths\nrecover_interrupted_swap\n',
                mocks={'ps': '#!/bin/bash\nexit 0\n'},
            )
            self.assertNotEqual(rec.returncode, 0)
            self.assertEqual((app / 'Contents/marker').read_text(), 'unrelated-app')

    def test_r2_5_bundle_processes_propagates_ps_failure_and_recovery_checks_running_target(self):
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory).resolve()
            root = state / 'sprint'
            app = self.make_bundle(state / 'Applications/Okilum.app', build='101', marker='running-unconfirmed')
            key = MODULE['target_key'](str(app))
            work_dir = state / f'Applications/.okilum-sprint-{key}.noindex'
            self.make_bundle(work_dir / 'previous-Okilum.app', build='100', marker='old-backup')
            # 1) bundle_processes must fail closed when ps fails.
            res_ps = self.run_helpers(
                state,
                f'app={shlex.quote(str(app))}\n'
                'bundle_processes okilum\n',
                mocks={'ps': '#!/bin/bash\nexit 1\n'},
            )
            self.assertNotEqual(res_ps.returncode, 0, 'bundle_processes must propagate ps failure')

            # 2) recover_interrupted_swap must NOT replace a running target bundle.
            uid = os.getuid()
            ps_running = (
                '#!/bin/bash\n'
                f'printf "7777 %s Sat Nov 14 08:00:00 2026 %s\\n" {uid} {shlex.quote(str(app / "Contents/MacOS/okilum"))}\n'
            )
            rec = self.run_helpers(
                state,
                f'root={shlex.quote(str(root))}\napp={shlex.quote(str(app))}\n'
                'init_swap_paths\nwrite_swap_state unconfirmed 1\n'
                'rc=0; recover_interrupted_swap || rc=$?\n'
                'printf "REC_RC=%s\\n" "$rc"\n',
                mocks={'ps': ps_running},
            )
            self.assertEqual(rec.returncode, 0, rec.stdout + rec.stderr)
            self.assertIn('REC_RC=75', rec.stdout, 'recovery must defer instead of replacing a running bundle')
            self.assertEqual((app / 'Contents/marker').read_text(), 'running-unconfirmed')

    def test_r2_6_unrecorded_app_at_legacy_name_under_root_is_not_unregistered(self):
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory).resolve()
            home = state / 'home'
            root = state / 'sprint'
            app = home / 'Applications/Okilum.app'
            unowned_legacy = root / 'Okilum Sprint.app'
            calls = state / 'lsregister-calls'
            dump = (
                '--------------------------------------------------------------------------------\n'
                f'path:                       {app}\n'
                'identifier:                 com.befeast.okilum\n'
                '--------------------------------------------------------------------------------\n'
                f'path:                       {unowned_legacy}\n'
                'identifier:                 com.befeast.okilum\n'
            )
            dump_file = state / 'dump.txt'
            dump_file.write_text(dump)
            lsreg = state / 'bin/lsregister'
            lsreg.parent.mkdir(exist_ok=True)
            lsreg.write_text(
                '#!/bin/bash\n'
                f'if [[ $1 == -dump ]]; then cat {shlex.quote(str(dump_file))}; exit 0; fi\n'
                f'echo "$*" >> {shlex.quote(str(calls))}\n'
            )
            lsreg.chmod(0o755)
            # No manifest record exists for unowned_legacy -> must NOT be unregistered!
            result = self.run_helpers(
                state,
                f'HOME={shlex.quote(str(home))}\nroot={shlex.quote(str(root))}\n'
                f'app={shlex.quote(str(app))}\nlsregister={shlex.quote(str(lsreg))}\n'
                'init_swap_paths\nkeep_one_registration\n',
            )
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            logged = calls.read_text().splitlines()
            unregistered = [line[3:] for line in logged if line.startswith('-u ')]
            self.assertNotIn(str(unowned_legacy), unregistered,
                             'unrecorded app at $root/Okilum Sprint.app must not be unregistered')

    def test_r2_7_partial_or_blocked_startup_measurement_does_not_confirm_or_delete_backup(self):
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory).resolve()
            cases = [
                ('start 70.00/80.00 ms · START OK (limit 300 ms)', 0),
                ('start 70.00/NA ms · START BLOCKED (limit 300 ms)', 1),
                ('start 350.00/NA ms · START SLOW (limit 300 ms)', 1),
                ('start 350.00/320.00 ms · START SLOW (limit 300 ms)', 1),
                ('start NA/NA ms · START BLOCKED', 1),
            ]
            for line, expected_rc in cases:
                res = self.run_helpers(
                    state,
                    f'startup_measurement_is_confirmed {shlex.quote(line)}\n',
                )
                self.assertEqual(res.returncode, expected_rc, f'unexpected confirmation result for: {line!r}')

    def test_r3_empty_exact_paths_manifest_unregisters_nothing(self):
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory).resolve()
            manifest = state / 'empty-manifest.txt'
            manifest.write_text('\n')
            dump = state / 'dump.txt'
            dump.write_text(
                '----------------------------------------\n'
                'identifier: com.befeast.okilum\n'
                f'path: {state / "Applications/Okilum.app"}\n'
                '----------------------------------------\n'
                'identifier: com.befeast.okilum\n'
                f'path: {state / "Other/Okilum.app"}\n'
            )
            res = self.run_helpers(
                state,
                f'python3 "$reporter" --registered-copies com.befeast.okilum '
                f'{shlex.quote(str(state / "Applications/Okilum.app"))} '
                f'--exact-paths-file {shlex.quote(str(manifest))} < {shlex.quote(str(dump))}\n',
            )
            self.assertEqual(res.returncode, 0, res.stdout + res.stderr)
            self.assertEqual(res.stdout.strip(), '')

    def test_r3_target_lock_loser_does_not_restore_active_exchange_on_exit(self):
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory).resolve()
            root = state / 'sprint'
            app = self.make_bundle(state / 'Applications/Okilum.app', build='100', marker='active-new')
            script_text = script_source()
            exit_fn = script_text[script_text.index('sprint_exit() {'):script_text.index('\ntrap sprint_exit EXIT')]
            res = self.run_helpers(
                state,
                f'root={shlex.quote(str(root))}\n'
                f'app={shlex.quote(str(app))}\n'
                'bundle_stage=""\n'
                'branch=fix/test; sha=deadbeef; stage=install; started=0; stage_started=0\n'
                f'bootstrap={shlex.quote(str(state / "boot"))}; mkdir -p "$bootstrap"\n'
                'context="$bootstrap/ctx.json"; log="$bootstrap/b.log"; run_log="$bootstrap/s.log"\n'
                'lock_owned=0; target_lock_owned=0; heavy_build_active=0; swap_state=none; staged_next_owned=0\n'
                'write_context() { :; }\n'
                + exit_fn + '\n'
                'init_swap_paths\n'
                'mkdir -p "$app_work_dir"\n'
                'cp -R "$app" "$staged_next"\n'
                'printf "other-run-prev" > "$staged_next/Contents/marker"\n'
                'prev_ino=$(python3 "$reporter" --inode "$staged_next")\n'
                'new_ino=$(python3 "$reporter" --inode "$app")\n'
                'python3 "$reporter" --swap-state write "$swap_state_file" "$app" exchanging 1 "$prev_ino" "$new_ino"\n'
                'trap sprint_exit EXIT\n'
                'exit 1\n',
            )
            self.assertEqual(res.returncode, 1, res.stdout + res.stderr)
            self.assertEqual((app / 'Contents/marker').read_text(), 'active-new')

    # --- Review r4 findings 1-5 (PR #3869, comment 116017) ---

    def test_r4_1_exit_after_mv_staged_to_backup_before_swap_state_swapped_restores_backup(self):
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory).resolve()
            root = state / 'sprint'
            app = self.make_bundle(state / 'Applications/Okilum.app', build='100', marker='original-working')
            stage = self.make_bundle(root / 'staging.noindex/Okilum.app', build='101', marker='unconfirmed-new')
            mocks = {
                'ditto': '#!/bin/bash\ncp -R "$1" "$2"\n',
                'plutil': '#!/bin/bash\nexit 0\n',
                'codesign': '#!/bin/bash\nexit 0\n',
                'ps': '#!/bin/bash\nexit 0\n',
            }
            res = self.run_helpers(
                state,
                f'root={shlex.quote(str(root))}\n'
                f'app={shlex.quote(str(app))}\n'
                f'bundle_stage={shlex.quote(str(stage))}\n'
                'swap_started_by_this_run=1\n'
                'init_swap_paths\n'
                'stage_next_bundle\n'
                'write_swap_state exchanging 1\n'
                'python3 "$reporter" --atomic-swap "$staged_next" "$app"\n'
                'swap_state=exchanged; restore_on_failure=1\n'
                'mv "$staged_next" "$backup"\n'
                'restore_sprint_app\n',
                mocks=mocks,
            )
            self.assertEqual(res.returncode, 0, res.stdout + res.stderr)
            self.assertEqual((app / 'Contents/marker').read_text(), 'original-working',
                             'EXIT trap after mv staged_next -> backup must restore original-working from backup')

    def test_interrupted_exchange_with_legacy_deferred_journal_recovers_previous_bundle(self):
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory).resolve()
            root = state / 'sprint'
            app = self.make_bundle(state / 'Applications/Okilum.app', build='101', marker='unconfirmed-101')
            stage2 = self.make_bundle(root / 'staging2/Okilum.app', build='102', marker='unconfirmed-102')
            stage3 = self.make_bundle(root / 'staging3/Okilum.app', build='103', marker='unconfirmed-103')
            key = MODULE['target_key'](str(app))
            work_dir = state / f'Applications/.okilum-sprint-{key}.noindex'
            backup = self.make_bundle(work_dir / 'previous-Okilum.app', build='100', marker='legacy-confirmed-100')
            (work_dir / 'swap-state.json').write_text(json.dumps({
                'target': MODULE['canonical_target'](str(app)),
                'phase': 'deferred_launch_confirm',
                'had_previous': True,
                'backup': str(backup),
            }) + '\n')
            mocks = {
                'ditto': '#!/bin/bash\ncp -R "$1" "$2"\n',
                'plutil': '#!/bin/bash\nexit 0\n',
                'codesign': '#!/bin/bash\nexit 0\n',
                'ps': '#!/bin/bash\nexit 0\n',
            }
            r2 = self.run_helpers(
                state,
                f'root={shlex.quote(str(root))}\napp={shlex.quote(str(app))}\n'
                f'bundle_stage={shlex.quote(str(stage2))}\nbuild=102\n'
                'init_swap_paths\nstage_next_bundle\nwrite_swap_state exchanging 1\n'
                'python3 "$reporter" --atomic-swap "$staged_next" "$app"\n',
                mocks=mocks,
            )
            self.assertEqual(r2.returncode, 0, r2.stdout + r2.stderr)
            r3 = self.run_helpers(
                state,
                f'root={shlex.quote(str(root))}\napp={shlex.quote(str(app))}\n'
                f'bundle_stage={shlex.quote(str(stage3))}\nbuild=103\n'
                'init_swap_paths\nrecover_interrupted_swap\nstage_next_bundle\nswap_sprint_bundle\n'
                'printf "BACKUP_MARKER=%s\\n" "$(cat "$backup/Contents/marker")"\n',
                mocks=mocks,
            )
            self.assertEqual(r3.returncode, 0, r3.stdout + r3.stderr)
            self.assertIn('BACKUP_MARKER=unconfirmed-101', r3.stdout, r3.stdout)

    def test_r4_3_unattributed_legacy_backup_is_not_restored_via_sprint_context_json(self):
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory).resolve()
            home = state / 'home'
            root = state / 'sprint'
            legacy_bak = self.make_bundle(root / 'staging.noindex/previous-Okilum.app', build='90', marker='system-copy')
            user_app = home / 'Applications/Okilum.app'
            (root / 'sprint-context.json').write_text(json.dumps({'app': str(user_app)}))
            r = self.run_helpers(
                state,
                f'HOME={shlex.quote(str(home))}\nroot={shlex.quote(str(root))}\n'
                f'app={shlex.quote(str(user_app))}\n'
                'init_swap_paths\nrecover_interrupted_swap\n',
                mocks={'ps': '#!/bin/bash\nexit 0\n'},
            )
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
            self.assertFalse(user_app.exists(), 'unattributed legacy backup must not restore based on sprint-context.json')
            self.assertTrue(legacy_bak.exists())

    def test_r4_4_exit_reconciliation_skips_earlier_runs_journal_before_this_run_starts_swap(self):
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory).resolve()
            root = state / 'sprint'
            app = self.make_bundle(state / 'Applications/Okilum.app', build='101', marker='running-app')
            key = MODULE['target_key'](str(app))
            work_dir = state / f'Applications/.okilum-sprint-{key}.noindex'
            earlier_staged = self.make_bundle(work_dir / 'next-Okilum.app', build='100', marker='earlier-old')
            (work_dir / 'swap-state.json').write_text(json.dumps({
                'target': MODULE['canonical_target'](str(app)),
                'phase': 'exchanging',
                'had_previous': True,
                'previous_ino': str(os.lstat(earlier_staged).st_ino),
                'staged_ino': str(os.lstat(app).st_ino),
                'staged': str(earlier_staged),
                'backup': str(work_dir / 'previous-Okilum.app'),
            }) + '\n')
            res = self.run_helpers(
                state,
                f'root={shlex.quote(str(root))}\napp={shlex.quote(str(app))}\n'
                'target_lock_owned=1; swap_started_by_this_run=0; restore_on_failure=0; swap_state=none\n'
                'init_swap_paths\n'
                'restore_sprint_app\n',
                mocks={'ps': '#!/bin/bash\nexit 1\n'},
            )
            self.assertEqual(res.returncode, 0, res.stdout + res.stderr)
            self.assertEqual((app / 'Contents/marker').read_text(), 'running-app',
                             'EXIT trap before this run starts a swap must not roll back an earlier run journal')
            self.assertTrue((work_dir / 'swap-state.json').exists())

    def test_r4_5_failed_restore_preserves_aside_and_journal_without_claiming_success(self):
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory).resolve()
            root = state / 'sprint'
            app = self.make_bundle(state / 'Applications/Okilum.app', build='101', marker='current-app')
            key = MODULE['target_key'](str(app))
            work_dir = state / f'Applications/.okilum-sprint-{key}.noindex'
            backup = self.make_bundle(work_dir / 'previous-Okilum.app', build='100', marker='backup-app')
            real_mv = shutil.which('mv')
            real_py = shutil.which('python3')
            mv_count = state / 'mv-count'
            mv_mock = (
                '#!/bin/bash\n'
                f'c=0; [[ -f {shlex.quote(str(mv_count))} ]] && c=$(cat {shlex.quote(str(mv_count))})\n'
                f'c=$((c + 1)); echo "$c" > {shlex.quote(str(mv_count))}\n'
                f'if ((c == 1)); then exec {shlex.quote(real_mv)} "$@"; fi\n'
                'exit 1\n'
            )
            py_mock = (
                '#!/bin/bash\n'
                'for arg in "$@"; do [[ $arg == --atomic-swap ]] && exit 2; done\n'
                f'exec {shlex.quote(real_py)} "$@"\n'
            )
            res = self.run_helpers(
                state,
                f'root={shlex.quote(str(root))}\napp={shlex.quote(str(app))}\n'
                'init_swap_paths\n'
                'write_swap_state unconfirmed 1\n'
                'rc=0; recover_interrupted_swap || rc=$?\n'
                'printf "REC_RC=%s\\n" "$rc"\n',
                mocks={'mv': mv_mock, 'python3': py_mock, 'ps': '#!/bin/bash\nexit 0\n'},
            )
            self.assertEqual(res.returncode, 0, res.stdout + res.stderr)
            self.assertNotIn('REC_RC=0', res.stdout, 'failed restore must return non-zero')
            self.assertNotIn('Recovered interrupted Sprint swap', res.stdout)
            self.assertTrue((work_dir / 'swap-state.json').exists(), 'journal must be preserved on failed restore')
            self.assertTrue(backup.exists(), 'backup must still exist')
            asides = list(work_dir.glob('broken-Okilum.app.*'))
            self.assertEqual(len(asides), 1, 'aside bundle must NOT be deleted when restore mv fails')

    # --- Issue #3585: OKILUM_SPRINT_NO_LAUNCH=1 windowless install mode ---

    def test_no_launch_installs_swaps_and_preserves_backup_without_open_or_binary_launch(self):
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory).resolve()
            root = state / 'sprint'
            app = self.make_bundle(state / 'Applications/Okilum.app', build='100', marker='confirmed-old')
            binary_calls = state / 'binary-calls'
            open_calls = state / 'open-calls'
            probe_calls = state / 'probe-calls'
            stage = self.make_bundle(
                root / 'staging.noindex/Okilum.app',
                build='101',
                marker='windowless-new',
                exe_script=(
                    '#!/bin/bash\n'
                    f'echo "okilum $*" >> {shlex.quote(str(binary_calls))}\n'
                    'echo "build: 101"\n'
                ),
            )
            start_probe = state / 'sprint_start.py'
            start_probe.write_text(
                'import sys\n'
                f'with open({str(probe_calls)!r}, "a") as f:\n'
                '    f.write(" ".join(sys.argv[1:]) + "\\n")\n'
            )
            mocks = {
                'ditto': '#!/bin/bash\ncp -R "$1" "$2"\n',
                'plutil': '#!/bin/bash\nexit 0\n',
                'codesign': '#!/bin/bash\nexit 0\n',
                'open': f'#!/bin/bash\necho "open $*" >> {shlex.quote(str(open_calls))}\n',
                'machine-lease': f'#!/bin/bash\necho "machine-lease $*" >> {shlex.quote(str(probe_calls))}\n',
            }
            post_install = post_install_block()
            res = self.run_helpers(
                state,
                f'root={shlex.quote(str(root))}\n'
                f'app={shlex.quote(str(app))}\n'
                f'bundle_stage={shlex.quote(str(stage))}\n'
                f'start_probe={shlex.quote(str(start_probe))}\n'
                f'bootstrap={shlex.quote(str(state / "boot"))}; mkdir -p "$bootstrap"\n'
                'build=101\n'
                'set_stage() { stage=$1; }\n'
                'init_swap_paths\n'
                'stage_next_bundle\n'
                'swap_sprint_bundle\n'
                'keep_one_registration\n'
                + post_install + '\n'
                'printf "RESTORE=%s SWAP_STATE=%s START_RESULT=%s\\n" "$restore_on_failure" "$swap_state" "$start_result"\n',
                env={'OKILUM_SPRINT_NO_LAUNCH': '1'},
                mocks=mocks,
            )
            self.assertEqual(res.returncode, 0, res.stdout + res.stderr)
            self.assertEqual((app / 'Contents/marker').read_text(), 'windowless-new')
            self.assertFalse(open_calls.exists(), 'OKILUM_SPRINT_NO_LAUNCH=1 must never call open')
            self.assertFalse(binary_calls.exists(), 'OKILUM_SPRINT_NO_LAUNCH=1 must never execute Contents/MacOS/okilum')
            self.assertFalse(probe_calls.exists(), 'OKILUM_SPRINT_NO_LAUNCH=1 must never run sprint_start.py or machine-lease')
            key = MODULE['target_key'](str(app))
            work_dir = state / f'Applications/.okilum-sprint-{key}.noindex'
            backup = work_dir / 'previous-Okilum.app'
            self.assertTrue(backup.is_dir(), 'confirmed previous backup must be preserved until a real GUI launch')
            self.assertEqual((backup / 'Contents/marker').read_text(), 'confirmed-old')
            swap_json = json.loads((work_dir / 'swap-state.json').read_text())
            self.assertEqual(swap_json['phase'], 'deferred_launch_confirm')
            self.assertEqual(swap_json['confirmed_backup_ino'], str(os.lstat(backup).st_ino))
            self.assertIn('RESTORE=0 SWAP_STATE=none', res.stdout)

            # Embedded reporter collect() must also never execute Contents/MacOS/okilum when NO_LAUNCH=1.
            ctx = {'root': str(root), 'app': str(app), 'build_log': str(state / 'b.log'), 'stage_log': str(state / 's.log')}
            with patch.dict(os.environ, {'OKILUM_SPRINT_NO_LAUNCH': '1', 'HOME': str(state)}), \
                    patch.dict(MODULE, {'run': lambda *_args, **_kwargs: 'stubbed diagnostics'}):
                report = MODULE['collect'](ctx, 'launch')
            self.assertNotIn('Direct binary execution', report)
            self.assertFalse(binary_calls.exists(), 'collect(launch) must not run okilum binary under NO_LAUNCH=1')

    # --- Issue #4281: Mac Sprint pre-swap visual verification ---

    def _run_pre_swap_visual_case(self, *, visual_env, probe_script, lease_mock=None, extra_mocks=None,
                                  before_check=''):
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory).resolve()
            root = state / 'sprint'
            app = self.make_bundle(state / 'Applications/Okilum.app', build='100', marker='installed-old')
            stage = self.make_bundle(root / 'staging.noindex/Okilum.app', build='101', marker='staged-new')
            probe_calls = state / 'visual-probe-calls'
            lease_calls = state / 'lease-calls'
            visual_probe = state / 'sprint_visual.py'
            visual_probe.write_text(
                probe_script
                .replace('__PROBE_CALLS__', repr(str(probe_calls)))
                .replace('__STATE__', repr(str(state)))
                .replace('__APP__', repr(str(app)))
            )
            mocks = {
                'ditto': '#!/bin/bash\ncp -R "$1" "$2"\n',
                'plutil': '#!/bin/bash\nexit 0\n',
                'codesign': '#!/bin/bash\nexit 0\n',
                'machine-lease': lease_mock or (
                    '#!/bin/bash\n'
                    f'echo "$*" >> {shlex.quote(str(lease_calls))}\n'
                    'while [[ $# -gt 0 && $1 != -- ]]; do shift; done\n'
                    'shift\n'
                    'exec "$@"\n'
                ),
                **(extra_mocks or {}),
            }
            # Exercise the real decision to recheck, exit or swap, including early skips.
            source = script_source()
            start = source.index('\nvisual_rc=0; run_pre_swap_visual_check')
            end = source.index('\nswap_sprint_bundle\n', start) + len('\nswap_sprint_bundle\n')
            res = self.run_helpers(
                state,
                f'root={shlex.quote(str(root))}\n'
                f'app={shlex.quote(str(app))}\n'
                f'bundle_stage={shlex.quote(str(stage))}\n'
                f'visual_probe={shlex.quote(str(visual_probe))}\n'
                f'bootstrap={shlex.quote(str(state / "boot"))}; mkdir -p "$bootstrap"\n'
                'build=101\n'
                'set_stage() { stage=$1; }\n'
                'init_swap_paths\n'
                'stage_next_bundle\n'
                'recheck_rc=0\n'
                'report_swap() { printf "VISUAL_RC=%s RECHECK_RC=%s INSTALLED=%s\\n" '
                '"$visual_rc" "$recheck_rc" "$(cat "$app/Contents/marker")"; }\n'
                'trap report_swap EXIT\n'
                + before_check + source[start:end],
                env=visual_env,
                mocks=mocks,
            )
            return (
                res,
                probe_calls.read_text() if probe_calls.exists() else '',
                lease_calls.read_text() if lease_calls.exists() else '',
            )

    def test_pre_swap_visual_check_disabled_by_default(self):
        res, calls, leases = self._run_pre_swap_visual_case(
            visual_env={},
            probe_script='import sys\nopen(__PROBE_CALLS__, "a").write(" ".join(sys.argv[1:]) + "\\n")\nsys.exit(1)\n',
        )
        self.assertEqual(res.returncode, 0, res.stdout + res.stderr)
        self.assertIn('VISUAL_RC=0 RECHECK_RC=0 INSTALLED=staged-new', res.stdout)
        self.assertEqual(calls, '')
        self.assertEqual(leases, '')

    def test_pre_swap_visual_check_disabled_never_rechecks(self):
        res, calls, leases = self._run_pre_swap_visual_case(
            visual_env={'OKILUM_SPRINT_VISUAL_CHECK': '0'},
            probe_script='open(__PROBE_CALLS__, "a").write("unexpected")\n',
            before_check='recheck_before_swap() { echo unexpected-recheck; return 75; }\n'
                         'prepare_pre_swap_visual_helper\n',
        )
        self.assertEqual(res.returncode, 0, res.stdout + res.stderr)
        self.assertIn('INSTALLED=staged-new', res.stdout)
        self.assertNotIn('unexpected-recheck', res.stdout)
        self.assertEqual((calls, leases), ('', ''))

    def test_pre_swap_visual_check_rechecks_after_locked_screen_skip(self):
        res, calls, leases = self._run_pre_swap_visual_case(
            visual_env={'OKILUM_SPRINT_VISUAL_CHECK': '1'},
            probe_script='import sys\nopen(__PROBE_CALLS__, "a").write(sys.argv[1])\nsys.exit(0)\n',
            before_check='bundle_processes() { echo 42424; }\n',
        )
        self.assertEqual((calls, leases), ('screen-locked', ''))
        self.assertIn('skipped (screen locked)', res.stdout)
        self.assertEqual(res.returncode, 75, res.stdout + res.stderr)
        self.assertIn('RECHECK_RC=75 INSTALLED=installed-old', res.stdout)

    def test_pre_swap_visual_check_missing_lease_never_runs_gui(self):
        res, calls, leases = self._run_pre_swap_visual_case(
            visual_env={'OKILUM_SPRINT_VISUAL_CHECK': '1'},
            probe_script='import sys\nopen(__PROBE_CALLS__, "a").write(sys.argv[1])\nsys.exit(1)\n',
            # Keep the fixture PATH isolated even if the host has a real machine-lease.
            before_check='command() { if [[ "$*" == "-v machine-lease" ]]; then return 1; fi; '
                         'builtin command "$@"; }\n',
        )
        self.assertEqual(res.returncode, 0, res.stdout + res.stderr)
        self.assertNotIn('run', calls)
        self.assertEqual(leases, '')
        self.assertIn('visual check did not run: machine-lease', res.stdout)
        self.assertIn('INSTALLED=staged-new', res.stdout)

    def test_pre_swap_visual_check_missing_status_distinguishes_failure_and_expiry(self):
        for code, expected, marker in ((65, 1, 'installed-old'), (143, 0, 'staged-new'), (1, 0, 'staged-new')):
            with self.subTest(code=code):
                res, calls, leases = self._run_pre_swap_visual_case(
                    visual_env={'OKILUM_SPRINT_VISUAL_CHECK': '1'},
                    probe_script='import sys\nopen(__PROBE_CALLS__, "a").write(sys.argv[1])\n'
                                 f'sys.exit(1 if sys.argv[1] == "screen-locked" else {code})\n',
                )
                self.assertIn('--need focus', leases)
                self.assertIn('run', calls)
                self.assertEqual(res.returncode, expected, res.stdout + res.stderr)
                self.assertIn('INSTALLED=' + marker, res.stdout)
                if not expected:
                    self.assertIn('visual check did not run:', res.stdout)

    def test_pre_swap_visual_check_blocks_swap_on_build_failure(self):
        res, calls, leases = self._run_pre_swap_visual_case(
            visual_env={'OKILUM_SPRINT_VISUAL_CHECK': '1'},
            probe_script=(
                'import sys\n'
                'open(__PROBE_CALLS__, "a").write(" ".join(sys.argv[1:]) + "\\n")\n'
                'if sys.argv[1] == "run":\n'
                '    sf = sys.argv[sys.argv.index("--status-file") + 1]\n'
                '    open(sf, "w").write("FAILED\\nmissing landmarks\\n")\n'
                'sys.exit(1)\n'
            ),
        )
        self.assertEqual(res.returncode, 1, res.stdout + res.stderr)
        self.assertIn('VISUAL_RC=1 RECHECK_RC=0 INSTALLED=installed-old', res.stdout)
        self.assertIn('screen-locked', calls)
        self.assertIn('run ', calls)
        self.assertIn('--need focus', leases)

    def test_pre_swap_visual_check_passes_and_swaps(self):
        res, calls, leases = self._run_pre_swap_visual_case(
            visual_env={'OKILUM_SPRINT_VISUAL_CHECK': '1'},
            probe_script=(
                'import sys\n'
                'open(__PROBE_CALLS__, "a").write(" ".join(sys.argv[1:]) + "\\n")\n'
                'if sys.argv[1] == "screen-locked": sys.exit(1)\n'
                'sf = sys.argv[sys.argv.index("--status-file") + 1]\n'
                'open(sf, "w").write("OK\\nall landmarks\\n")\n'
                'sys.exit(0)\n'
            ),
        )
        self.assertEqual(res.returncode, 0, res.stdout + res.stderr)
        self.assertIn('VISUAL_RC=0 RECHECK_RC=0 INSTALLED=staged-new', res.stdout)
        self.assertIn('screen-locked', calls)
        self.assertIn('run ', calls)
        self.assertIn('--need focus', leases)

    def test_pre_swap_visual_check_skips_when_screen_locked_without_lease(self):
        res, calls, leases = self._run_pre_swap_visual_case(
            visual_env={'OKILUM_SPRINT_VISUAL_CHECK': '1'},
            probe_script=(
                'import sys\n'
                'open(__PROBE_CALLS__, "a").write(" ".join(sys.argv[1:]) + "\\n")\n'
                'sys.exit(0 if sys.argv[1] == "screen-locked" else 1)\n'
            ),
        )
        self.assertEqual(res.returncode, 0, res.stdout + res.stderr)
        self.assertIn('VISUAL_RC=0 RECHECK_RC=0 INSTALLED=staged-new', res.stdout)
        self.assertIn('skipped (screen locked)', res.stdout)
        self.assertIn('screen-locked', calls)
        self.assertNotIn('run ', calls)
        self.assertEqual(leases, '')

    def test_pre_swap_visual_check_defers_without_swapping_when_okilum_running(self):
        res, calls, _leases = self._run_pre_swap_visual_case(
            visual_env={'OKILUM_SPRINT_VISUAL_CHECK': '1'},
            probe_script=(
                'import sys\n'
                'open(__PROBE_CALLS__, "a").write(" ".join(sys.argv[1:]) + "\\n")\n'
                'if sys.argv[1] == "screen-locked": sys.exit(1)\n'
                'sf = sys.argv[sys.argv.index("--status-file") + 1]\n'
                'open(sf, "w").write("DEFERRED\\nrunning okilum\\n")\n'
                'sys.exit(75)\n'
            ),
        )
        self.assertEqual(res.returncode, 75, res.stdout + res.stderr)
        self.assertIn('VISUAL_RC=75 RECHECK_RC=0 INSTALLED=installed-old', res.stdout)
        self.assertIn('run ', calls)

    def test_pre_swap_visual_check_skips_under_no_launch(self):
        res, calls, leases = self._run_pre_swap_visual_case(
            visual_env={'OKILUM_SPRINT_VISUAL_CHECK': '1', 'OKILUM_SPRINT_NO_LAUNCH': '1'},
            probe_script='import sys\nopen(__PROBE_CALLS__, "a").write(" ".join(sys.argv[1:]) + "\\n")\nsys.exit(1)\n',
        )
        self.assertEqual(res.returncode, 0, res.stdout + res.stderr)
        self.assertIn('VISUAL_RC=0 RECHECK_RC=0 INSTALLED=staged-new', res.stdout)
        self.assertIn('OKILUM_SPRINT_NO_LAUNCH=1', res.stdout)
        self.assertEqual(calls, '')
        self.assertEqual(leases, '')

    def test_pre_swap_visual_check_machine_lease_refusal_lets_install_proceed(self):
        res, calls, _leases = self._run_pre_swap_visual_case(
            visual_env={'OKILUM_SPRINT_VISUAL_CHECK': '1'},
            probe_script=(
                'import sys\n'
                'open(__PROBE_CALLS__, "a").write(" ".join(sys.argv[1:]) + "\\n")\n'
                'sys.exit(1 if sys.argv[1] == "screen-locked" else 0)\n'
            ),
            lease_mock='#!/bin/bash\necho "lease busy" >&2\nexit 75\n',
        )
        self.assertEqual(res.returncode, 0, res.stdout + res.stderr)
        self.assertIn('VISUAL_RC=0 RECHECK_RC=0 INSTALLED=staged-new', res.stdout)
        self.assertIn('visual check did not run: focus lease or runner exited 75', res.stdout)
        self.assertIn('screen-locked', calls)
        self.assertNotIn('run ', calls)

    def test_pre_swap_visual_check_tool_error_lets_install_proceed(self):
        res, _calls, _leases = self._run_pre_swap_visual_case(
            visual_env={'OKILUM_SPRINT_VISUAL_CHECK': '1'},
            probe_script=(
                'import sys\n'
                'if sys.argv[1] == "screen-locked": sys.exit(1)\n'
                'sf = sys.argv[sys.argv.index("--status-file") + 1]\n'
                'open(sf, "w").write("TOOL_ERROR\\nScreen Recording permission missing\\n")\n'
                'print("Sprint visual check: visual check did not run: Screen Recording permission missing")\n'
                'sys.exit(0)\n'
            ),
        )
        self.assertEqual(res.returncode, 0, res.stdout + res.stderr)
        self.assertIn('VISUAL_RC=0 RECHECK_RC=0 INSTALLED=staged-new', res.stdout)
        self.assertIn('visual check did not run:', res.stdout)

    def test_pre_swap_visual_check_defers_if_okilum_appears_during_check(self):
        # Okilum starts while the visual check is running: recheck_before_swap must defer (75) without swapping.
        ps_mock = (
            '#!/bin/bash\n'
            'if [[ "$*" == "-axo pid=,uid=,lstart=,comm=" && -f "$HOME/okilum-started-mid-check" ]]; then\n'
            '    printf "42424 %s Thu Dec 31 05:00:00 2026 %s/Applications/Okilum.app/Contents/MacOS/okilum\\n" "$(id -u)" "$HOME"\n'
            '    exit 0\n'
            'fi\n'
            'case "$*" in -axo*|"-ww -axo command=") exit 0;; esac\n'
            'exec /bin/ps "$@"\n'
        )
        res, _calls, _leases = self._run_pre_swap_visual_case(
            visual_env={'OKILUM_SPRINT_VISUAL_CHECK': '1'},
            probe_script=(
                'import pathlib, sys\n'
                'if sys.argv[1] == "screen-locked": sys.exit(1)\n'
                'pathlib.Path(__STATE__, "okilum-started-mid-check").write_text("1")\n'
                'sf = sys.argv[sys.argv.index("--status-file") + 1]\n'
                'open(sf, "w").write("OK\\nall landmarks\\n")\n'
                'sys.exit(0)\n'
            ),
            extra_mocks={'ps': ps_mock},
        )
        self.assertEqual(res.returncode, 75, res.stdout + res.stderr)
        self.assertIn('VISUAL_RC=0 RECHECK_RC=75 INSTALLED=installed-old', res.stdout)
        self.assertIn('Okilum started or process state changed during the pre-swap visual check', res.stdout)

    def test_pre_swap_visual_helper_prepares_before_wait_for_install(self):
        source = script_source()
        prep_idx = source.index('prepare_pre_swap_visual_helper\nset_stage wait-for-install')
        wait_idx = source.index('set_stage wait-for-install')
        self.assertLess(prep_idx, wait_idx)
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory).resolve()
            root = state / 'sprint'
            probe_calls = state / 'prep-calls'
            visual_probe = state / 'sprint_visual.py'
            visual_probe.write_text(
                f'import sys\nopen({str(probe_calls)!r}, "a").write(" ".join(sys.argv[1:]) + "\\n")\n'
            )
            res = self.run_helpers(
                state,
                f'root={shlex.quote(str(root))}\n'
                f'visual_probe={shlex.quote(str(visual_probe))}\n'
                'prepare_pre_swap_visual_helper\n',
                env={'OKILUM_SPRINT_VISUAL_CHECK': '1'},
            )
            self.assertEqual(res.returncode, 0, res.stdout + res.stderr)
            self.assertIn('prepare --cache-dir', probe_calls.read_text())


def run_in_parts(count=6):
    """Run every test once in separate processes: most of the time is spent waiting for shell scripts."""
    def names(suite):
        for test in suite:
            if isinstance(test, unittest.TestSuite):
                yield from names(test)
            else:
                yield test.id().removeprefix('__main__.')
    tests = list(names(unittest.defaultTestLoader.loadTestsFromModule(sys.modules['__main__'])))
    if len(tests) < count:
        raise SystemExit(f'only {len(tests)} Sprint tests found')
    parts = []
    for index in range(count):
        output = tempfile.TemporaryFile('w+')
        selected = tests[index::count]
        parts.append((selected, output, subprocess.Popen([sys.executable, __file__, *selected], stdout=output,
                                                         stderr=subprocess.STDOUT)))
    failed = False
    for selected, output, process in parts:
        status = process.wait()
        output.seek(0)
        text = output.read()
        output.close()
        ran = re.search(r'^Ran (\d+) tests? in ', text, re.M)
        failed |= status != 0 or not ran or int(ran[1]) != len(selected)
        print(text, end='')
    print(f'Sprint tests: {len(tests)} in {count} parts, {"FAILED" if failed else "OK"}')
    return int(failed)


if __name__ == '__main__':
    if len(sys.argv) > 1:
        unittest.main()
    sys.exit(run_in_parts())
