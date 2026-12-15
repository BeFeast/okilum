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
    def __init__(self, objects=None):
        self.objects = dict(objects or {})
        self.writes = []

    def call(self, method, key):
        assert method == 'GET'
        return self.objects.get(key)

    def put(self, key, data, content_type, cache=None):
        self.writes.append((key, cache))
        self.objects[key] = data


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
        return {'id': 9, 'run_number': BUILD, 'run_attempt': 1, 'path': m.WORKFLOW,
                'head_branch': 'main', 'head_sha': SOURCE, 'event': 'push',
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

    def test_stages_exact_main_push_artifacts_into_publishable_layout(self):
        blobs, records = self.artifacts(self.payloads())
        decoy = self.run_record(id=10, head_branch='agent-checks-fast/x', run_number=BUILD + 1)
        api = self.api([decoy, self.run_record()], records)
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


if __name__ == '__main__':
    unittest.main()
