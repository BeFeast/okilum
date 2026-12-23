"""Check the actual shipping template and Sprint's plist transformation."""
from pathlib import Path
import os
import plistlib
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]


class DocumentTypesTests(unittest.TestCase):
    def template(self):
        source = (ROOT / 'scripts/build-macos-ci.sh').read_text()
        return source.split('cat >"$APP/Contents/Info.plist" <<PLIST\n', 1)[1].split('\nPLIST\n', 1)[0]

    def assert_drop_types(self, info, rank):
        documents = info['CFBundleDocumentTypes']
        folders = [d for d in documents if 'public.folder' in d['LSItemContentTypes']]
        markdown = [d for d in documents if 'net.daringfireball.markdown' in d['LSItemContentTypes']]
        self.assertEqual(len(folders), 1)
        self.assertEqual(len(markdown), 1)
        for document in folders + markdown:
            self.assertEqual(document['CFBundleTypeRole'], 'Viewer')
            self.assertEqual(document['LSHandlerRank'], rank)
        # Markdown conforms to plain text without claiming every plain-text file.
        declaration = next(d for d in info['UTImportedTypeDeclarations']
                           if d['UTTypeIdentifier'] == 'net.daringfireball.markdown')
        self.assertIn('public.plain-text', declaration['UTTypeConformsTo'])
        self.assertEqual(declaration['UTTypeTagSpecification']['public.filename-extension'], ['md'])

    def assert_folder_service(self, info, port):
        services = {service['NSMessage']: service for service in info['NSServices']}
        self.assertEqual(set(services), {'openFolderAsVault', 'openFileAsSingleFile'})
        vault = services['openFolderAsVault']
        self.assertEqual(vault['NSMenuItem']['default'], 'Open in Okilum as Vault')
        self.assertEqual(vault['NSPortName'], port)
        self.assertEqual(vault['NSSendFileTypes'], ['public.folder'])
        self.assertEqual(set(vault['NSSendTypes']), {'NSFilenamesPboardType', 'public.file-url'})
        single = services['openFileAsSingleFile']
        self.assertEqual(single['NSMenuItem']['default'], 'Open in Okilum as Single File')
        self.assertEqual(single['NSPortName'], port)
        self.assertEqual(
            set(single['NSSendFileTypes']),
            {'public.markdown', 'net.daringfireball.markdown'},
        )
        self.assertEqual(set(single['NSSendTypes']), {'NSFilenamesPboardType', 'public.file-url'})

    def test_shipping_accepts_folders_and_markdown(self):
        info = plistlib.loads(self.template().encode())
        self.assert_drop_types(info, 'Alternate')
        self.assert_folder_service(info, 'Okilum')

    def test_sprint_builds_the_one_shipping_app(self):
        # Oleg 2026-11-04 (#2589): the fast local Mac build replaces the one working
        # Okilum (same bundle id, document types and URL handlers), not a side app.
        source = (ROOT / 'scripts/dev/okilum-sprint.sh').read_text()
        program = source.split('python3 - "$bundle_stage" "$sha" "$build" <<\'PY\'\n', 1)[1].split('\nPY\n', 1)[0]
        with tempfile.TemporaryDirectory() as directory:
            stage = Path(directory)
            (stage / 'Contents').mkdir()
            older = ['a' * 40, 'b' * 40]
            subprocess.run(['python3', '-', str(stage), 'test-source', '28469'], input=program,
                           text=True, cwd=ROOT, check=True,
                           env={**os.environ, 'OKILUM_SOURCE_ANCESTORS': '\n'.join(older)})
            info = plistlib.loads((stage / 'Contents/Info.plist').read_bytes())
        self.assert_drop_types(info, 'Alternate')
        self.assert_folder_service(info, 'Okilum')
        self.assertIn('CFBundleURLTypes', info)
        self.assertEqual(info['CFBundleIdentifier'], 'com.befeast.okilum')
        # The build number comes from the update feed at build time (#2589), not a constant.
        self.assertEqual(info['CFBundleVersion'], '28469')
        self.assertEqual(info['CFBundleShortVersionString'], '0.1.28469')
        # #3769: the updater refuses a higher-numbered beta of these commits.
        self.assertEqual(info['OkilumSourceAncestors'], older)
        self.assertIn('SUFeedURL', info)

    def test_a_sprint_build_always_keeps_the_update_feed(self):
        source = (ROOT / 'scripts/dev/okilum-sprint.sh').read_text()
        program = source.split('python3 - "$bundle_stage" "$sha" "$build" <<\'PY\'\n', 1)[1].split('\nPY\n', 1)[0]
        with tempfile.TemporaryDirectory() as directory:
            stage = Path(directory)
            (stage / 'Contents').mkdir()
            subprocess.run(['python3', '-', str(stage), 'test-source', '28469'], input=program, text=True, cwd=ROOT,
                           check=True, env={**os.environ, 'OKILUM_SPRINT_HOLD_UPDATES': '1'})
            info = plistlib.loads((stage / 'Contents/Info.plist').read_bytes())
        self.assertEqual(info['SUFeedURL'], 'https://updates.befeast.com/okilum/appcast.xml')
        self.assertEqual(info['SUPublicEDKey'], 'TH/Jc6vRfSSFtR3R2rLqBGBnFylMUWdKJ6dr18Ys8CY=')
        self.assertEqual(info['CFBundleIdentifier'], 'com.befeast.okilum')

    def test_a_sprint_build_without_updates_fails(self):
        source = (ROOT / 'scripts/dev/okilum-sprint.sh').read_text()
        program = source.split('python3 - "$bundle_stage" "$sha" "$build" <<\'PY\'\n', 1)[1].split('\nPY\n', 1)[0]
        template = (ROOT / 'scripts/build-macos-ci.sh').read_text()
        for key in ('SUFeedURL', 'SUPublicEDKey'):
            with self.subTest(key=key), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                (root / 'scripts').mkdir()
                (root / 'Contents').mkdir()
                lines = template.splitlines(keepends=True)
                kept = [line for line in lines if f'<key>{key}</key>' not in line]
                self.assertEqual(len(kept), len(lines) - 1)
                (root / 'scripts/build-macos-ci.sh').write_text(''.join(kept))
                result = subprocess.run(['python3', '-', str(root), 'test-source', '28469'], input=program,
                                        text=True, cwd=root, capture_output=True)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(f'no working updates: {key}', result.stderr)
                self.assertFalse((root / 'Contents/Info.plist').exists())


if __name__ == '__main__':
    unittest.main()
