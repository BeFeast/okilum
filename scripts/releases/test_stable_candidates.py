"""Night certification picks exact published betas and never promotes; offline."""
import contextlib
import io
import json
from pathlib import Path
import unittest
from unittest.mock import patch

import yaml

import release_notes
import stable_candidates as candidates

ROOT = Path(__file__).resolve().parents[2]
A, B, C, D, OLD = ('a' * 40, 'b' * 40, 'c' * 40, 'd' * 40, '0' * 40)
DISPATCH = '/actions/workflows/fast.yml/dispatches'


class Store:
    """Public feeds: per platform a list of (build, source), newest first, and the Stable head."""

    def __init__(self, betas, stable=(1, OLD)):
        self.objects = {}
        for platform in candidates.PLATFORMS:
            chain = betas[platform]
            for (build, source), previous in zip(chain, [*chain[1:], (None, None)]):
                self.objects[release_notes.key(source, platform, 'beta')] = {
                    'build': build, 'source': source,
                    'previous_build': previous[0], 'previous_source': previous[1]}
            for channel, head in (('beta', chain[0]), ('stable', stable)):
                self.publish(platform, channel, *head)

    def publish(self, platform, channel, build, source):
        if platform == 'linux-appimage':
            self.objects[f'okilum/linux/{channel}/latest.json'] = {
                'platform': platform, 'channel': channel, 'build': build, 'source': source}
        elif platform == 'windows':
            self.objects[f'okilum/windows/{channel}/releases.{channel}.json'] = {
                'Assets': [{'Version': f'0.1.{build}'}]}
            self.objects[f'okilum/windows/builds/{build}/release.json'] = {'build': build, 'source': source}
        else:
            self.objects.setdefault('mac', []).append((channel, build, source))

    def call(self, method, key):
        assert method == 'GET'
        if key == 'okilum/appcast.xml':
            items = ''.join(
                f'<item><s:channel>{channel}</s:channel><s:version>{build}</s:version>'
                f'<o:source>{source}</o:source></item>' for channel, build, source in self.objects['mac'])
            return (f'<rss xmlns:s="{release_notes.SPARKLE[1:-1]}" xmlns:o="{release_notes.OKILUM[1:-1]}">'
                    f'<channel>{items}</channel></rss>').encode()
        value = self.objects.get(key)
        return None if value is None else json.dumps(value).encode()


class Api:
    def __init__(self, shell=(), check=(), running=(), total=None):
        self.shell, self.check, self.running, self.total = dict(shell), dict(check), running, total
        self.posts = []

    def __call__(self, path, method='GET', body=None, timeout=30):
        if method == 'POST':
            self.posts.append((path, body))
            return None
        if path.startswith('/actions/runs?'):
            assert 'workflow_id=fast.yml' in path
            runs = [{'trigger_event': 'workflow_dispatch', 'event_payload': json.dumps(
                {'inputs': {'certification_source': source}})} for source in self.running]
            runs.append({'trigger_event': 'schedule', 'event_payload': '{}'})
            return {'total_count': len(runs) if self.total is None else self.total, 'workflow_runs': runs}
        source = path.split('/')[2]
        statuses = [{'context': context, 'status': states[source]} for context, states in (
            (candidates.CONTEXT, self.shell), (candidates.CHECK, self.check)) if source in states]
        # A nightly or push result of the same suite is not a certification.
        statuses.append({'context': 'fast / shell-full (schedule)', 'status': 'success'})
        return {'sha': source, 'statuses': statuses}


def same(chain):
    return {platform: list(chain) for platform in candidates.PLATFORMS}


class Survey(unittest.TestCase):
    def survey(self, store, **states):
        api = Api(**states)
        result = candidates.survey(store, api)
        self.assertEqual(api.posts, [])
        return result

    def test_morning_of_24_december_has_two_sources_to_certify(self):
        store = Store({'linux-appimage': [(8745, A)], 'macos': [(49323, B)], 'windows': [(49353, A)]})
        self.assertEqual(candidates.to_certify(self.survey(store)), [A, B])

    def test_finished_and_running_sources_are_not_repeated(self):
        store = Store({'linux-appimage': [(9, A)], 'macos': [(9, B)], 'windows': [(9, C)]})
        result = self.survey(store, shell={A: 'success'}, running=[B])
        self.assertEqual({p: r['candidate']['certification'] for p, r in result.items()},
                         {'linux-appimage': 'success', 'macos': 'running', 'windows': 'missing'})
        self.assertEqual(candidates.to_certify(result), [C])

    def test_a_red_beta_steps_back_to_the_next_published_one(self):
        chain = [(9, A), (8, B), (7, C)]
        for red in (dict(shell={A: 'failure'}), dict(check={A: 'failure'}),
                    dict(shell={A: 'skipped'}, check={A: 'failure'})):
            with self.subTest(red=red):
                result = self.survey(Store(same(chain)), **red)
                self.assertEqual(result['macos']['candidate'],
                                 {'build': 8, 'source': B, 'certification': 'missing'})
                self.assertEqual(candidates.to_certify(result), [B])
        # While the newest is still running nothing older is started.
        self.assertEqual(candidates.to_certify(self.survey(Store(same(chain)), running=[A])), [])
        # Every beta red: no candidate, and never the Stable build or anything older.
        result = self.survey(Store(same(chain), stable=(8, B)), shell={A: 'failure'})
        self.assertIsNone(result['windows']['candidate'])
        self.assertEqual(candidates.to_certify(result), [])
        self.assertIn('no candidate', candidates.report(result))

    def test_nothing_newer_than_stable(self):
        result = self.survey(Store(same([(5, A)]), stable=(5, A)))
        self.assertEqual(candidates.to_certify(result), [])
        self.assertIn('no newer beta', candidates.report(result))

    def test_chain_is_bounded_and_cannot_turn_back(self):
        chain = [(n, f'{n:040x}') for n in range(60, 20, -1)]
        found, _ = candidates.betas(Store(same(chain)), 'macos')
        self.assertEqual(len(found), candidates.DEPTH)
        # A re-signed Windows build overwrote the notes of its source: they now
        # point at a build newer than the one the chain came from.
        store = Store(same([(9, A), (6, B), (5, C)]))
        store.objects[release_notes.key(B, 'windows', 'beta')].update(previous_build=8, previous_source=D)
        found, _ = candidates.betas(store, 'windows')
        self.assertEqual([beta['build'] for beta in found], [9, 6])

    def test_unknown_state_fails_instead_of_dispatching(self):
        store = Store(same([(9, A)]))
        with self.assertRaises(ValueError):
            candidates.survey(store, Api(total=70))
        api = Api()
        with self.assertRaises(ValueError):
            candidates.certification(lambda path: {**api(path), 'sha': B}, A, set())

    def run_main(self, *arguments, **states):
        api = Api(**states)
        with patch.object(candidates.hourly_beta, 'api', api), \
                patch.object(candidates.hourly_beta, 'PublicFeeds', lambda: Store(same([(9, A)]))), \
                contextlib.redirect_stdout(io.StringIO()) as out, contextlib.redirect_stderr(io.StringIO()):
            candidates.main(list(arguments))
        return api.posts, out.getvalue()

    def test_only_certify_writes_and_only_a_certification(self):
        self.assertEqual(self.run_main()[0], [])
        self.assertEqual(json.loads(self.run_main('--json')[1])['macos']['candidate']['build'], 9)
        self.assertEqual(self.run_main('--certify')[0],
                         [(DISPATCH, {'ref': 'main', 'inputs': {'certification_source': A}})])
        self.assertEqual(self.run_main('--certify', shell={A: 'success'})[0], [])


class Workflow(unittest.TestCase):
    def test_night_schedule_dispatches_certification_only(self):
        text = (ROOT / '.forgejo/workflows/stable-night-certification.yml').read_text()
        workflow = yaml.load(text, Loader=yaml.BaseLoader)
        self.assertEqual(set(workflow['on']), {'schedule', 'workflow_dispatch'})
        for entry in workflow['on']['schedule']:
            minute, hour = map(int, entry['cron'].split()[:2])
            for offset in (2, 3):  # Israel, winter and summer
                self.assertTrue(3 * 60 <= (hour + offset) * 60 + minute < 5 * 60, entry)
        job, = workflow['jobs'].values()
        self.assertEqual(job['if'], "github.ref == 'refs/heads/main'")
        self.assertEqual(job['permissions'], {'actions': 'write', 'contents': 'read'})
        self.assertEqual(job['steps'][-1]['run'], 'python3 scripts/releases/stable_candidates.py --certify')
        # The Actions token only: no publishing, signing or mirror credential.
        self.assertEqual(text.count('secrets.'), 1)
        self.assertIn('secrets.GITHUB_TOKEN', text)
        self.assertIn('certification_source', yaml.load(
            (ROOT / '.forgejo/workflows/fast.yml').read_text(), Loader=yaml.BaseLoader)
            ['on']['workflow_dispatch']['inputs'])


if __name__ == '__main__':
    unittest.main()
