"""Night certification: one dispatch per source for ever, results from the run itself; offline."""
import contextlib
import io
import json
from pathlib import Path
import unittest
from unittest.mock import patch

import yaml

import dispatch_inputs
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


def run(number, source, status='success', **changes):
    return {'id': number, 'workflow_id': 'fast.yml', 'trigger_event': 'workflow_dispatch', 'prettyref': 'main',
            'status': status, 'html_url': f'https://example.invalid/{number}',
            'event_payload': json.dumps({'inputs': {'certification_source': source}}), **changes}


def jobs(number, check='success', shell='success'):
    return [{'run_id': number, 'name': name, 'status': status} for name, status in (
        ('check', check), ('shell-full', shell), ('certification-status', 'success'))]


class Api:
    """fast.yml's dispatch history, the jobs of its runs and main's history; records dispatches."""

    def __init__(self, runs=(), details=None, main=(A, B, C, D), total=None):
        self.runs, self.details = sorted(runs, key=lambda r: -r['id']), details or {}
        self.main, self.total, self.posts = main, total, []

    def __call__(self, path, method='GET', body=None, timeout=30):
        if method == 'POST':
            self.posts.append((path, body))
            return None
        if path.startswith('/actions/runs?'):
            query = dict(part.split('=') for part in path.split('?')[1].split('&'))
            assert (query['workflow_id'], query['event']) == ('fast.yml', 'workflow_dispatch')
            size, page = int(query['limit']), int(query['page'])
            return {'total_count': len(self.runs) if self.total is None else self.total,
                    'workflow_runs': self.runs[(page - 1) * size:page * size]}
        if path.startswith('/actions/runs/'):
            number = int(path.split('/')[3])
            return self.details.get(number, jobs(number))
        if path == '/branches/main':
            return {'commit': {'id': self.main[0]}}
        source = path.removeprefix('/git/commits/')
        parents = self.main[self.main.index(source) + 1:][:1]
        return {'sha': source, 'parents': [{'sha': parent} for parent in parents]}


def same(chain):
    return {platform: list(chain) for platform in candidates.PLATFORMS}


class Certification(unittest.TestCase):
    def main(self, api, *arguments, betas=((9, A),), stable=(1, OLD)):
        store = betas if isinstance(betas, Store) else Store(same(betas), stable)
        with patch.object(candidates.hourly_beta, 'api', api), \
                patch.object(candidates.hourly_beta, 'PublicFeeds', lambda: store), \
                contextlib.redirect_stdout(io.StringIO()) as out, contextlib.redirect_stderr(io.StringIO()) as err:
            candidates.main(list(arguments))
        self.assertTrue(all(path == DISPATCH and body['ref'] == 'main' and list(body['inputs']) ==
                            ['certification_source'] for path, body in api.posts))
        return [body['inputs']['certification_source'] for _, body in api.posts], out.getvalue(), err.getvalue()

    def state(self, runs, **details):
        api = Api(runs, details.get('details'))
        return candidates.verdict(api, candidates.certifications(api).get(A))

    def test_newer_red_check_wins_over_an_older_green_shell(self):
        # The combined commit status keeps the older shell-full success here.
        old, new = run(1, A), run(2, A, 'failure')
        self.assertEqual(self.state([old]), 'success')
        self.assertEqual(self.state([old, new], details={2: jobs(2, 'failure', 'skipped')}), 'failure')
        self.assertEqual(self.state([old, run(2, A, 'running')]), 'running')
        self.assertEqual(self.state([run(1, A, 'failure'), run(2, A)], details={1: jobs(1, 'failure')}), 'success')
        # A run of another source, or an ordinary manual run, says nothing about this one.
        self.assertEqual(self.state([run(3, B), run(4, '')]), 'missing')

    def test_incomplete_results_are_unknown(self):
        whole = jobs(5)
        for details in ([], whole[:1], whole[1:], [*whole, whole[1]], [{**j, 'run_id': 6} for j in whole],
                        [{'run_id': 5, 'name': 'shell-full'}, whole[0]], jobs(5, shell='cancelled'),
                        jobs(5, shell='skipped')):
            with self.subTest(details=details):
                self.assertEqual(self.state([run(5, A)], details={5: details}), 'unknown')
        # Both jobs passed, but the run did not: a status may never have reached the commit.
        self.assertEqual(self.state([run(5, A, 'failure')]), 'unknown')
        self.assertEqual(self.state([run(5, A, prettyref='feature')]), 'unknown')

    def test_one_dispatch_per_source_for_ever(self):
        self.assertEqual(self.main(Api(), '--certify')[0], [A])
        for status in ('success', 'failure', 'cancelled', 'running', 'waiting', 'blocked', 'unheard-of'):
            for details in (jobs(5), jobs(5, 'failure', 'skipped'), []):
                with self.subTest(status=status, details=details):
                    self.assertEqual(self.main(Api([run(5, A, status)], {5: details}), '--certify')[0], [])

    def test_unreadable_history_dispatches_nothing(self):
        broken = [{k: v for k, v in run(5, A).items() if k != 'event_payload'}] + [
            run(5, A, event_payload=payload) for payload in (None, '', '{}', '{"inputs": null}', '{')]
        for api in (*(Api([record]) for record in broken), Api([run(5, B)], total=2), Api(total=1),
                    Api([run(5, B, workflow_id='other.yml')]), Api([run(5, B, trigger_event='schedule')])):
            with self.subTest(runs=api.runs), self.assertRaises((ValueError, KeyError, TypeError)):
                self.main(api, '--certify')
            self.assertEqual(api.posts, [])

    def test_inputs_other_than_the_declared_ones_dispatch_nothing(self):
        # The parser agrees with YAML on the workflow file itself.
        inputs = yaml.load((ROOT / '.forgejo/workflows/fast.yml').read_text(),
                           Loader=yaml.BaseLoader)['on']['workflow_dispatch']['inputs']
        self.assertEqual(dispatch_inputs.declared('fast.yml'), {name: True for name in inputs})
        for recorded in ({'certificationSource': A}, {'certification_source': A, 'other': ''}):
            api = Api([run(5, A, 'failure', event_payload=json.dumps({'inputs': recorded}))])
            with self.subTest(recorded=recorded), self.assertRaises(ValueError):
                self.main(api, '--certify')
            self.assertEqual(api.posts, [])
        # Forgejo records an ordinary manual run, its empty source left out, as {}.
        self.assertEqual(self.main(Api([run(5, A, event_payload='{"inputs": {}}')]), '--certify')[0], [A])

    def test_history_is_read_to_its_oldest_page(self):
        others = [run(number, f'{number:040x}') for number in range(2, 140)]
        self.assertEqual(self.main(Api([run(1, A, 'failure'), *others]), '--certify')[0], [])
        self.assertEqual(self.main(Api(others), '--certify')[0], [A])

    def test_source_outside_main_history_is_skipped_with_a_message(self):
        store = Store({'linux-appimage': [(9, A)], 'macos': [(9, B)], 'windows': [(9, A)]})
        sent, _, messages = self.main(Api(main=(C, B)), '--certify', betas=store)
        self.assertEqual(sent, [B])
        self.assertIn(f'Skipped {A}', messages)
        # The walk is bounded in time, like the validator that would refuse the source.
        ticks = iter([0, 0, candidates.HISTORY_SECONDS + 1])
        with patch.object(candidates.hourly_beta, 'api', Api()):
            self.assertEqual(candidates.on_main([D], Api(), clock=lambda: next(ticks)), set())

    def test_only_the_current_beta_and_no_step_back(self):
        chain = [(9, A), (8, B), (7, C)]
        self.assertEqual(self.main(Api(), '--certify', betas=chain)[0], [A])
        red = Api([run(5, A, 'failure')], {5: jobs(5, 'failure', 'skipped')})
        self.assertEqual(self.main(red, '--certify', betas=chain)[0], [])
        self.assertEqual(self.main(Api(), '--certify', betas=[(9, A)], stable=(9, A))[0], [])
        # 24.12: Linux and Windows shared a source, Mac had its own.
        store = Store({'linux-appimage': [(8745, A)], 'macos': [(49323, B)], 'windows': [(49353, A)]})
        self.assertEqual(self.main(Api(), '--certify', betas=store)[0], [A, B])

    def test_morning_list_is_read_only_and_reaches_the_certified_beta(self):
        api = Api([run(5, B), run(6, A, 'failure')], {6: jobs(6, 'failure', 'skipped')})
        sent, text, _ = self.main(api, betas=[(9, A), (8, B), (7, C)])
        self.assertEqual(sent, [])
        self.assertIn(f'9 {A} failure https://example.invalid/6', text)
        self.assertIn(f'8 {B} success https://example.invalid/5', text)
        self.assertNotIn(C, text)
        rows = json.loads(self.main(api, '--json', betas=[(9, A), (8, B)])[1])['macos']['betas']
        self.assertEqual([row['certification'] for row in rows], ['failure', 'success'])

    def test_beta_chain_is_bounded_and_cannot_turn_back(self):
        chain = [(n, f'{n:040x}') for n in range(60, 20, -1)]
        self.assertEqual(len(candidates.betas(Store(same(chain)), 'macos')[0]), candidates.DEPTH)
        store = Store(same([(9, A), (6, B), (5, C)]))
        store.objects[release_notes.key(B, 'windows', 'beta')].update(previous_build=8, previous_source=D)
        self.assertEqual([beta['build'] for beta in candidates.betas(store, 'windows')[0]], [9, 6])


class Workflow(unittest.TestCase):
    def test_one_tick_that_ends_inside_the_night_window(self):
        text = (ROOT / '.forgejo/workflows/stable-night-certification.yml').read_text()
        workflow = yaml.load(text, Loader=yaml.BaseLoader)
        self.assertEqual(set(workflow['on']), {'schedule', 'workflow_dispatch'})
        self.assertEqual(workflow['on']['schedule'], [{'cron': '20 1 * * *'}])
        for offset in (2, 3):  # Israel, winter and summer
            start = (1 + offset) * 60 + 20
            self.assertGreaterEqual(start, 3 * 60)
            # The longest green certification of 14-24.12 took 38.3 min (run 42254).
            self.assertLessEqual(start + 39, 5 * 60)
        job, = workflow['jobs'].values()
        self.assertEqual(job['if'], "github.ref == 'refs/heads/main'")
        self.assertEqual(job['permissions'], {'actions': 'write', 'contents': 'read'})
        self.assertEqual(job['steps'][-1]['run'], 'python3 scripts/releases/stable_candidates.py --certify')
        # The Actions token only: no publishing, signing or mirror credential.
        self.assertEqual(text.count('secrets.'), 1)
        self.assertIn('secrets.GITHUB_TOKEN', text)


if __name__ == '__main__':
    unittest.main()
