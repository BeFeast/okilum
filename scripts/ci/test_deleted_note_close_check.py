"""The deleted-note control reports missing sources before compiling or editing."""
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest


SCRIPT = Path(__file__).with_name('deleted-note-close-check.py')


class DeletedNoteCloseCheckTests(unittest.TestCase):
    def test_missing_source_has_a_clear_error(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            script = root / 'scripts' / 'ci' / SCRIPT.name
            script.parent.mkdir(parents=True)
            shutil.copyfile(SCRIPT, script)
            shell = root / 'crates/okilum-shell/src'
            shell.mkdir(parents=True)
            for name in ('reader_open.rs', 'reader_app_menu.rs'):
                (shell / name).write_bytes(b'fixture\n')

            result = subprocess.run([sys.executable, str(script)], cwd=root,
                                    capture_output=True, text=True, check=False)

            self.assertEqual(result.returncode, 1)
            self.assertEqual(
                result.stderr,
                'deleted-note-close-check: missing source file '
                'crates/okilum-shell-brain/src/brain/app_quit.rs\n',
            )
            for name in ('reader_open.rs', 'reader_app_menu.rs'):
                self.assertEqual((shell / name).read_bytes(), b'fixture\n')
