"""Keep hosted and local sidecars addressable when builds share a source."""
import importlib.util
import json
from pathlib import Path
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location(
    'install_notes', Path(__file__).resolve().parents[1] / 'dev/publish-install-notes.py')
install_notes = importlib.util.module_from_spec(spec)
spec.loader.exec_module(install_notes)


class Store:
    def __init__(self):
        self.values = {}

    def call(self, method, key, data=None, content_type=None, cache=None, *, create_only=False):
        if method == 'GET':
            return self.values.get(key)
        assert (method, content_type, cache, create_only) == ('PUT', 'application/json', 'no-cache', True)
        if key in self.values:
            return None
        self.values[key] = data
        return b''


class InstallNotesTests(unittest.TestCase):
    def test_local_build_does_not_replace_hosted_notes_for_same_source(self):
        store = Store()
        source, previous = 'a' * 40, {'build': 43982, 'source': 'b' * 40}
        canonical = install_notes.release_notes.key(source, 'macos', 'beta')
        hosted = json.dumps({'build': 43981, 'source': source,
                             'platform': 'macos', 'channel': 'beta', 'items': []}).encode()
        store.values[canonical] = hosted
        log = ("Merge pull request 'fix: Keep the sidebar compact' (#3701) from hotfix/sidebar into main\n")
        with patch.object(install_notes.release_notes, 'git', return_value=log) as git:
            install_notes.publish(store, 'macos', 43983, source, previous)
            install_notes.publish(store, 'macos', 43983, source, previous)
        git.assert_called_once_with('log', '--first-parent', '--format=%s', '-n', '100',
                                    f"{previous['source']}..{source}", '--')
        self.assertEqual(store.values[canonical], hosted)
        exact = f'{canonical.removesuffix("notes.json")}builds/43983/notes.json'
        notes = json.loads(store.values[exact])
        self.assertEqual(notes['previous_source'], previous['source'])
        self.assertEqual(notes['items'], [{'kind': 'fix', 'pr': 3701, 'text': 'Keep the sidebar compact'}])

    def test_an_existing_manual_backfill_keeps_its_text(self):
        store = Store()
        source = 'a' * 40
        canonical = install_notes.release_notes.key(source, 'macos', 'beta')
        notes = json.dumps({'build': 43982, 'source': source, 'platform': 'macos', 'channel': 'beta',
                            'items': [{'kind': 'fix', 'pr': 3696, 'text': 'Curated hotfix text'}]}).encode()
        store.values[canonical] = notes
        install_notes.publish(store, 'macos', 43982, source)
        self.assertEqual(set(store.values.values()), {notes})


if __name__ == '__main__':
    unittest.main()
