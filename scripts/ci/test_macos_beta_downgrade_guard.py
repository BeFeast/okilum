"""Fail-closed publisher ancestry guard against macOS beta downgrades (#3769)."""
import contextlib
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import Mock, patch
import zipfile

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / 'scripts' / 'releases'))
import publication  # noqa: E402

SPARKLE_NS = 'http://www.andymatuschak.org/xml-namespaces/sparkle'
OKILUM_NS = 'https://git.oklabs.uk/BeFeast/okilum/update-metadata'


def appcast_xml(*items):
    """Build a minimal Sparkle appcast with (build, channel, source) tuples."""
    entries = []
    for build, channel, source in items:
        source_tag = f'<okilum:source>{source}</okilum:source>' if source is not None else ''
        entries.append(
            f'<item>'
            f'<sparkle:version>{build}</sparkle:version>'
            f'<sparkle:channel>{channel}</sparkle:channel>'
            f'{source_tag}'
            f'</item>'
        )
    return (
        f'<?xml version="1.0" encoding="utf-8"?>'
        f'<rss xmlns:sparkle="{SPARKLE_NS}" xmlns:okilum="{OKILUM_NS}" version="2.0">'
        f'<channel><title>Okilum updates</title>{"".join(entries)}</channel>'
        f'</rss>'
    ).encode('utf-8')


def macos_artifact_zip(source, build):
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, 'w') as archive:
        archive.writestr(
            'release.json',
            json.dumps({
                'BUILD': str(build),
                'DISPLAY_VERSION': f'0.1.{build}',
                'SOURCE_SHA': source,
                'SOURCE_TREE': 'b' * 40,
                'SIGNATURE': 'sig',
                'archive': 'okilum.zip',
                'dmg': 'Okilum.dmg',
            }),
        )
    return buf.getvalue()


@contextlib.contextmanager
def temp_git_history():
    """Create a real git repository with base -> older -> newer and a diverged branch."""
    with tempfile.TemporaryDirectory(prefix='okilum-3769-git-') as tmp:
        repo = Path(tmp)
        env = {
            **os.environ,
            'GIT_AUTHOR_NAME': 'Test',
            'GIT_AUTHOR_EMAIL': 'test@example.invalid',
            'GIT_COMMITTER_NAME': 'Test',
            'GIT_COMMITTER_EMAIL': 'test@example.invalid',
        }

        def git(*args):
            return subprocess.run(
                ['git', *args], cwd=repo, env=env, check=True, capture_output=True, text=True
            ).stdout.strip()

        git('init', '-b', 'main')
        (repo / 'note.txt').write_text('base\n')
        git('add', 'note.txt')
        git('commit', '-m', 'base')
        base = git('rev-parse', 'HEAD')

        (repo / 'note.txt').write_text('older\n')
        git('commit', '-am', 'older')
        older = git('rev-parse', 'HEAD')

        (repo / 'note.txt').write_text('newer\n')
        git('commit', '-am', 'newer')
        newer = git('rev-parse', 'HEAD')

        git('checkout', '-q', '-b', 'side', base)
        (repo / 'side.txt').write_text('diverged\n')
        git('add', 'side.txt')
        git('commit', '-m', 'diverged')
        diverged = git('rev-parse', 'HEAD')

        git('checkout', '-q', 'main')
        prev_cwd = os.getcwd()
        os.chdir(repo)
        try:
            yield {
                'repo': repo,
                'base': base,
                'older': older,
                'newer': newer,
                'diverged': diverged,
                'missing': 'e' * 40,
            }
        finally:
            os.chdir(prev_cwd)


class MacOSBetaDowngradeGuardTests(unittest.TestCase):
    def _run_publish(self, *, appcast, source, run_number, main_head,
                     previous_source=None, previous_build=45661, trigger_event='push'):
        build = 5000 + run_number
        run = {
            'workflow_id': 'macos-release.yml',
            'prettyref': 'main',
            'is_fork_pull_request': False,
            'trigger_event': trigger_event,
            'status': 'success',
            'commit_sha': source,
            'index_in_repo': run_number,
        }
        artifact_bytes = macos_artifact_zip(source, build)
        api = Mock()

        def api_call(method, path, raw=False):
            if path == '/actions/runs/12':
                return run
            if path == '/branches/main':
                return {'commit': {'id': main_head}}
            if path == '/actions/runs/12/artifacts':
                return [{'id': 7, 'name': 'macos-publication', 'expired': False, 'run_id': 12}]
            if path == '/actions/artifacts/7/zip':
                return artifact_bytes
            raise AssertionError(f'Unexpected Forgejo API call: {method} {path}')

        api.call.side_effect = api_call
        store = Mock()

        def store_call(method, key, *args, **kwargs):
            if method == 'GET' and key == 'okilum/appcast.xml':
                return appcast
            return None

        store.call.side_effect = store_call
        real_run = subprocess.run
        publish_calls = []

        def intercept_run(cmd, *args, **kwargs):
            if cmd and cmd[0] == sys.executable:
                publish_calls.append((cmd, kwargs))
                return subprocess.CompletedProcess(cmd, 0)
            return real_run(cmd, *args, **kwargs)

        notes_payload = {
            'build': build,
            'source': source,
            'platform': 'macos',
            'channel': 'beta',
            'previous_build': previous_build,
            'previous_source': previous_source,
            'items': [],
        }
        stdout = io.StringIO()
        with patch.object(publication, 'R2', return_value=store), \
                patch.object(publication.release_notes, 'prepare', return_value=notes_payload), \
                patch.object(publication.release_notes, 'record') as record_notes, \
                patch.object(publication.prepare, 'complete') as complete_promo, \
                patch.object(publication.subprocess, 'run', side_effect=intercept_run), \
                contextlib.redirect_stdout(stdout):
            publication.publish(api, 'macos', 12)
        return publish_calls, store, record_notes, complete_promo, stdout.getvalue()

    def test_older_commit_with_higher_build_number_is_skipped_cleanly(self):
        with temp_git_history() as hist:
            appcast = appcast_xml((45661, 'beta', hist['newer']))
            calls, store, record_notes, complete_promo, out = self._run_publish(
                appcast=appcast,
                source=hist['older'],
                run_number=40676,  # build 45676 > 45661
                main_head=hist['newer'],
            )
            self.assertEqual(calls, [])
            store.put.assert_not_called()
            record_notes.assert_not_called()
            complete_promo.assert_not_called()
            self.assertIn(hist['newer'][:8], out)
            self.assertIn(hist['older'][:8], out)
            self.assertIn('skipping older source', out)

    def test_older_commit_behind_promoted_stable_item_is_skipped_cleanly(self):
        with temp_git_history() as hist:
            # Newest item in appcast is promoted stable (newer); older beta is base.
            # Candidate is `older` (between base and newer) with a higher build number.
            appcast = appcast_xml(
                (45661, 'stable', hist['newer']),
                (45650, 'beta', hist['base']),
            )
            calls, store, record_notes, complete_promo, out = self._run_publish(
                appcast=appcast,
                source=hist['older'],
                run_number=40676,  # build 45676 > 45661
                main_head=hist['newer'],
            )
            self.assertEqual(calls, [])
            store.put.assert_not_called()
            record_notes.assert_not_called()
            complete_promo.assert_not_called()
            self.assertIn('skipping older source', out)

    def test_newer_descendant_commit_publishes_normally(self):
        with temp_git_history() as hist:
            appcast = appcast_xml((45661, 'beta', hist['older']))
            calls, _store, record_notes, complete_promo, _out = self._run_publish(
                appcast=appcast,
                source=hist['newer'],
                run_number=40676,  # build 45676 > 45661
                main_head=hist['newer'],
                previous_source=hist['older'],
                previous_build=45661,
            )
            self.assertEqual(len(calls), 1)
            cmd, kwargs = calls[0]
            self.assertIn('macos-artifact.py', str(cmd[1]))
            self.assertEqual(kwargs['env']['GITHUB_SHA'], hist['newer'])
            self.assertEqual(kwargs['env']['GITHUB_RUN_NUMBER'], '40676')
            record_notes.assert_called_once()
            complete_promo.assert_called_once()

    def test_resuming_same_build_and_source_still_proceeds(self):
        with temp_git_history() as hist:
            appcast = appcast_xml((45676, 'beta', hist['newer']))
            calls, _store, record_notes, complete_promo, _out = self._run_publish(
                appcast=appcast,
                source=hist['newer'],
                run_number=40676,  # exact same build 45676
                main_head=hist['newer'],
                previous_source=hist['older'],
                previous_build=45661,
            )
            self.assertEqual(len(calls), 1)
            record_notes.assert_called_once()
            complete_promo.assert_called_once()

    def test_diverged_non_ancestor_commit_fails_closed(self):
        with temp_git_history() as hist:
            appcast = appcast_xml((45661, 'beta', hist['newer']))
            with self.assertRaisesRegex(ValueError, 'diverged'):
                self._run_publish(
                    appcast=appcast,
                    source=hist['diverged'],
                    run_number=40676,
                    main_head=hist['newer'],
                )

    def test_missing_or_malformed_appcast_source_metadata_fails_closed(self):
        with temp_git_history() as hist:
            for bad_source in (None, '', 'not-a-sha'):
                with self.subTest(bad_source=bad_source):
                    appcast = appcast_xml((45661, 'beta', bad_source))
                    with self.assertRaisesRegex(ValueError, 'okilum:source'):
                        self._run_publish(
                            appcast=appcast,
                            source=hist['newer'],
                            run_number=40676,
                            main_head=hist['newer'],
                        )

    def test_missing_git_commit_object_fails_closed(self):
        with temp_git_history() as hist:
            appcast = appcast_xml((45661, 'beta', hist['missing']))
            with self.assertRaisesRegex(ValueError, 'Cannot verify git ancestry'):
                self._run_publish(
                    appcast=appcast,
                    source=hist['newer'],
                    run_number=40676,
                    main_head=hist['newer'],
                )


if __name__ == '__main__':
    unittest.main()
