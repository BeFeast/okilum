"""Mac-only input routing, provenance and cross-platform write isolation."""
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import catalog
import publish as p
from test_publish import Store, fixture, SOURCE


def prepared():
    store = Store()
    release = fixture(store)
    mac = release['platforms']['macos']['assets'][0]
    tree = p.ET.fromstring(store.data['okilum/appcast.xml'])
    item = tree.find('./channel/item')
    p.ET.SubElement(item, 'enclosure', {
        'url': 'https://updates.befeast.com/' + mac['key'],
        'length': str(mac['size']), p.appcast.s('edSignature'): 'signed-mac',
    })
    p.ET.SubElement(item, 'description').text = 'Existing release notes'
    store.data['okilum/appcast.xml'] = p.ET.tostring(tree)
    # There need not be any completed Linux/Windows artifact for this source.
    for platform in ('linux', 'windows'):
        del store.data[f'{catalog.PREFIX}/{SOURCE}/{platform}.json']
        store.data[f'okilum/{platform}/stable/untouched'] = b'previous feed'
    store.writes.clear()
    return store


class MacOnlyTests(unittest.TestCase):
    def setUp(self):
        for target, kwargs in [('publish.Forgejo', {}), ('publish.release_notes.merged_items', {'return_value': []})]:
            stub = patch(target, **kwargs); mock = stub.start(); self.addCleanup(stub.stop)
            if target == 'publish.Forgejo':
                mock.return_value.release.return_value = None

    def test_only_mac_feeds_and_canonical_notes_no_other_platform_dependency(self):
        store = prepared()
        before = dict(store.data)
        with patch.object(p, 'mirror_tag') as tag, patch.object(p, 'github_release') as github, \
             patch.object(p.arch, 'execute') as arch, \
             patch.object(p.windows, 'promote') as windows:
            p.promote_mac_only(store, 700)
        for mock in (tag, github, arch, windows):
            mock.assert_not_called()
        allowed = {'okilum/appcast.xml', 'okilum/macos/latest.zip', 'okilum/macos/stable/Okilum.dmg',
                   p.release_notes.key(SOURCE, 'macos', 'stable'), f'{catalog.PREFIX}/macos-promoting.json', f'{catalog.PREFIX}/macos-stable.json'}
        self.assertEqual(set(store.writes), allowed)
        for key, value in before.items():
            if key not in allowed:
                self.assertEqual(store.data[key], value, key)
        item = p.ET.fromstring(store.data['okilum/appcast.xml']).find('./channel/item')
        self.assertEqual(item.findtext(p.appcast.s('channel')), 'stable')
        self.assertIn(p.release_notes.MAINTENANCE, item.findtext('description'))
        self.assertEqual(item.find('enclosure').get(p.appcast.s('edSignature')), 'signed-mac')

    def test_build_whose_forgejo_release_was_pruned_is_still_promoted(self):
        store = prepared()
        forgejo = p.Forgejo()
        forgejo.release.return_value = None  # `macos-stable-700` pruned after a later publication
        with patch('sys.stderr') as stderr:
            p.promote_mac_only(store, 700, forgejo=forgejo)
        forgejo.release.assert_called_with('macos-stable-700')
        forgejo.call.assert_not_called()
        self.assertIn('absent', ''.join(c.args[0] for c in stderr.write.call_args_list))
        self.assertEqual(json.loads(store.data[f'{catalog.PREFIX}/macos-stable.json'])['build'], 700)
        item = p.ET.fromstring(store.data['okilum/appcast.xml']).find('./channel/item')
        self.assertEqual(item.findtext(p.appcast.s('channel')), 'stable')

    def test_preflight_validates_the_exact_appcast_snapshot_written(self):
        store = prepared()
        original_call = store.call
        reads = []

        def call(method, key):
            if key == 'okilum/appcast.xml':
                reads.append(key)
                if len(reads) > 1:
                    raise AssertionError('preflight re-fetched a different appcast snapshot')
            return original_call(method, key)

        store.call = call
        p.promote_mac_only(store, 700)
        self.assertEqual(len(reads), 1)
        item = p.ET.fromstring(store.data['okilum/appcast.xml']).find('./channel/item')
        self.assertEqual(item.findtext(p.appcast.s('channel')), 'stable')

    def test_corrupt_payload_or_wrong_provenance_fails_before_writes(self):
        for defect in ('checksum', 'source', 'signature', 'rollback'):
            with self.subTest(defect=defect):
                store = prepared()
                if defect == 'checksum':
                    store.data['archive/Okilum-0.1.700.dmg'] += b'corrupt'
                elif defect == 'source':
                    key = f'{catalog.PREFIX}/{SOURCE}/macos.json'
                    value = json.loads(store.data[key]); value['source'] = 'b' * 40
                    store.data[key] = catalog.encode(value)
                else:
                    tree = p.ET.fromstring(store.data['okilum/appcast.xml'])
                    if defect == 'signature':
                        tree.find('./channel/item/enclosure').attrib.pop(p.appcast.s('edSignature'))
                    else:
                        item = p.ET.SubElement(tree.find('channel'), 'item')
                        p.ET.SubElement(item, p.appcast.s('version')).text = '701'
                        p.ET.SubElement(item, p.appcast.s('channel')).text = 'stable'
                    store.data['okilum/appcast.xml'] = p.ET.tostring(tree)
                with self.assertRaises(ValueError):
                    p.promote_mac_only(store, 700)
                self.assertEqual(store.writes, [])

    def test_interrupted_promotion_needs_explicit_newer_supersede(self):
        for scope in ('', 'macos-'):
            store = prepared()
            store.data[f'{catalog.PREFIX}/{scope}promoting.json'] = catalog.encode({'build': 699})
            with self.assertRaisesRegex(ValueError, 'interrupted'):
                p.promote_mac_only(store, 700)
            self.assertEqual(store.writes, [])
            p.promote_mac_only(store, 700, supersede_pending=True)
            self.assertIn(f'{catalog.PREFIX}/macos-stable.json', store.writes)

    def test_input_routes_before_legacy_dispatch_and_rejects_ambiguous_modes(self):
        text = (Path(__file__).resolve().parents[2] / '.forgejo/workflows/releases.yml').read_text()
        self.assertIn('MAC_ONLY: ${{ inputs.mac_only }}', text)
        script = '\n'.join(line[10:] for line in text.split('- name: Publish selected release', 1)[1].split('        run: |\n', 1)[1].split('      - name:', 1)[0].splitlines())
        with tempfile.TemporaryDirectory() as directory:
            stub = Path(directory) / 'python'
            stub.write_text('#!/bin/sh\nprintf "%s\\n" "$@"\n'); stub.chmod(0o755)
            env = {**os.environ, 'PATH': directory + os.pathsep + os.environ['PATH'],
                   'MAC_ONLY': 'true', 'PROMOTE_BUILD': '700', 'PROMOTE_SOURCE': '',
                   'LINUX_ONLY': 'false', 'LINUX_ROLLBACK': 'false', 'WINDOWS_ONLY': 'false',
                   'SKIP_WINDOWS': 'false', 'SUPERSEDE_PENDING': 'true'}
            result = subprocess.run(['bash', '-c', script], env=env, capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(result.stdout.splitlines(), ['scripts/releases/publish.py', '--build', '700',
                                                         '--mac-only', '--supersede-pending'])
            for key, value in [('PROMOTE_BUILD', ''), ('PROMOTE_SOURCE', SOURCE), ('LINUX_ONLY', 'true'),
                               ('LINUX_ROLLBACK', 'true'), ('WINDOWS_ONLY', 'true'), ('SKIP_WINDOWS', 'true')]:
                result = subprocess.run(['bash', '-c', script], env={**env, key: value}, capture_output=True)
                self.assertNotEqual(result.returncode, 0, key)
                self.assertEqual(result.stdout, b'', key)
