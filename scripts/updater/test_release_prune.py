"""Forgejo beta prerelease pruning (`release.py prune`, its own release-publish job), and promotion of a pruned build."""
import contextlib
import io
import json
import os
from pathlib import Path
import sys
import subprocess
import tempfile
import threading
import time
import types
import unittest
from unittest.mock import patch
import urllib.parse
import xml.etree.ElementTree as ET

import yaml

sys.path.insert(0, str(Path(__file__).resolve().parent))
import release

ROOT = Path(__file__).resolve().parents[2]

SPARKLE = release.release_notes.SPARKLE
SOURCE = '1' * 40


def appcast(*items):
    """items: (build, channel), newest first, as the real feed orders them."""
    body = ''.join(f'<item><title>Okilum 0.1.{build}</title><sparkle:version>{build}</sparkle:version>'
                   f'<sparkle:channel>{channel}</sparkle:channel>'
                   f'<okilum:source>{SOURCE}</okilum:source></item>' for build, channel in items)
    return (f'<?xml version="1.0" encoding="utf-8"?><rss xmlns:sparkle="{SPARKLE.strip("{}")}" '
            f'xmlns:okilum="{release.release_notes.OKILUM.strip("{}")}" version="2.0">'
            f'<channel><title>Okilum updates</title>{body}</channel></rss>').encode()


def beta(build, prerelease=True, **extra):
    return dict({'id': 100_000 + build, 'tag_name': f'macos-stable-{build}', 'prerelease': prerelease,
                 'draft': False, 'assets': []}, **extra)


class FakeForgejo:
    """Forgejo releases API: paginated list, release DELETE, tag lookup, PATCH."""

    def __init__(self, releases, page_cap=50, fail=None, clock=None, delay=0):
        self.releases = list(releases)
        self.page_cap = page_cap
        self.fail = fail or {}
        self.log = []
        self.timeouts = []
        self.clock, self.delay = clock, delay

    def call(self, method, path, body=None, content_type='application/json', raw=False, *, timeout=300):
        self.log.append((method, path))
        self.timeouts.append(timeout)
        if self.clock is not None:
            # A slow server answers after `delay`; a hanging one hits the request timeout.
            self.clock.now += min(self.delay, timeout)
            if self.delay > timeout:
                raise TimeoutError('timed out')
        if '/tags' in path and not path.startswith('/releases/tags/'):
            raise AssertionError(f'git tag API must never be called: {method} {path}')
        failure = self.fail.get((method, path.split('?')[0]))
        if failure is not None:
            raise failure
        if method == 'GET' and path.startswith('/releases?'):
            query = urllib.parse.parse_qs(path.split('?', 1)[1])
            page, limit = int(query['page'][0]), min(int(query['limit'][0]), self.page_cap)
            # Forgejo returns newest first by creation, not by build number.
            return self.releases[(page - 1) * limit:page * limit]
        if method == 'DELETE' and path.startswith('/releases/') and '/assets/' not in path:
            ident = int(path.rsplit('/', 1)[1])
            self.releases = [r for r in self.releases if r['id'] != ident]
            return None
        if method == 'PATCH':
            ident = int(path.rsplit('/', 1)[1])
            next(r for r in self.releases if r['id'] == ident).update(body)
            return None
        raise AssertionError((method, path))

    def release(self, tag):
        return next((r for r in self.releases if r['tag_name'] == tag), None)

    def upload(self, release, name, data):
        release['assets'].append({'id': len(self.log), 'name': name, 'data': data})

    def download(self, tag, name):
        return next(a['data'] for a in self.release(tag)['assets'] if a['name'] == name)

    def tags(self):
        return sorted(r['tag_name'] for r in self.releases)


class FakeR2:
    def __init__(self, objects=None, fail=None):
        self.objects = dict(objects or {})
        self.fail = fail

    def call(self, method, key, data=b'', content_type=None, cache=None, *, timeout=300):
        if self.fail is not None:
            raise self.fail
        if method != 'GET':
            raise AssertionError(method)
        return self.objects.get(key)

    def put(self, key, data, content_type, cache=None):
        self.objects[key] = data


class Clock:
    def __init__(self):
        self.now = 1000.0

    def __call__(self):
        return self.now


def prune(forgejo, r2, **kwargs):
    stderr = io.StringIO()
    with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(stderr):
        deleted = release.prune_releases(forgejo, r2, 'okilum', **kwargs)
    return deleted, stderr.getvalue()


def builds(tags):
    return sorted(int(tag.rsplit('-', 1)[1]) for tag in tags if release.BUILD_TAG.fullmatch(tag))


class PlanTests(unittest.TestCase):
    def test_order_is_numeric_not_string(self):
        # As strings, '9999' > '10010' and '998' > '10000'; numerically they are the oldest.
        releases = [beta(b) for b in (998, 9999, 10000, 10005, 10010)]
        doomed, kept = release.plan_prune(releases, current=10010, stable=10010, keep=3)
        self.assertEqual(sorted(r['tag_name'] for r in doomed), ['macos-stable-998', 'macos-stable-9999'])
        self.assertEqual(kept, {10000, 10005, 10010})

    def test_current_and_builds_from_stable_up_are_kept_beyond_the_limit(self):
        releases = [beta(b) for b in range(100, 140)]
        doomed, kept = release.plan_prune(releases, current=101, stable=105, keep=30)
        self.assertEqual(kept, {101} | set(range(105, 140)))
        self.assertEqual(sorted(int(r['tag_name'][13:]) for r in doomed), [100, 102, 103, 104])

    def test_a_release_listed_on_two_pages_counts_once(self):
        # A publication during pagination shifts pages, so Forgejo can return
        # the same release twice; it must not push a unique build out of the
        # newest `keep` or be deleted twice.
        releases = [beta(b) for b in range(1, 6)]
        releases.insert(1, dict(releases[0]))  # build 1 listed twice
        releases.insert(0, dict(releases[-1]))  # build 5 listed twice
        doomed, kept = release.plan_prune(releases, current=5, stable=5, keep=3)
        self.assertEqual(kept, {3, 4, 5})
        self.assertEqual(sorted(r['tag_name'] for r in doomed), ['macos-stable-1', 'macos-stable-2'])

    def test_only_published_numeric_prereleases_are_candidates(self):
        releases = [beta(b) for b in range(1, 6)] + [
            beta(0, prerelease=False),                           # promoted Stable
            {'id': 1, 'tag_name': 'macos-stable', 'prerelease': False},   # feed release
            {'id': 2, 'tag_name': 'macos-stable', 'prerelease': True},
            {'id': 3, 'tag_name': 'macos-stable-12-rc', 'prerelease': True},
            {'id': 4, 'tag_name': 'v0.1.3', 'prerelease': True},
            {'id': 5, 'tag_name': 'windows-stable-1', 'prerelease': True},
            beta(-1, draft=True) | {'tag_name': 'macos-stable-7'},  # drafts are left alone
        ]
        doomed, _ = release.plan_prune(releases, current=5, stable=5, keep=1)
        self.assertEqual(sorted(r['tag_name'] for r in doomed),
                         ['macos-stable-1', 'macos-stable-2', 'macos-stable-3', 'macos-stable-4'])


class PruneTests(unittest.TestCase):
    def setUp(self):
        # 120 betas over three pages, 9 promoted Stables, the feed release and unrelated tags,
        # in Forgejo's creation order (newest first).
        self.unrelated = [{'id': 1, 'tag_name': 'macos-stable', 'prerelease': False, 'draft': False},
                          {'id': 2, 'tag_name': 'okilum-pdf-v1.2.0', 'prerelease': True, 'draft': False},
                          {'id': 3, 'tag_name': 'linux-beta', 'prerelease': True, 'draft': False}]
        self.promoted = [beta(b, prerelease=False) for b in range(1000, 1090, 10)]
        betas = [beta(b) for b in range(1000, 1120) if b % 10]
        self.forgejo = FakeForgejo(sorted(betas + self.promoted, key=lambda r: -r['id']) + self.unrelated)
        self.r2 = FakeR2({'okilum/appcast.xml': appcast((1119, 'beta'), (1050, 'stable'), (1040, 'stable'))})

    def test_keeps_newest_thirty_promoted_stables_and_unrelated_tags(self):
        self.r2.objects['okilum/appcast.xml'] = appcast((1119, 'beta'), (1100, 'stable'))
        deleted, _ = prune(self.forgejo, self.r2)
        tags = self.forgejo.tags()
        kept_betas = [b for b in builds(tags) if b % 10]
        self.assertEqual(len(kept_betas), 30)
        self.assertEqual(min(kept_betas), max(b for b in range(1000, 1120) if b % 10) - 32)
        for entry in self.promoted + self.unrelated:
            self.assertIn(entry['tag_name'], tags)
        self.assertEqual(len(deleted), 108 - 30)
        # Three full pages plus the empty one ended the listing.
        self.assertEqual([p for m, p in self.forgejo.log if m == 'GET'],
                         [f'/releases?page={n}&limit=50' for n in (1, 2, 3, 4)])
        self.assertTrue(all(m in ('GET', 'DELETE') for m, _ in self.forgejo.log))

    def test_stable_and_newer_builds_are_kept_beyond_thirty(self):
        deleted, warning = prune(self.forgejo, self.r2)
        kept = builds(self.forgejo.tags())
        self.assertTrue(all(b in kept for b in range(1050, 1120) if b % 10 or b <= 1080))
        self.assertTrue(all(b not in kept for b in range(1001, 1050) if b % 10))
        self.assertIn('more than 30', warning)
        self.assertEqual(len(deleted), 45)

    def test_no_stable_in_the_feed_prunes_nothing(self):
        self.r2.objects['okilum/appcast.xml'] = appcast((1119, 'beta'))
        before = self.forgejo.tags()
        deleted, warning = prune(self.forgejo, self.r2)
        self.assertEqual((deleted, self.forgejo.tags()), ([], before))
        self.assertIn('no Stable build', warning)
        self.assertEqual(self.forgejo.log, [])

    def test_dry_run_lists_without_deleting(self):
        before = self.forgejo.tags()
        stdout = io.StringIO()
        with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(io.StringIO()):
            deleted = release.prune_releases(self.forgejo, self.r2, 'okilum', dry_run=True)
        self.assertEqual(self.forgejo.tags(), before)
        self.assertTrue(deleted)
        self.assertNotIn('DELETE', [m for m, _ in self.forgejo.log])
        self.assertIn('Would delete Forgejo release macos-stable-1001', stdout.getvalue())

    def test_errors_are_swallowed(self):
        failures = {
            'listing': (self.forgejo, {('GET', '/releases'): OSError('connection reset')}),
            'delete exits': (self.forgejo, {('DELETE', '/releases/101001'): SystemExit('DELETE: 500')}),
        }
        for name, (forgejo, fail) in failures.items():
            with self.subTest(name):
                forgejo.fail, forgejo.log = fail, []
                _, warning = prune(forgejo, self.r2)
                self.assertIn('pruning Forgejo releases stopped', warning)
        with self.subTest('R2 unreachable'):
            _, warning = prune(self.forgejo, FakeR2(fail=SystemExit('R2 GET: 503')))
            self.assertIn('R2 GET: 503', warning)
        with self.subTest('unreadable appcast'):
            _, warning = prune(self.forgejo, FakeR2({'okilum/appcast.xml': b'<rss'}))
            self.assertIn('pruning Forgejo releases stopped', warning)

    def test_slow_or_hanging_forgejo_stops_within_the_budget(self):
        for name, delay in (('slow', 7), ('hanging', 10_000)):
            with self.subTest(name):
                clock = Clock()
                forgejo = FakeForgejo(self.forgejo.releases, clock=clock, delay=delay)
                with patch.object(release.time, 'monotonic', clock):
                    start = clock.now
                    deleted, warning = prune(forgejo, self.r2)
                    elapsed = clock.now - start
                self.assertLessEqual(elapsed, release.PRUNE_BUDGET)
                self.assertTrue(all(t <= release.PRUNE_REQUEST_TIMEOUT for t in forgejo.timeouts))
                self.assertIn('pruning Forgejo releases stopped', warning)
                if name == 'slow':
                    # Listing and some deletions fit; the rest waits for the next run.
                    # The last request gets only what is left, so it times out at the budget.
                    self.assertRegex(warning, 'time budget used up|timed out')
                    self.assertTrue(0 < len(deleted) < 78)
                else:
                    self.assertEqual(deleted, [])
                    self.assertEqual(len(forgejo.log), 1)


class PublishTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        (self.root / 'Okilum.zip').write_bytes(b'zip')
        notes = self.root / 'notes.json'
        notes.write_text(json.dumps(dict(build=2000, source=SOURCE, platform='macos', channel='beta',
                                         previous_build=1999, previous_source='0' * 40, items=[])))
        environ = patch.dict(os.environ, {'OKILUM_RELEASE_NOTES': str(notes)})
        environ.start()
        self.addCleanup(environ.stop)
        os.environ.pop(release.PRUNE_DRY_RUN_ENV, None)
        self.r2 = FakeR2({'okilum/appcast.xml': appcast(*[(b, 'beta') for b in range(1999, 1949, -1)],
                                                         (1949, 'stable'))})

    def args(self, **extra):
        return types.SimpleNamespace(app='okilum', archive=str(self.root / 'Okilum.zip'), dmg=None,
                                     build=2000, short_version='0.1.2000', source=SOURCE, tree='2' * 40,
                                     signature='sig', channel='beta', **extra)

    def publish(self, forgejo, args):
        forgejo.call_real = forgejo.call

        def call(method, path, body=None, content_type='application/json', raw=False, **kwargs):
            if method == 'POST' and path == '/releases':
                created = beta(int(body['tag_name'].rsplit('-', 1)[1]), prerelease=body['prerelease'])
                created.update(target_commitish=body['target_commitish'], body=body['body'])
                forgejo.releases.insert(0, created)
                return created
            return forgejo.call_real(method, path, body, content_type, raw, **kwargs)

        forgejo.call = call
        with patch.object(release, 'Forgejo', return_value=forgejo), \
                patch.object(release, 'R2', return_value=self.r2), \
                contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            release.publish(args)

    def test_publish_itself_never_lists_or_deletes_releases(self):
        forgejo = FakeForgejo([beta(b) for b in range(1999, 1899, -1)])
        self.publish(forgejo, self.args())
        self.assertEqual(len(builds(forgejo.tags())), 101)
        self.assertEqual([m for m, _ in forgejo.log if m in ('GET', 'DELETE')], [])
        self.assertIn('okilum/macos/beta/latest.zip', self.r2.objects)

    def test_failed_publish_step_never_prunes(self):
        forgejo = FakeForgejo([beta(b) for b in range(1999, 1899, -1)])
        self.r2.put = lambda key, *rest: (_ for _ in ()).throw(SystemExit(f'R2 PUT {key}: 500'))
        with self.assertRaises(SystemExit):
            self.publish(forgejo, self.args())
        self.assertNotIn('DELETE', [m for m, _ in forgejo.log])

    def cli(self, forgejo, *argv, env=None):
        with patch.object(release, 'Forgejo', return_value=forgejo), \
                patch.object(release, 'R2', return_value=self.r2), \
                patch.object(sys, 'argv', ['release.py', '--app', 'okilum', 'prune', *argv]), \
                patch.dict(os.environ, env or {}), \
                contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            release.main()

    def test_prune_command_keeps_feed_head_and_everything_from_stable_up(self):
        forgejo = FakeForgejo([beta(b) for b in range(1999, 1899, -1)])
        self.cli(forgejo)
        self.assertEqual(builds(forgejo.tags()), list(range(1949, 2000)))

    def test_prune_command_dry_run_flag_and_env_delete_nothing(self):
        for argv, env in ((['--dry-run'], {}), ([], {release.PRUNE_DRY_RUN_ENV: '1'})):
            with self.subTest(env=env):
                forgejo = FakeForgejo([beta(b) for b in range(1999, 1899, -1)])
                self.cli(forgejo, *argv, env=env)
                self.assertEqual(len(builds(forgejo.tags())), 100)
                self.assertNotIn('DELETE', [m for m, _ in forgejo.log])

    def test_prune_command_never_fails(self):
        forgejo = FakeForgejo([], fail={('GET', '/releases'): SystemExit('GET /releases: 502')})
        self.cli(forgejo)  # returns normally: exit status 0
        with patch.dict(os.environ), contextlib.redirect_stderr(io.StringIO()):
            os.environ.pop('FORGEJO_TOKEN', None)
            release.prune(types.SimpleNamespace(app='okilum', dry_run=False))


class SlowBody:
    """An HTTP response that streams its body slower than any budget: each recv is quick,
    so urllib's inactivity timeout never fires."""

    def __init__(self, release_event):
        self.release_event = release_event

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        return False

    def read(self, *args):
        for _ in range(400):  # up to 20 s, released at the end of the test
            if self.release_event.wait(0.05):
                break
        return b'[]'


class StreamingTimeoutTests(unittest.TestCase):
    def test_slowly_streamed_body_cannot_outlast_the_budget(self):
        release_event = threading.Event()
        self.addCleanup(release_event.set)
        r2 = FakeR2({'okilum/appcast.xml': appcast((1119, 'beta'), (1050, 'stable'))})
        with patch.dict(os.environ, {'FORGEJO_TOKEN': 'test', 'FORGEJO_URL': 'https://forgejo.invalid'}), \
                patch.object(release.urllib.request, 'urlopen', return_value=SlowBody(release_event)) as urlopen:
            forgejo = release.Forgejo()
            started = time.monotonic()
            deleted, warning = prune(forgejo, r2, budget=1.0, request_timeout=0.4)
            elapsed = time.monotonic() - started
        self.assertEqual(deleted, [])
        self.assertLess(elapsed, 1.5)
        self.assertIn('request still running after 0.4 s', warning)
        # The real Forgejo.call made the request; its socket timeout was the per-request one.
        self.assertEqual(urlopen.call_args.kwargs['timeout'], 0.4)

    def test_budget_ends_requests_that_keep_streaming(self):
        release_event = threading.Event()
        self.addCleanup(release_event.set)
        clock = release.Budget(0.3, 20)
        with patch.dict(os.environ, {'FORGEJO_TOKEN': 'test'}), \
                patch.object(release.urllib.request, 'urlopen', return_value=SlowBody(release_event)):
            started = time.monotonic()
            with self.assertRaises(TimeoutError):
                clock.run(release.Forgejo().call, 'GET', '/releases?page=1&limit=50')
            self.assertLess(time.monotonic() - started, 0.8)
            with self.assertRaisesRegex(TimeoutError, 'budget used up'):
                clock.run(release.Forgejo().call, 'GET', '/releases?page=1&limit=50')


class DaemonThreadTests(unittest.TestCase):
    def test_hung_request_cannot_keep_the_process_alive(self):
        # A request that never returns is abandoned at the deadline; its worker is a
        # daemon thread, so the interpreter still exits right after prune returns.
        script = (
            'import sys, threading\n'
            f'sys.path.insert(0, {str(Path(release.__file__).parent)!r})\n'
            'import release\n'
            'hang = threading.Event()\n'
            'def call(*args, timeout):\n'
            '    hang.wait()\n'
            'clock = release.Budget(0.2, 0.1)\n'
            'try:\n'
            '    clock.run(call, "GET", "/releases")\n'
            'except TimeoutError:\n'
            '    pass\n'
            'workers = [t for t in threading.enumerate() if t is not threading.main_thread()]\n'
            'assert workers and all(t.daemon for t in workers), workers\n'
            'print("exiting", len(workers))\n')
        started = time.monotonic()
        result = subprocess.run([sys.executable, '-I', '-c', script], capture_output=True, text=True, timeout=30)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.strip(), 'exiting 1')
        self.assertLess(time.monotonic() - started, 10)


class WorkflowTests(unittest.TestCase):
    def load(self, name):
        return yaml.safe_load((ROOT / '.forgejo/workflows' / name).read_text())

    def test_prune_is_its_own_scheduled_workflow_outside_the_release_lock(self):
        prune = self.load('forgejo-prune.yml')
        events = prune[True]  # YAML 1.1 reads `on` as True
        self.assertEqual(set(events), {'schedule', 'workflow_dispatch'})
        self.assertEqual(events['schedule'], [{'cron': '17 */6 * * *'}])
        self.assertEqual(prune['concurrency']['group'], 'okilum-forgejo-prune')
        self.assertNotIn('okilum-forgejo-prune', self.load('release-publish.yml')['concurrency']['group'])
        job = prune['jobs']['prune']
        self.assertEqual(job['if'], "github.ref == 'refs/heads/main'")
        self.assertLessEqual(job['timeout-minutes'], 5)
        self.assertEqual(job['permissions'], {'contents': 'write'})
        self.assertEqual(job['steps'][-1]['run'], 'python3 scripts/updater/release.py --app okilum prune')

    def test_no_publication_or_promotion_workflow_refers_to_pruning(self):
        for path in sorted((ROOT / '.forgejo/workflows').glob('*.yml')):
            if path.name == 'forgejo-prune.yml':
                continue
            with self.subTest(workflow=path.name):
                text = path.read_text()
                self.assertNotIn('forgejo-prune', text)
                self.assertNotIn('okilum prune', text)
                self.assertNotIn('prune_releases', text)


class PromotePrunedBuildTests(unittest.TestCase):
    def test_promoting_a_pruned_build_succeeds_from_r2(self):
        r2 = FakeR2({'okilum/appcast.xml': appcast((2000, 'beta'), (1500, 'beta'), (1400, 'stable'))})
        forgejo = FakeForgejo([beta(2000), beta(1400, prerelease=False)])  # 1500 was pruned
        stderr = io.StringIO()
        with patch.object(release, 'Forgejo', return_value=forgejo), \
                patch.object(release, 'R2', return_value=r2), \
                contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(stderr):
            release.promote(types.SimpleNamespace(app='okilum', build=1500))
        items = ET.fromstring(r2.objects['okilum/appcast.xml']).findall('./channel/item')
        channels = {i.findtext(SPARKLE + 'version'): i.findtext(SPARKLE + 'channel') for i in items}
        self.assertEqual(channels['1500'], 'stable')
        self.assertNotIn('PATCH', [m for m, _ in forgejo.log])
        self.assertIn('macos-stable-1500 is absent', stderr.getvalue())

    def test_promoting_an_existing_build_still_marks_it_promoted(self):
        r2 = FakeR2({'okilum/appcast.xml': appcast((2000, 'beta'), (1400, 'stable'))})
        forgejo = FakeForgejo([beta(2000), beta(1400, prerelease=False)])
        with patch.object(release, 'Forgejo', return_value=forgejo), \
                patch.object(release, 'R2', return_value=r2), \
                contextlib.redirect_stdout(io.StringIO()):
            release.promote(types.SimpleNamespace(app='okilum', build=2000))
        self.assertIs(forgejo.release('macos-stable-2000')['prerelease'], False)


if __name__ == '__main__':
    unittest.main()
