"""Exercise the actual runner up to extraction or rig startup, without a desktop."""
import os
from pathlib import Path
import select
import shutil
import signal
import subprocess
import sys
import tempfile
import unittest

SCRIPTS = Path(__file__).resolve().parent
WORKER = """
import os, signal, sys, tempfile
from pathlib import Path
from types import SimpleNamespace
import native_binary_guard, verify, wayland_rig

stage, binary, output = sys.argv[1:]
# Simulate a cached temp directory from before the slot was entered.
tempfile.tempdir = os.environ['TMPDIR']

def pause(path):
    print(path, flush=True)
    signal.pause()

def extract(binary, *, env):
    if stage == 'unsafe':
        raise RuntimeError('started extraction in an unsafe slot')
    path = Path(tempfile.mkdtemp(dir=env['TMPDIR'], prefix='appimage_extracted_'))
    if stage == 'guard':
        pause(path)

def rig(root, *args, **kwargs):
    assert (root / 'vault/scenario.md').read_text() == 'ready'
    pause(root)

native_binary_guard.require_app_binary = extract
wayland_rig.Rig = rig
verify.shutil.which = lambda tool: tool
args = SimpleNamespace(binary=binary, scratch_vault=None, in_slot=True)
verify.run_app(args, dict(appimage=True, steps=[], note='ready'), Path(output), {})
"""


class VerifyScratchTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.base = Path(folder.name)
        self.image = self.base / 'fixture'
        self.image.write_bytes(bytes(8) + b'AI\x02')
        self.output = self.base / 'work/qa-evidence/okilum-verify-foreign'
        self.output.mkdir(parents=True)
        (self.output / 'keep').write_text('evidence')
        self.link = self.base / 'appimage_extracted_foreign'
        self.link.symlink_to(self.output)

    def start(self, name, stage):
        slot = self.base / name
        (slot / 'tmp').mkdir(parents=True, exist_ok=True)
        proc = subprocess.Popen(
            [sys.executable, '-c', WORKER, stage, self.image, self.output],
            cwd=SCRIPTS, stdout=subprocess.PIPE, text=True,
            env=dict(os.environ, BUILD_SLOT_DIR=str(slot), TMPDIR=str(self.base)))
        self.addCleanup(proc.stdout.close)
        self.addCleanup(proc.wait, 5)
        self.addCleanup(proc.kill)
        self.assertTrue(select.select([proc.stdout], [], [], 10)[0], 'worker did not reach stage')
        line = proc.stdout.readline().strip()
        self.assertTrue(line, 'worker exited before reaching stage')
        path = Path(line)
        self.assertTrue(path.is_dir())
        return proc, path

    def check_kill(self, stage):
        live, other = self.start('other', 'rig')
        killed, path = self.start('victim', stage)
        killed.kill()
        self.assertEqual(killed.wait(5), -signal.SIGKILL)
        self.assertTrue(path.exists(), 'SIGKILL must skip Python cleanup')
        self.assertTrue(path.is_relative_to(self.base / 'victim/tmp'), path)
        # Model the pool recycling only the stopped slot.
        shutil.rmtree(self.base / 'victim/tmp')
        self.start('victim', 'rig')
        self.assertFalse(path.exists())
        self.assertIsNone(live.poll())
        self.assertEqual((other / 'vault/scenario.md').read_text(), 'ready')
        self.assertTrue(self.link.is_symlink())
        self.assertEqual((self.output / 'keep').read_text(), 'evidence')

    def test_rejects_symlink_and_evidence_as_slot_tmp_before_extraction(self):
        slot = self.base / 'slot'
        slot.mkdir()
        (slot / 'tmp').symlink_to(self.output)
        (self.output / 'tmp').mkdir()
        for path, reason in [(slot, 'Unsafe slot'), (self.output, 'overlaps evidence')]:
            with self.subTest(slot=path):
                run = subprocess.run(
                    [sys.executable, '-c', WORKER, 'unsafe', self.image, self.output],
                    cwd=SCRIPTS, text=True, capture_output=True, timeout=10,
                    env=dict(os.environ, BUILD_SLOT_DIR=str(path), TMPDIR=str(self.base)))
                self.assertNotEqual(run.returncode, 0)
                self.assertIn(reason, run.stderr)
                self.assertTrue((slot / 'tmp').is_symlink())
                self.assertEqual((self.output / 'keep').read_text(), 'evidence')

    def test_killed_during_appimage_guard(self):
        self.check_kill('guard')

    def test_killed_after_vault_population(self):
        self.check_kill('rig')


if __name__ == '__main__':
    unittest.main()
