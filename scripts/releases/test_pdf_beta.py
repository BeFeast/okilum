"""Unsigned okilum-pdf beta: exact main producer, manifest, checksums and downgrade guard."""
from hashlib import sha256
import importlib.util
import io
import json
from pathlib import Path
import tempfile
import unittest
import zipfile

spec = importlib.util.spec_from_file_location(
    'pdf_release', Path(__file__).resolve().parents[1] / 'pdf-app' / 'pdf-release.py')
m = importlib.util.module_from_spec(spec)
spec.loader.exec_module(m)

SOURCE = 'a' * 40
OTHER = 'b' * 40
BUILD = 57
STABLE_KEYS = (m.MANIFEST, m.APPCAST, f'{m.WINDOWS_PREFIX}/{m.WIN_FEED}')


def env(source=SOURCE, ref='refs/heads/main', event='push'):
    return {'GITHUB_REF': ref, 'GITHUB_EVENT_NAME': event, 'GITHUB_SHA': source}


def staged(root, build=BUILD):
    files = {
        f'appimage/{m.APPIMAGE}': b'appimage',
        f'arch/okilum-pdf-0.0.{build}-1-x86_64.pkg.tar.zst': b'arch',
        f'macos-unsigned/{m.MAC_ZIP}': b'PK mac',
        f'windows-unsigned/{m.WIN_SETUP}': b'MZ setup',
    }
    for name, data in files.items():
        (root / name).parent.mkdir(parents=True, exist_ok=True)
        (root / name).write_bytes(data)
    (root / 'build.txt').write_text(f'{build}\n')
    return files


class Store:
    """Fake R2 with real conditional semantics; `race` runs once before the first write of a key."""

    def __init__(self, objects=None, race=None):
        self.objects = dict(objects or {})
        self.versions = {key: 1 for key in self.objects}
        self.writes = []
        self.race = dict(race or {})

    def _interfere(self, key):
        hook = self.race.pop(key, None)
        if hook:
            hook(self)

    def _store(self, key, data, cache):
        self.writes.append((key, cache))
        self.objects[key] = data
        self.versions[key] = self.versions.get(key, 0) + 1

    def etag(self, key):
        return f'"{key}#{self.versions[key]}"' if key in self.objects else None

    def call(self, method, key, data=b'', content_type=None, cache=None, *, create_only=False):
        if method == 'GET':
            return self.objects.get(key)
        assert method == 'PUT'
        self._interfere(key)
        if create_only and key in self.objects:
            return None
        self._store(key, data, cache)
        return b''

    def put(self, key, data, content_type, cache=None):
        self._interfere(key)
        self._store(key, data, cache)

    def read(self, key):
        return self.objects.get(key), self.etag(key)

    def replace(self, key, data, content_type, cache, etag):
        self._interfere(key)
        if self.etag(key) != etag:
            return False
        self._store(key, data, cache)
        return True

    def other_writer(self, key, data):
        """A concurrent publisher's write, outside this run's write log."""
        self.objects[key] = data
        self.versions[key] = self.versions.get(key, 0) + 1


def manifest(build, source):
    return json.dumps({'channel': 'beta', 'version': f'0.0.{build}', 'build': build,
                       'source': source, 'assets': []}).encode()


class BetaRelease(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)

    def tearDown(self):
        self.tmp.cleanup()

    def test_manifest_and_checksums_match_bytes(self):
        files = staged(self.root)
        release = m.beta_release(self.root, SOURCE)
        record = release['manifest']
        self.assertEqual((record['channel'], record['version'], record['build'], record['source']),
                         ('beta', f'0.0.{BUILD}', BUILD, SOURCE))
        self.assertFalse(record['signed'])
        by_name = {Path(name).name: data for name, data in files.items()}
        self.assertEqual(sorted(a['name'] for a in record['assets']), sorted(by_name))
        prefix = f'{m.PUBLIC}/{m.BETA_PREFIX}/builds/{BUILD}/'
        for asset in record['assets']:
            data = by_name[asset['name']]
            self.assertEqual(asset['sha256'], sha256(data).hexdigest())
            self.assertEqual(asset['size'], len(data))
            self.assertEqual(asset['url'], prefix + asset['name'])
        sums = release['sha256sums'].decode().splitlines()
        self.assertEqual(sorted(sums), sorted(f'{sha256(d).hexdigest()}  {n}' for n, d in by_name.items()))
        self.assertEqual(record['sha256sums'], prefix + 'SHA256SUMS')
        self.assertEqual(record['notes'], prefix + 'NOTES.md')
        notes = release['notes'].decode()
        self.assertIn('unsigned', notes.lower())
        self.assertIn(SOURCE, notes)
        for name, data in by_name.items():
            self.assertIn(f'`{name}`', notes)
            self.assertIn(sha256(data).hexdigest(), notes)

    def test_missing_or_wrong_assets_fail_closed(self):
        for broken in (f'appimage/{m.APPIMAGE}', f'macos-unsigned/{m.MAC_ZIP}',
                       f'windows-unsigned/{m.WIN_SETUP}', f'arch/okilum-pdf-0.0.{BUILD}-1-x86_64.pkg.tar.zst'):
            with self.subTest(missing=broken), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                staged(root)
                (root / broken).unlink()
                with self.assertRaises((ValueError, FileNotFoundError)):
                    m.beta_release(root, SOURCE)
        staged(self.root)
        (self.root / 'windows-unsigned' / m.WIN_SETUP).write_bytes(b'not a PE')
        with self.assertRaisesRegex(ValueError, 'Windows installer'):
            m.beta_release(self.root, SOURCE)
        staged(self.root)
        (self.root / 'build.txt').write_text('0\n')
        with self.assertRaisesRegex(ValueError, 'build'):
            m.beta_release(self.root, SOURCE)

    def test_public_origin_matches_updater(self):
        import sys
        sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'updater'))
        import release
        self.assertEqual(m.PUBLIC, release.PUBLIC)

    def test_downgrade_guard(self):
        self.assertEqual(m.beta_decision(None, SOURCE, BUILD), 'publish')
        self.assertEqual(m.beta_decision({'build': BUILD - 1, 'source': OTHER}, SOURCE, BUILD), 'publish')
        self.assertEqual(m.beta_decision({'build': BUILD, 'source': SOURCE}, SOURCE, BUILD), 'done')
        with self.assertRaisesRegex(ValueError, 'roll back'):
            m.beta_decision({'build': BUILD + 1, 'source': OTHER}, SOURCE, BUILD)
        with self.assertRaisesRegex(ValueError, 'roll back'):
            m.beta_decision({'build': BUILD + 1, 'source': SOURCE}, SOURCE, BUILD)
        with self.assertRaisesRegex(ValueError, 'different source'):
            m.beta_decision({'build': BUILD, 'source': OTHER}, SOURCE, BUILD)


class PublishBeta(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.files = staged(self.root)

    def tearDown(self):
        self.tmp.cleanup()

    def test_publishes_immutable_build_then_manifest_last(self):
        store = Store()
        m.publish_beta(SOURCE, self.root, store, env())
        keys = [key for key, _ in store.writes]
        self.assertEqual(keys[-1], m.BETA_MANIFEST)
        prefix = f'{m.BETA_PREFIX}/builds/{BUILD}/'
        self.assertEqual(sorted(keys[:-1]), sorted(
            [prefix + Path(n).name for n in self.files] + [prefix + 'SHA256SUMS', prefix + 'NOTES.md']))
        caches = dict(store.writes)
        self.assertEqual(caches[m.BETA_MANIFEST], 'no-cache')
        self.assertTrue(all('immutable' in caches[k] for k in keys[:-1]))
        for name, data in self.files.items():
            self.assertEqual(store.objects[prefix + Path(name).name], data)
        record = json.loads(store.objects[m.BETA_MANIFEST])
        self.assertEqual((record['build'], record['source']), (BUILD, SOURCE))
        self.assertFalse(set(STABLE_KEYS) & set(keys))
        self.assertTrue(all(k.startswith(m.BETA_PREFIX + '/') for k in keys))

    def test_replay_of_same_build_is_noop(self):
        store = Store()
        m.publish_beta(SOURCE, self.root, store, env())
        store.writes.clear()
        m.publish_beta(SOURCE, self.root, store, env())
        self.assertEqual(store.writes, [])

    def test_resumed_publish_reuses_identical_objects_and_rejects_other_bytes(self):
        prefix = f'{m.BETA_PREFIX}/builds/{BUILD}/'
        store = Store({prefix + m.APPIMAGE: b'appimage'})
        m.publish_beta(SOURCE, self.root, store, env())
        self.assertNotIn(prefix + m.APPIMAGE, [key for key, _ in store.writes])
        store = Store({prefix + m.APPIMAGE: b'other bytes'})
        with self.assertRaisesRegex(ValueError, 'different bytes'):
            m.publish_beta(SOURCE, self.root, store, env())
        self.assertNotIn(m.BETA_MANIFEST, store.objects)

    def test_older_build_never_replaces_live_beta(self):
        live = manifest(BUILD + 3, OTHER)
        store = Store({m.BETA_MANIFEST: live})
        with self.assertRaisesRegex(ValueError, 'roll back'):
            m.publish_beta(SOURCE, self.root, store, env())
        self.assertEqual(store.writes, [])
        self.assertEqual(store.objects[m.BETA_MANIFEST], live)

    def test_newer_build_replaces_live_beta(self):
        store = Store({m.BETA_MANIFEST: manifest(BUILD - 1, OTHER)})
        m.publish_beta(SOURCE, self.root, store, env())
        self.assertEqual(json.loads(store.objects[m.BETA_MANIFEST])['build'], BUILD)

    def test_concurrent_newer_manifest_is_never_rolled_back(self):
        # Another publisher moves beta.json to a newer build after this run read it.
        newer = manifest(BUILD + 1, OTHER)
        store = Store({m.BETA_MANIFEST: manifest(BUILD - 1, OTHER)},
                      race={m.BETA_MANIFEST: lambda s: s.other_writer(m.BETA_MANIFEST, newer)})
        with self.assertRaisesRegex(ValueError, 'roll back'):
            m.publish_beta(SOURCE, self.root, store, env())
        self.assertEqual(store.objects[m.BETA_MANIFEST], newer)

    def test_concurrent_first_manifest_is_never_overwritten_by_older(self):
        newer = manifest(BUILD + 2, OTHER)
        store = Store(race={m.BETA_MANIFEST: lambda s: s.other_writer(m.BETA_MANIFEST, newer)})
        with self.assertRaisesRegex(ValueError, 'roll back'):
            m.publish_beta(SOURCE, self.root, store, env())
        self.assertEqual(store.objects[m.BETA_MANIFEST], newer)

    def test_concurrent_same_build_other_source_is_refused(self):
        rival = manifest(BUILD, OTHER)
        store = Store(race={m.BETA_MANIFEST: lambda s: s.other_writer(m.BETA_MANIFEST, rival)})
        with self.assertRaisesRegex(ValueError, 'different source'):
            m.publish_beta(SOURCE, self.root, store, env())
        self.assertEqual(store.objects[m.BETA_MANIFEST], rival)

    def test_concurrent_older_manifest_is_retried_and_replaced(self):
        store = Store({m.BETA_MANIFEST: manifest(BUILD - 2, OTHER)},
                      race={m.BETA_MANIFEST: lambda s: s.other_writer(
                          m.BETA_MANIFEST, manifest(BUILD - 1, OTHER))})
        m.publish_beta(SOURCE, self.root, store, env())
        self.assertEqual(json.loads(store.objects[m.BETA_MANIFEST])['build'], BUILD)

    def test_concurrent_identical_publish_is_done(self):
        store = Store()
        m.publish_beta(SOURCE, self.root, store, env())
        same = store.objects[m.BETA_MANIFEST]
        replay = Store({k: v for k, v in store.objects.items() if k != m.BETA_MANIFEST},
                       race={m.BETA_MANIFEST: lambda s: s.other_writer(m.BETA_MANIFEST, same)})
        m.publish_beta(SOURCE, self.root, replay, env())
        self.assertEqual(replay.objects[m.BETA_MANIFEST], same)

    def test_concurrent_create_of_build_file_keeps_first_bytes(self):
        # A rival creates the object between this run's existence check and its write.
        key = f'{m.BETA_PREFIX}/builds/{BUILD}/{m.APPIMAGE}'
        store = Store(race={key: lambda s: s.other_writer(key, b'rival bytes')})
        with self.assertRaisesRegex(ValueError, 'different bytes'):
            m.publish_beta(SOURCE, self.root, store, env())
        self.assertEqual(store.objects[key], b'rival bytes')
        self.assertNotIn(m.BETA_MANIFEST, store.objects)

    def test_concurrent_create_of_identical_build_file_is_accepted(self):
        key = f'{m.BETA_PREFIX}/builds/{BUILD}/{m.APPIMAGE}'
        store = Store(race={key: lambda s: s.other_writer(key, b'appimage')})
        m.publish_beta(SOURCE, self.root, store, env())
        self.assertNotIn(key, [k for k, _ in store.writes])
        self.assertEqual(json.loads(store.objects[m.BETA_MANIFEST])['build'], BUILD)

    def test_requires_exact_main_push(self):
        for bad in (env(ref='refs/heads/feature'), env(ref='refs/tags/okilum-pdf-v1.0.0'),
                    env(event='workflow_dispatch'), env(source=OTHER)):
            with self.subTest(env=bad):
                store = Store()
                with self.assertRaisesRegex(ValueError, 'main push'):
                    m.publish_beta(SOURCE, self.root, store, bad)
                self.assertEqual(store.writes, [])
        with self.assertRaisesRegex(ValueError, 'main push'):
            m.publish_beta('main', self.root, Store(), env(source='main'))


def artifact_zip(name, data):
    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, 'w') as archive:
        archive.writestr(name, data)
    return buffer.getvalue()


class StageBeta(unittest.TestCase):
    def run_record(self, **overrides):
        return {'id': 9, 'run_number': BUILD, 'run_attempt': 1, 'path': m.BETA_WORKFLOW,
                'head_branch': 'okilum-pdf-beta/' + SOURCE, 'head_sha': SOURCE, 'event': 'push',
                'status': 'completed', 'conclusion': 'success'} | overrides

    def api(self, runs, artifacts):
        class Api:
            token = 'token'
            calls = []

            def request(self, path):
                self.calls.append(path)
                if path.startswith('actions/runs?'):
                    return {'workflow_runs': runs}
                return {'artifacts': artifacts}
        return Api()

    def artifacts(self, payloads):
        blobs, records = {}, []
        for index, (kind, (name, data)) in enumerate(payloads.items()):
            blob = artifact_zip(name, data)
            blobs[index] = blob
            records.append({'id': index, 'name': f'okilum-pdf-{kind}-{SOURCE}', 'expired': False,
                            'digest': 'sha256:' + sha256(blob).hexdigest()})
        return blobs, records

    def payloads(self):
        return {'appimage': (m.APPIMAGE, b'appimage'),
                'arch': (f'okilum-pdf-0.0.{BUILD}-1-x86_64.pkg.tar.zst', b'arch'),
                'macos-unsigned': (m.MAC_ZIP, b'PK mac'),
                'windows-unsigned': (m.WIN_SETUP, b'MZ setup')}

    def test_stages_exact_source_producer_into_publishable_layout(self):
        blobs, records = self.artifacts(self.payloads())
        # Only the beta caller run on the source's own write-once ref is the producer: a
        # packaging run of okilum-pdf.yml, a main push, or another source's ref are not.
        decoys = [self.run_record(id=10, path=m.WORKFLOW, head_branch='agent-checks-fast/x'),
                  self.run_record(id=11, path=m.WORKFLOW, head_branch='main'),
                  self.run_record(id=12, head_branch='main'),
                  self.run_record(id=13, head_branch='okilum-pdf-beta/' + OTHER)]
        api = self.api([*decoys, self.run_record()], records)
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            m.stage_beta(SOURCE, root, 0, api=api, fetch=lambda token, ident: blobs[ident])
            self.assertEqual((root / 'build.txt').read_text(), f'{BUILD}\n')
            self.assertIn('actions/runs/9/artifacts?per_page=100', api.calls)
            release = m.beta_release(root, SOURCE)
            self.assertEqual(release['manifest']['build'], BUILD)

    def test_refuses_failed_retried_ambiguous_or_tampered_producers(self):
        blobs, records = self.artifacts(self.payloads())
        fetch = lambda token, ident: blobs[ident]  # noqa: E731
        cases = {
            'did not pass': [self.run_record(conclusion='failure')],
            'original attempt': [self.run_record(run_attempt=2)],
            'Ambiguous': [self.run_record(), self.run_record(id=11)],
            'did not finish': [self.run_record(status='in_progress')],
        }
        for message, runs in cases.items():
            with self.subTest(message), tempfile.TemporaryDirectory() as tmp:
                with self.assertRaisesRegex((ValueError, TimeoutError), message):
                    m.stage_beta(SOURCE, Path(tmp), 0, api=self.api(runs, records), fetch=fetch)
        tampered = [dict(r, digest='sha256:' + '0' * 64) if r['name'].endswith(SOURCE) and 'arch' in r['name']
                    else r for r in records]
        with tempfile.TemporaryDirectory() as tmp, self.assertRaisesRegex(ValueError, 'digest mismatch'):
            m.stage_beta(SOURCE, Path(tmp), 0, api=self.api([self.run_record()], tampered), fetch=fetch)
        with tempfile.TemporaryDirectory() as tmp, self.assertRaisesRegex(ValueError, 'Missing'):
            m.stage_beta(SOURCE, Path(tmp), 0, api=self.api([self.run_record()], records[:-1]), fetch=fetch)
        with self.assertRaisesRegex(ValueError, 'SHA'):
            m.stage_beta('main', Path(self.id()), 0, api=self.api([], []), fetch=fetch)


class DispatchBeta(unittest.TestCase):
    def client(self, refs):
        class Api:
            token = 'token'

            def __init__(self):
                self.calls = []

            def request(self, path, method='GET', body=None):
                self.calls.append((path, method, body))
                return refs if path.startswith('git/matching-refs/') else {}
        return Api()

    def test_creates_write_once_ref_after_mirror_has_source(self):
        api, mirrored = self.client([]), []
        m.dispatch_beta(SOURCE, api, mirror=lambda client, source: mirrored.append((client, source)))
        self.assertEqual(mirrored, [(api, SOURCE)])
        self.assertEqual(api.calls[0], ('git/matching-refs/heads/okilum-pdf-beta/' + SOURCE, 'GET', None))
        self.assertEqual(api.calls[-1], ('git/refs', 'POST',
                                         {'ref': 'refs/heads/okilum-pdf-beta/' + SOURCE, 'sha': SOURCE}))

    def test_prefix_matches_of_other_refs_are_ignored(self):
        api = self.client([{'ref': 'refs/heads/okilum-pdf-beta/' + SOURCE + '-old', 'object': {'sha': OTHER}}])
        m.dispatch_beta(SOURCE, api, mirror=lambda client, source: None)
        self.assertEqual(api.calls[-1][1], 'POST')

    def test_existing_ref_is_reused_never_moved(self):
        ref = {'ref': 'refs/heads/okilum-pdf-beta/' + SOURCE, 'object': {'sha': SOURCE}}
        api = self.client([ref])
        m.dispatch_beta(SOURCE, api, mirror=lambda client, source: self.fail('no mirror wait'))
        self.assertEqual([c[1] for c in api.calls], ['GET'])
        moved = self.client([dict(ref, object={'sha': OTHER})])
        with self.assertRaisesRegex(ValueError, 'changed'):
            m.dispatch_beta(SOURCE, moved, mirror=lambda client, source: None)
        self.assertEqual([c[1] for c in moved.calls], ['GET'])

    def test_invalid_source_never_reaches_github(self):
        for source in ('main', 'A' * 40, 'a' * 39, '../' + 'a' * 37):
            with self.subTest(source), self.assertRaisesRegex(ValueError, 'SHA'):
                m.dispatch_beta(source, self.client([]), mirror=lambda client, s: None)

    def test_ref_name_is_the_one_the_producer_runs_on(self):
        workflow = Path(__file__).resolve().parents[2] / m.BETA_WORKFLOW
        self.assertIn(f"branches: ['{m.BETA_BRANCH}**']", workflow.read_text())


class ConditionalR2Wire(unittest.TestCase):
    """The real client sends If-Match/If-None-Match and maps 412 to a lost race."""

    def setUp(self):
        from unittest.mock import patch
        env = {'R2_ENDPOINT': 'https://r2.invalid', 'R2_ACCESS_KEY_ID': 'k', 'R2_SECRET_ACCESS_KEY': 's'}
        self.patch_env = patch.dict('os.environ', env)
        self.patch_env.start()
        self.store = m.conditional_store()
        self.sent = []

    def tearDown(self):
        self.patch_env.stop()

    def opener(self, status=200, etag='"e1"', body=b'{}'):
        import urllib.error
        sent = self.sent

        class Response:
            def __init__(self):
                self.status, self.headers = status, {'ETag': etag}

            def read(self):
                return body

            def __enter__(self):
                return self

            def __exit__(self, *exc):
                return False

        def urlopen(request, timeout):
            sent.append(request)
            if status >= 400:
                raise urllib.error.HTTPError(request.full_url, status, 'x', {}, io.BytesIO(b''))
            return Response()
        return urlopen

    def test_read_returns_etag_and_missing(self):
        from unittest.mock import patch
        with patch('urllib.request.urlopen', self.opener()):
            self.assertEqual(self.store.read(m.BETA_MANIFEST), (b'{}', '"e1"'))
        with patch('urllib.request.urlopen', self.opener(status=404)):
            self.assertEqual(self.store.read(m.BETA_MANIFEST), (None, None))

    def test_replace_is_conditional_and_signed(self):
        from unittest.mock import patch
        with patch('urllib.request.urlopen', self.opener()):
            self.assertTrue(self.store.replace(m.BETA_MANIFEST, b'x', 'application/json', 'no-cache', '"e1"'))
        headers = {k.lower(): v for k, v in self.sent[-1].header_items()}
        self.assertEqual(headers['if-match'], '"e1"')
        self.assertIn('if-match', headers['authorization'])
        self.assertNotIn('if-none-match', headers)
        with patch('urllib.request.urlopen', self.opener(status=412)):
            self.assertFalse(self.store.replace(m.BETA_MANIFEST, b'x', 'application/json', 'no-cache', None))
        headers = {k.lower(): v for k, v in self.sent[-1].header_items()}
        self.assertEqual(headers['if-none-match'], '*')
        self.assertNotIn('if-match', headers)

    def test_other_errors_fail(self):
        from unittest.mock import patch
        with patch('urllib.request.urlopen', self.opener(status=500)), self.assertRaises(RuntimeError):
            self.store.read(m.BETA_MANIFEST)


if __name__ == '__main__':
    unittest.main()
