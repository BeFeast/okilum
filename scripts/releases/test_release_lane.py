"""The pre-code lane check sees what a signed Windows build would wait for; offline."""
import contextlib
import io
import json
from pathlib import Path
import unittest
from unittest.mock import patch

import yaml

import dispatch_inputs
import release_lane as lane

ROOT = Path(__file__).resolve().parents[2]
# Active runs when re-sign run 44404 was dispatched (24.12, 08:57:56Z), from the Forgejo API.
MORNING = [
    (44394, 'release-publish.yml', 'running', {'platform': 'macos', 'run_id': '78792', 'attempt': '1'}),
    (44397, 'macos-release.yml', 'running', {}),
    (44400, 'releases.yml', 'running', {}),
    (44401, 'release-publish.yml', 'waiting', {'platform': 'windows', 'run_id': '78803', 'attempt': '2'}),
    (44402, 'release-publish.yml', 'waiting', {'platform': 'windows', 'run_id': '78838', 'attempt': '1'}),
    (44403, 'releases.yml', 'waiting', {'build': '49323', 'mac_only': 'true'}),
]


# As Forgejo records every releases.yml dispatch; an empty build or source is left out.
FLAGS = dict.fromkeys('linux_only linux_rollback mac_only pacman_final skip_windows supersede_pending sync_stable windows_only'
                      .split(), 'false')


def record(number, workflow, status, inputs):
    inputs = {**(FLAGS if workflow == 'releases.yml' else {'run_id': '1', 'attempt': '1'}), **inputs}
    return {'index_in_repo': number, 'workflow_id': workflow, 'status': status,
            'trigger_event': 'workflow_dispatch', 'html_url': f'https://example.invalid/{number}',
            'event_payload': json.dumps({'inputs': inputs})}


class Api:
    def __init__(self, *snapshots, short=False):
        self.snapshots, self.short, self.reads = list(snapshots), short, 0

    def __call__(self, path, method='GET', body=None, timeout=30):
        assert method == 'GET' and path.startswith('/actions/runs?')
        # Four workflows are read per check; then the next snapshot applies.
        runs = self.snapshots[min(self.reads // 4, len(self.snapshots) - 1)]
        self.reads += 1
        found = [record(*run) for run in runs if f'workflow_id={run[1]}&' in path]
        return {'total_count': len(found) + self.short, 'workflow_runs': found}


class ReleaseLane(unittest.TestCase):
    def test_replay_of_24_december(self):
        found = lane.blockers(Api(MORNING))
        # The rolling Beta mirror (44400, no inputs) has its own lock.
        self.assertEqual([item['run'] for item in found], [44394, 44397, 44401, 44402, 44403])

    def test_appimage_and_beta_mirror_never_count(self):
        self.assertEqual(lane.blockers(Api([
            (1, 'release-publish.yml', 'running', {'platform': 'appimage', 'run_id': '1'}),
            (2, 'releases.yml', 'waiting', {}),
            (3, 'releases.yml', 'waiting', {'source': 'a' * 40})])), [])

    def test_a_windows_build_would_stop_the_signing_command(self):
        item, = lane.blockers(Api([(7, 'windows-diagnostic.yml', 'waiting', {})]))
        self.assertEqual(item['reason'], 'stops okilum-sign-code')

    def test_membership_follows_the_workflows(self):
        stable = yaml.safe_load((ROOT / '.forgejo/workflows/releases.yml').read_text())['concurrency']['group']
        self.assertTrue(stable.startswith("${{ (inputs.build != '' || inputs.sync_stable) && 'okilum-macos-release' ||"))
        for inputs, expected in (({'build': '1'}, 'publication lock'), ({'sync_stable': 'true'}, 'publication lock'),
                                 ({'sync_stable': 'false'}, None), ({'build': ''}, None), ({}, None)):
            self.assertEqual(lane.reason('releases.yml', record(1, 'releases.yml', 'running', inputs)),
                             expected, inputs)

    def test_only_an_explicit_mapping_is_a_mirror(self):
        mirror = record(1, 'releases.yml', 'running', {})
        self.assertIsNone(lane.reason('releases.yml', mirror))
        absent = {k: v for k, v in mirror.items() if k != 'event_payload'}
        for broken in (absent, *({**mirror, 'event_payload': payload} for payload in (
                None, '', 'null', '{}', '{', '[]', '{"inputs": null}', '{"inputs": []}'))):
            with self.subTest(payload=broken.get('event_payload', 'absent')):
                self.assertEqual(lane.reason('releases.yml', broken), lane.UNKNOWN)
                # The whole command reports it as busy, never free.
                status, text, _ = self.run_main(lambda path, broken=broken, **_: (
                    {'total_count': 1, 'workflow_runs': [broken]} if 'workflow_id=releases.yml&' in path
                    else {'total_count': 0, 'workflow_runs': []}))
                self.assertEqual(status, 1)
                self.assertIn('unknown', text)

    def test_contradictory_records_are_unknown(self):
        for workflow, change in (
                ('releases.yml', {'workflow_id': 'release-publish.yml'}), ('releases.yml', {'status': 'success'}),
                ('releases.yml', {'trigger_event': 'push'}),
                ('releases.yml', {'event_payload': json.dumps({'inputs': {**FLAGS, 'build': 5}})}),
                ('releases.yml', {'event_payload': json.dumps({'inputs': {**FLAGS, 'sync_stable': 'perhaps'}})}),
                ('release-publish.yml', {'event_payload': '{"inputs": {}}'}),
                ('release-publish.yml', {'event_payload': json.dumps(
                    {'inputs': {'platform': 'other', 'run_id': '1', 'attempt': '1'}})})):
            with self.subTest(workflow=workflow, change=change):
                self.assertEqual(lane.reason(workflow, {**record(1, workflow, 'running', {}), **change}), lane.UNKNOWN)

    def test_a_build_that_ends_between_the_reads_is_still_seen(self):
        # The Mac build ends, having dispatched its publication, right after it is read.
        reads = []

        def api(path, **_):
            workflow = path.split('workflow_id=')[1].split('&')[0]
            reads.append(workflow)
            runs = []
            if workflow == 'release-publish.yml' and 'macos-release.yml' in reads:
                runs = [record(9, workflow, 'waiting', {'platform': 'macos'})]
            return {'total_count': len(runs), 'workflow_runs': runs}
        self.assertEqual([item['run'] for item in lane.blockers(api)], [9])
        self.assertEqual(reads[:4], ['windows-diagnostic.yml', 'macos-release.yml', 'release-publish.yml', 'releases.yml'])

    def test_inputs_other_than_the_declared_ones_are_unknown(self):
        for workflow in ('releases.yml', 'release-publish.yml'):  # the parser agrees with YAML
            inputs = yaml.load((ROOT / '.forgejo/workflows' / workflow).read_text(),
                               Loader=yaml.BaseLoader)['on']['workflow_dispatch']['inputs']
            self.assertEqual(dispatch_inputs.declared(workflow), {
                name: value.get('default') == '' and value.get('required') != 'true' for name, value in inputs.items()})
        for inputs in ({**FLAGS, 'build_number': '49323'}, {}, {k: v for k, v in FLAGS.items() if k != 'mac_only'}):
            broken = {**record(1, 'releases.yml', 'running', {}), 'event_payload': json.dumps({'inputs': inputs})}
            self.assertEqual(lane.reason('releases.yml', broken), lane.UNKNOWN, inputs)

    def test_a_platform_flag_without_a_build_is_unknown(self):
        for flag in set(FLAGS) - {'sync_stable'}:
            broken = record(1, 'releases.yml', 'running', {flag: 'true'})
            self.assertEqual(lane.reason('releases.yml', broken), lane.UNKNOWN, flag)

    def test_free_needs_two_empty_passes(self):
        # A source-only request ended during the first pass, having dispatched Windows.
        windows = [(7, 'windows-diagnostic.yml', 'waiting', {})]
        self.assertEqual([item['run'] for item in lane.check(Api([], windows))], [7])
        self.assertEqual(lane.check(Api([], [])), [])

    def test_an_incomplete_inventory_is_never_free(self):
        with self.assertRaises(ValueError):
            lane.blockers(Api([], short=True))

    def run_main(self, api, *arguments):
        now = [0.0]
        with patch.object(lane.hourly_beta, 'api', api), contextlib.redirect_stdout(io.StringIO()) as out, \
                contextlib.redirect_stderr(io.StringIO()):
            status = lane.main(list(arguments), clock=lambda: now[0],
                               sleep=lambda seconds: now.__setitem__(0, now[0] + seconds))
        return status, out.getvalue(), now[0]

    def test_exit_status_and_bounded_wait(self):
        self.assertEqual(self.run_main(Api([]))[0], 0)
        self.assertEqual(self.run_main(Api(MORNING))[::2], (1, 0.0))
        self.assertEqual(self.run_main(Api(MORNING, MORNING[:1], []), '--wait', '30')[::2],
                         (0, 2 * lane.POLL_SECONDS))
        status, _, waited = self.run_main(Api(MORNING), '--wait', '2')
        self.assertEqual(status, 1)
        self.assertLessEqual(waited, 120)
        self.assertEqual(len(json.loads(self.run_main(Api(MORNING), '--json')[1])), 5)


if __name__ == '__main__':
    unittest.main()
