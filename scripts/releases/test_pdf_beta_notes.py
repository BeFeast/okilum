"""The GitHub rolling Beta lists the newest unsigned okilum-pdf beta (#3914)."""
import json
import unittest
from unittest.mock import Mock, patch

import catalog
import publish as p
from test_publish import Store, fixture

PDF = 'okilum-pdf/beta/beta.json'
PDF_SOURCE = 'c' * 40
BASE = 'https://updates.befeast.com/okilum-pdf/beta/builds/3'


def pdf_manifest(**overrides):
    record = {
        'channel': 'beta', 'signed': False, 'version': '0.0.3', 'build': 3, 'source': PDF_SOURCE,
        'notes': f'{BASE}/NOTES.md', 'sha256sums': f'{BASE}/SHA256SUMS',
        'assets': [{'name': 'Okilum-PDF-x86_64.AppImage', 'url': f'{BASE}/Okilum-PDF-x86_64.AppImage',
                    'sha256': 'd' * 64, 'size': 18074104},
                   {'name': 'BeFeast.OkilumPdf-okilum-pdf-Setup.exe',
                    'url': f'{BASE}/BeFeast.OkilumPdf-okilum-pdf-Setup.exe', 'sha256': 'e' * 64, 'size': 21}],
    }
    record.update(overrides)
    return json.dumps(record).encode()


class PdfSection(unittest.TestCase):
    def test_section_lists_downloads_checksums_and_install_steps(self):
        store = Store()
        store.data[PDF] = pdf_manifest()
        section = p.pdf_beta_section(store)
        self.assertIn('## Okilum PDF (unsigned beta)', section)
        self.assertIn('0.0.3', section)
        self.assertIn(PDF_SOURCE, section)
        self.assertIn(f'[Okilum-PDF-x86_64.AppImage]({BASE}/Okilum-PDF-x86_64.AppImage)', section)
        self.assertIn('d' * 64, section)
        self.assertIn('18074104', section)
        self.assertIn(f'({BASE}/SHA256SUMS)', section)
        self.assertIn(f'({BASE}/NOTES.md)', section)
        self.assertIn('docs/pdf-tool.md#install-the-unsigned-beta', section)
        self.assertIn('unsigned', section.lower())

    def test_missing_or_unreadable_manifest_omits_section(self):
        self.assertEqual(p.pdf_beta_section(Store()), '')

        class Failing:
            def call(self, method, key):
                raise SystemExit(f'R2 GET {key}: 500')
        self.assertEqual(p.pdf_beta_section(Failing()), '')
        for raw in (b'not json', b'null', b'[]'):
            store = Store()
            store.data[PDF] = raw
            self.assertEqual(p.pdf_beta_section(store), '', raw)

    def test_untrusted_or_signed_manifests_are_not_rendered(self):
        bad = {
            'signed': {'signed': True},
            'channel': {'channel': 'stable'},
            'version': {'version': '0.1.3'},
            'source': {'source': 'main'},
            'url host': {'notes': 'https://evil.example/NOTES.md'},
            'build dir': {'sha256sums': 'https://updates.befeast.com/okilum-pdf/beta/builds/2/SHA256SUMS'},
            'markdown name': {'assets': [{'name': 'x](https://evil.example)', 'url': f'{BASE}/x',
                                          'sha256': 'd' * 64, 'size': 1}]},
            'url mismatch': {'assets': [{'name': 'a.zip', 'url': f'{BASE}/b.zip', 'sha256': 'd' * 64, 'size': 1}]},
            'digest': {'assets': [{'name': 'a.zip', 'url': f'{BASE}/a.zip', 'sha256': 'D' * 64, 'size': 1}]},
            'size': {'assets': [{'name': 'a.zip', 'url': f'{BASE}/a.zip', 'sha256': 'd' * 64, 'size': '1'}]},
            'no assets': {'assets': []},
        }
        for label, override in bad.items():
            with self.subTest(label):
                store = Store()
                store.data[PDF] = pdf_manifest(**override)
                self.assertEqual(p.pdf_beta_section(store), '')

    def test_beta_notes_append_pdf_section_only_when_present(self):
        release = fixture(Store())
        plain = p.beta_notes(release)
        self.assertNotIn('Okilum PDF', plain)
        self.assertEqual(p.beta_notes(release, ''), plain)
        self.assertTrue(p.beta_notes(release, '## Okilum PDF (unsigned beta)\n\nx').startswith(plain + '\n\n'))


class BetaRefresh(unittest.TestCase):
    def setUp(self):
        patcher = patch.object(p.release_notes, 'merged_items', return_value=[])
        patcher.start()
        self.addCleanup(patcher.stop)

    def test_new_beta_body_carries_pdf_section(self):
        store = Store()
        fixture(store)
        store.data[PDF] = pdf_manifest()
        with patch.object(p, 'mirror_tag', return_value='beta'), \
             patch.object(p, 'github_release') as github:
            p.execute(store, None, None)
        body = github.call_args.args[4]
        self.assertIn('## Okilum PDF (unsigned beta)', body)
        self.assertIn(PDF_SOURCE, body)

    def test_unchanged_okilum_beta_refreshes_only_the_body_for_a_new_pdf_beta(self):
        # A PDF beta publishes after the Okilum beta of the same merge: the refresh it
        # dispatches finds an unchanged Okilum release and must still update the notes.
        store = Store()
        release = fixture(store)
        store.data[f'{catalog.PREFIX}/beta.json'] = catalog.encode(release)
        store.data[PDF] = pdf_manifest()
        api = Mock()
        api.call.return_value = {'id': 77, 'tag_name': 'beta', 'body': p.beta_notes(release)}
        with patch.object(p, 'mirror_tag') as mirror, patch.object(p, 'github_release') as github:
            p.execute(store, api, None)
        mirror.assert_not_called()
        github.assert_not_called()
        api.call.assert_called_with('PATCH', '/releases/77', {'body': p.beta_notes(release, p.pdf_beta_section(store))})
        self.assertEqual(store.writes, [])

    def test_unchanged_body_is_a_noop(self):
        store = Store()
        release = fixture(store)
        store.data[f'{catalog.PREFIX}/beta.json'] = catalog.encode(release)
        store.data[PDF] = pdf_manifest()
        body = p.beta_notes(release, p.pdf_beta_section(store))
        api = Mock()
        api.call.return_value = {'id': 77, 'tag_name': 'beta', 'body': body}
        p.execute(store, api, None)
        self.assertEqual([c.args[0] for c in api.call.call_args_list], ['GET'])

    def test_stable_notes_never_carry_the_pdf_beta(self):
        store = Store()
        release = fixture(store)
        store.data[f'{catalog.PREFIX}/stable.json'] = catalog.encode(release)
        store.data[PDF] = pdf_manifest()
        api = Mock()
        p.execute(store, api, None, 700)
        api.call.assert_not_called()


if __name__ == '__main__':
    unittest.main()
