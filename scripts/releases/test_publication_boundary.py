"""Exercise stale-head suppression and artifact provenance before publication."""
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location('macos_artifact', HERE / 'macos-artifact.py')
macos = importlib.util.module_from_spec(spec)
spec.loader.exec_module(macos)


class PublicationBoundary(unittest.TestCase):
    def setUp(self):
        # These boundary fixtures exercise artifact identity/commands, not git/API
        # note extraction (covered with real histories in test_release_notes.py).
        patcher = patch('publication.release_notes.prepare', side_effect=lambda store, client, platform, build, source:
                        dict(build=build, source='f' * 40, platform=platform, channel='beta',
                             previous_build=None, previous_source=None, items=[]))
        patcher.start(); self.addCleanup(patcher.stop)

    def test_only_successful_trusted_main_snapshot_is_eligible(self):
        import publication
        run = {'workflow_id': 'windows-diagnostic.yml', 'prettyref': 'main',
               'is_fork_pull_request': False, 'trigger_event': 'push',
               'status': 'success', 'commit_sha': 'latest'}
        self.assertTrue(publication.eligible(run, 'windows', 'latest'))
        self.assertTrue(publication.eligible({**run, 'trigger_event': 'schedule'}, 'windows', 'latest'))
        self.assertTrue(publication.eligible(run, 'windows', 'newer'))
        for state in ['running', 'cancelled', 'failure']:
            self.assertFalse(publication.eligible({**run, 'status': state}, 'windows', 'latest'))
        for changes in [{'prettyref': 'feature'}, {'trigger_event': 'pull_request'},
                        {'is_fork_pull_request': True}, {'workflow_id': 'ci.yml'}]:
            with self.assertRaises(ValueError):
                publication.eligible({**run, **changes}, 'windows', 'latest')

    def test_cancelled_or_failed_run_never_downloads_or_publishes(self):
        import publication
        from unittest.mock import Mock
        for state, sha in [('cancelled', 'latest'), ('failure', 'old'), ('skipped', 'old')]:
            api = Mock()
            api.call.side_effect = [{'status': state, 'commit_sha': sha, 'trigger_event': 'push'}, {'commit': {'id': 'latest'}}]
            with patch.object(publication.subprocess, 'run') as launch:
                publication.publish(api, 'windows', 12)
                launch.assert_not_called()
            self.assertEqual(api.call.call_count, 2)

    def test_publication_preserves_original_build_number_and_rechecks_main(self):
        import publication
        import io
        import zipfile
        from unittest.mock import Mock
        data = io.BytesIO()
        with zipfile.ZipFile(data, 'w') as archive:
            archive.writestr('okilum.pkg.tar.zst', b'package')
        run = {'workflow_id': 'linux-release.yml', 'prettyref': 'main',
               'is_fork_pull_request': False, 'trigger_event': 'push',
               'status': 'success', 'commit_sha': 'source', 'index_in_repo': 42}
        for final_head, expected in [('source', True), ('newer', True)]:
            api = Mock()
            api.call.side_effect = [run, {'commit': {'id': 'source'}},
                [{'id': i, 'name': name, 'expired': False, 'run_id': 12}
                 for i, name in enumerate(publication.ARTIFACTS['linux'])],
                data.getvalue(), {'commit': {'id': final_head}}]
            with patch.object(publication.subprocess, 'run') as launch, patch.object(publication, 'R2') as store:
                store.return_value.call.return_value = None
                publication.publish(api, 'linux', 12)
                self.assertEqual(launch.called, expected)
                if expected:
                    launch.assert_called_once()
                    command = launch.call_args.args[0]
                    self.assertEqual(command[:2], [publication.sys.executable,
                                     str(publication.SCRIPTS / 'arch/publish.py')])
                    self.assertEqual(command[2:7], ['publish', '--build', '5042', '--source', 'source'])
                    self.assertEqual(Path(command[8]).name, 'okilum.pkg.tar.zst')
                    self.assertEqual(launch.call_args.kwargs['env']['GITHUB_RUN_NUMBER'], '42')

    def test_linux_finishes_after_new_merge_but_rejects_newer_published_beta(self):
        import publication
        from unittest.mock import Mock
        run = {'workflow_id': 'linux-release.yml', 'prettyref': 'main',
               'is_fork_pull_request': False, 'trigger_event': 'push',
               'status': 'success', 'commit_sha': 'previous-main', 'index_in_repo': 42}
        self.assertTrue(publication.eligible(run, 'linux', 'new-main'))
        for changes in [{'prettyref': 'feature'}, {'is_fork_pull_request': True},
                        {'trigger_event': 'pull_request'}, {'workflow_id': 'ci.yml'}]:
            with self.assertRaises(ValueError):
                publication.eligible({**run, **changes}, 'linux', 'new-main')
        for status in ['failure', 'cancelled', 'running']:
            self.assertFalse(publication.eligible({**run, 'status': status}, 'linux', 'new-main'))
        api = Mock()
        api.call.side_effect = [run, {'commit': {'id': 'new-main'}}]
        with patch.object(publication, 'R2') as store, patch.object(publication.subprocess, 'run') as launch:
            store.return_value.call.return_value = json.dumps({'build': 5043}).encode()
            publication.publish(api, 'linux', 12)
            launch.assert_not_called()
            self.assertEqual(api.call.call_count, 2)

    def test_hourly_and_manual_snapshots_publish_after_main_advances(self):
        import publication
        import io
        import zipfile
        from unittest.mock import Mock
        data = io.BytesIO()
        with zipfile.ZipFile(data, 'w') as archive:
            archive.writestr('payload.zip', b'archive')
            # Manual builds record the commit they built (#1040).
            archive.writestr('release-source.txt', 'f' * 40)
        for platform in ['macos', 'windows']:
            for event in ['push', 'schedule', 'workflow_dispatch']:
                run = {'workflow_id': publication.WORKFLOWS[platform], 'prettyref': 'main',
                       'is_fork_pull_request': False, 'trigger_event': event,
                       'status': 'success', 'commit_sha': 'f' * 40, 'index_in_repo': 42}
                names = list(publication.ARTIFACTS[platform])
                artifacts = [{'id': i, 'name': name, 'expired': False, 'run_id': 12}
                             for i, name in enumerate(names)]
                api = Mock()
                api.call.side_effect = [run, {'commit': {'id': 'new-main'}}, artifacts,
                                       *[data.getvalue() for _ in names], {'commit': {'id': 'newer-main'}}]
                with patch.object(publication, 'R2') as store, patch.object(publication.subprocess, 'run') as launch:
                    store.return_value.call.return_value = None
                    publication.publish(api, platform, 12)
                    launch.assert_called_once()
                    self.assertEqual(launch.call_args.kwargs['env']['GITHUB_SHA'], 'f' * 40)
                    self.assertNotIn('--archive-only', launch.call_args.args[0])
                    self.assertEqual(launch.call_args.kwargs['env']['GITHUB_RUN_NUMBER'], '42')

    def test_each_feed_prevents_an_older_snapshot_from_publishing(self):
        import publication
        from unittest.mock import Mock
        feeds = {'linux': b'{"build": 5043}',
                 'windows': b'{"Assets": [{"Version": "0.1.5043"}]}',
                 'macos': b'<rss xmlns:s="http://www.andymatuschak.org/xml-namespaces/sparkle"><channel><item><s:version>5043</s:version></item></channel></rss>'}
        for platform, feed in feeds.items():
            run = {'workflow_id': publication.WORKFLOWS[platform], 'prettyref': 'main',
                   'is_fork_pull_request': False, 'trigger_event': 'schedule',
                   'status': 'success', 'commit_sha': 'old-main', 'index_in_repo': 42}
            api = Mock()
            api.call.side_effect = [run, {'commit': {'id': 'new-main'}}]
            with patch.object(publication, 'R2') as store, patch.object(publication.subprocess, 'run') as launch:
                store.return_value.call.return_value = feed
                self.assertEqual(publication.published_build(store(), platform), 5043)
                publication.publish(api, platform, 12)
                launch.assert_not_called()
                self.assertEqual(api.call.call_count, 2)

    def test_same_source_race_publishes_once_but_daily_windows_resign_still_publishes(self):
        import publication
        import io
        import zipfile
        from unittest.mock import Mock
        source = 'f' * 40
        data = io.BytesIO()
        with zipfile.ZipFile(data, 'w') as archive:
            archive.writestr('payload.zip', b'original signed bytes')
            archive.writestr('release-source.txt', source)
        for platform, resign, previous_source, expected in [
                ('macos', '', source, False), ('windows', '', source, False),
                ('windows', '5041', source, True),
                ('macos', '', 'a' * 40, True), ('windows', '', 'a' * 40, True)]:
            with self.subTest(platform=platform, resign=resign, previous_source=previous_source):
                run = dict(workflow_id=publication.WORKFLOWS[platform], prettyref='main',
                    is_fork_pull_request=False, trigger_event='workflow_dispatch', status='success',
                    commit_sha=source, index_in_repo=42,
                    event_payload={'inputs': {'resign_build': resign}})
                names = list(publication.ARTIFACTS[platform])
                api = Mock()
                api.call.side_effect = [run, {'commit': {'id': source}},
                    [dict(id=i, name=name, expired=False, run_id=12) for i, name in enumerate(names)],
                    *[data.getvalue() for _ in names], {'commit': {'id': source}}]
                payload = dict(build=5042, source=source, platform=platform, channel='beta',
                    previous_build=5041, previous_source=previous_source, items=[])
                with patch.object(publication, 'R2') as store, \
                        patch.object(publication.release_notes, 'prepare', return_value=payload), \
                        patch.object(publication.subprocess, 'run') as launch:
                    store.return_value.call.return_value = None
                    publication.publish(api, platform, 12)
                    self.assertEqual(launch.called, expected)
                    self.assertEqual(store.return_value.put.called, expected)


class ExplicitSourcePublication(unittest.TestCase):
    def setUp(self):
        patcher = patch('publication.release_notes.prepare', side_effect=lambda store, client, platform, build, source:
                        dict(build=build, source=source, platform=platform, channel='beta',
                             previous_build=None, previous_source=None, items=[]))
        patcher.start(); self.addCleanup(patcher.stop)

    """#1040: a manual run that built an older main commit publishes to the archive only."""

    def publish(self, marker, final_head='c' * 40, event='workflow_dispatch', feed=9999):
        import publication
        import io
        import zipfile
        from unittest.mock import Mock
        data = io.BytesIO()
        with zipfile.ZipFile(data, 'w') as archive:
            archive.writestr('okilum-0.1.5042-1-x86_64.pkg.tar.zst', b'package')
            if marker is not None:
                archive.writestr(publication.SOURCE_FILE, marker + '\n')
        run = {'workflow_id': 'linux-release.yml', 'prettyref': 'main',
               'is_fork_pull_request': False, 'trigger_event': event,
               'status': 'success', 'commit_sha': 'c' * 40, 'index_in_repo': 42}
        api = Mock()
        api.call.side_effect = [run, {'commit': {'id': 'c' * 40}},
                                [{'id': i, 'name': name, 'expired': False, 'run_id': 12}
                                 for i, name in enumerate(publication.ARTIFACTS['linux'])],
                                data.getvalue(), {'commit': {'id': final_head}}]
        launches = []

        def run_command(args, **kwargs):
            if args[:2] == ['git', 'merge-base']:
                return subprocess.CompletedProcess(args, 0)
            launches.append(args)
            return subprocess.CompletedProcess(args, 0)
        with patch.object(publication, 'R2') as store, \
                patch.object(publication.subprocess, 'run', side_effect=run_command):
            # By default the beta feed already holds a newer build than this run.
            store.return_value.call.return_value = json.dumps({'build': feed, 'source': 'c' * 40}).encode()
            publication.publish(api, 'linux', 12)
        return launches

    def test_scheduled_tick_that_built_main_tip_publishes_to_beta(self):
        # The tick's own commit is its old snapshot; it built main's newer tip instead.
        launches = self.publish('d' * 40, event='schedule', feed=1)
        self.assertEqual(len(launches), 1)
        self.assertNotIn('--archive-only', launches[0])
        self.assertIn('d' * 40, launches[0])

    def test_an_older_recorded_source_is_published_to_the_archive(self):
        launches = self.publish('d' * 40)
        self.assertEqual(len(launches), 1)
        command = launches[0]
        self.assertIn('--archive-only', command)
        self.assertEqual(command[command.index('--source') + 1], 'd' * 40)

    def test_main_moving_on_during_transfer_does_not_stop_an_archive_publication(self):
        # The point of an explicit source is that main has moved past it.
        launches = self.publish('d' * 40, final_head='e' * 40)
        self.assertEqual(len(launches), 1)
        self.assertIn('--archive-only', launches[0])

    def test_the_run_own_commit_is_an_ordinary_snapshot(self):
        # Control: recording the run's own commit is not archive-only, so the newer feed refuses it.
        self.assertEqual(self.publish('c' * 40), [])

    def test_a_manual_build_without_its_record_is_refused(self):
        with self.assertRaisesRegex(ValueError, 'did not record its source'):
            self.publish(None)

    def test_a_malformed_marker_is_refused(self):
        with self.assertRaisesRegex(ValueError, 'Invalid source'):
            self.publish('not-a-sha')


class MacOSArtifact(unittest.TestCase):
    def test_signed_archive_moves_between_hosts_and_preserves_metadata(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            archive = root / 'notarized.zip'
            archive.write_bytes(b'original signed archive')
            dmg = root / 'Okilum-0.1.7000.dmg'
            dmg.write_bytes(b'original signed disk image')
            stage = root / 'stage'
            env = {'ARCHIVE': str(archive), 'DMG': str(dmg), 'BUILD': '7000', 'DISPLAY_VERSION': '0.1.7000',
                   'SOURCE_SHA': 'a' * 40, 'SOURCE_TREE': 'b' * 40, 'SIGNATURE': 'signature',
                   'GITHUB_SHA': 'a' * 40, 'GITHUB_RUN_NUMBER': '2000'}
            with patch.dict(os.environ, env), patch('sys.argv', ['stage', 'stage', str(stage)]):
                macos.main()
            archive.unlink()
            dmg.unlink()
            with patch.dict(os.environ, env), patch('sys.argv', ['publish', 'publish', str(stage)]), \
                 patch.object(macos, 'publish') as publish:
                macos.main()
                args = publish.call_args.args[0]
                self.assertEqual(Path(args.archive).read_bytes(), b'original signed archive')
                self.assertEqual(Path(args.dmg).read_bytes(), b'original signed disk image')
                self.assertEqual((args.build, args.source, args.signature), (7000, 'a' * 40, 'signature'))
                for key, value in [('SOURCE_SHA', 'c' * 40), ('BUILD', '7001'), ('archive', '../escape'),
                                   ('dmg', '../escape')]:
                    metadata = json.loads((stage / 'release.json').read_text())
                    original = metadata.copy()
                    metadata[key] = value
                    (stage / 'release.json').write_text(json.dumps(metadata))
                    publish.reset_mock()
                    with self.assertRaises(ValueError):
                        macos.main()
                    publish.assert_not_called()
                    (stage / 'release.json').write_text(json.dumps(original))


if __name__ == '__main__':
    unittest.main()
