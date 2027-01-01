#!/usr/bin/env python3
"""Updater-equivalent checks, prompt decisions, install, quit/reopen and rollback.
HTTP is loopback, and delivery tests use a fake /proc and no compositor."""
import contextlib
from http.server import BaseHTTPRequestHandler, HTTPServer
import hashlib
import importlib.util
import datetime
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import signal
import subprocess
import tempfile
import threading
import time
import sys
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / 'scripts/dev/okilum-beta-deliver.py'
SPEC = importlib.util.spec_from_file_location('okilum_beta_deliver', SCRIPT)
D = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(D)


def sha(data):
    return hashlib.sha256(data).hexdigest()


def have_gpg():
    return shutil.which('gpg') and shutil.which('gpgv')


class TestKey:
    """Disposable ed25519 signing key, like crates/okilum-appimage tests."""

    def __init__(self, directory):
        self.home = Path(directory) / 'g'
        self.home.mkdir(mode=0o700)
        subprocess.run(['gpg', '--homedir', self.home, '--batch', '--pinentry-mode', 'loopback', '--passphrase', '',
                        '--quick-generate-key', 'Deliver Test <deliver@example.invalid>', 'ed25519', 'sign', 'never'],
                       check=True, capture_output=True)
        listing = subprocess.run(['gpg', '--homedir', self.home, '--with-colons', '--fingerprint'],
                                 check=True, capture_output=True, text=True).stdout
        self.fingerprint = next(line.split(':')[9] for line in listing.splitlines() if line.startswith('fpr:'))
        self.armored = subprocess.run(['gpg', '--homedir', self.home, '--armor', '--export'],
                                      check=True, capture_output=True, text=True).stdout

    def sign(self, path):
        subprocess.run(['gpg', '--homedir', self.home, '--batch', '--yes', '--pinentry-mode', 'loopback',
                        '--passphrase', '', '--detach-sign', '-o', f'{path}.sig', path], check=True, capture_output=True)

    def close(self):
        subprocess.run(['gpgconf', '--homedir', self.home, '--kill', 'all'], capture_output=True)


def release_for(build, payload, provenance, fingerprint=D.FINGERPRINT):
    return {'schema': 1, 'platform': 'linux-appimage', 'channel': 'beta', 'build': build,
            'version': f'0.1.{build}', 'source': 'a' * 40, 'filename': D.IMAGE, 'sha256': sha(payload),
            'size': len(payload), 'key': f'okilum/linux/builds/{build}/{D.IMAGE}', 'fingerprint': fingerprint,
            'provenance_sha256': sha(provenance), 'github': {'run': 1}, 'publication_build': 9}


class Contract(unittest.TestCase):
    def test_authority_matches_the_in_app_updater(self):
        self.assertEqual(D.KEY, (ROOT / 'scripts/arch/okilum-signing-key.asc').read_text())
        lib = (ROOT / 'crates/okilum-appimage/src/lib.rs').read_text()
        self.assertIn(f'pub const FINGERPRINT: &str = "{D.FINGERPRINT}";', lib)
        self.assertIn(f'const ORIGIN: &str = "{D.ORIGIN}";', lib)
        self.assertIn(f'const IMAGE: &str = "{D.IMAGE}";', lib)
        fields = re.search(r'pub struct Release \{(.*?)\}', lib, re.S).group(1)
        self.assertEqual(tuple(re.findall(r'pub (\w+):', fields)), D.RELEASE_FIELDS)

    def test_descriptor_validation(self):
        good = release_for(7760, b'x', b'p')
        self.assertEqual(set(D.validate_release(dict(good))), set(D.RELEASE_FIELDS))
        for change in ({'channel': 'stable'}, {'platform': 'linux'}, {'build': True}, {'build': 4000},
                       {'version': '0.1.1'}, {'key': 'okilum/linux/builds/1/' + D.IMAGE}, {'fingerprint': 'B' * 40},
                       {'sha256': 'Z' * 64}, {'size': 0}, {'filename': 'x.AppImage'}, {'schema': 2}):
            with self.subTest(change=change), self.assertRaises(D.Refused):
                D.validate_release({**good, **change})
        with self.assertRaises(D.Refused):
            D.validate_release({k: v for k, v in good.items() if k != 'source'})

    def test_dearmor_reads_the_pinned_key(self):
        self.assertEqual(D.dearmor(D.KEY)[0], 0x98)   # an OpenPGP public-key packet


@unittest.skipUnless(have_gpg(), 'gpg/gpgv not installed')
class Signatures(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.mkdtemp()
        self.key = TestKey(self.dir)
        self.settings = D.Settings({'HOME': self.dir})

    def tearDown(self):
        self.key.close()
        shutil.rmtree(self.dir)

    def test_valid_foreign_and_tampered(self):
        data = Path(self.dir, 'data')
        data.write_bytes(b'payload')
        self.key.sign(data)
        D.verify_signature(self.settings, data, f'{data}.sig', self.key.armored, self.key.fingerprint)
        with self.assertRaises(D.Refused):   # good signature, other authority
            D.verify_signature(self.settings, data, f'{data}.sig', self.key.armored, 'C' * 40)
        with self.assertRaises(D.Refused):   # the pinned production key did not sign it
            D.verify_signature(self.settings, data, f'{data}.sig')
        data.write_bytes(b'payload!')
        with self.assertRaises(D.Refused):
            D.verify_signature(self.settings, data, f'{data}.sig', self.key.armored, self.key.fingerprint)


class PromptProtocol(unittest.TestCase):
    def test_install_response_keeps_child_alive_until_context_exits(self):
        command = [sys.executable, '-c',
                   'import json, sys, time; spec = json.loads(sys.stdin.readline()); '
                   'assert spec["title"].endswith("7760") and "install" in spec["buttons"]; '
                   'print("shown\\ninstall", flush=True); time.sleep(30)']
        with D.open_prompt(7760, command) as child:
            shown = []
            self.assertEqual(D.wait_for_prompt(child, lambda: True, on_shown=lambda: shown.append(True)), 'install')
            self.assertEqual(shown, [True])
            self.assertIsNone(child.poll())
        self.assertIsNotNone(child.poll())

    def test_large_stderr_does_not_block_prompt_and_temp_file_is_closed(self):
        size = 2 * 1024 * 1024
        command = [sys.executable, '-c',
                   'import sys; sys.stdin.buffer.readline(); '
                   f'sys.stderr.buffer.write(b"x" * {size}); sys.stderr.flush(); '
                   'print("shown\\ninstall", flush=True)']
        with D.open_prompt(7760, command) as child:
            self.assertEqual(
                D.wait_for_prompt(child, lambda: True, show_timeout=2, total_timeout=2),
                'install',
            )
            stderr = child.prompt_stderr
            self.assertEqual(os.fstat(stderr.fileno()).st_size, size)
        self.assertTrue(stderr.closed)

    def test_error_signal_and_retry_on_the_same_pipe(self):
        command = [sys.executable, '-c',
                   'import sys; sys.stdin.buffer.readline(); '
                   'print("install", flush=True); '
                   'assert sys.stdin.buffer.read(1) == b"E"; print("retry", flush=True)']
        with D.open_prompt(7760, command) as child:
            self.assertEqual(D.wait_for_prompt(child, lambda: True), 'install')
            self.assertEqual(D.show_prompt_error(child), 'retry')

    def test_error_copy_contains_only_the_plain_russian_message(self):
        spec = D.prompt_spec(7760)
        self.assertEqual(spec['error'], 'Не удалось обновить Okilum. Можно попробовать ещё раз.')
        self.assertEqual(spec['retry'], 'Повторить')
        self.assertNotRegex(spec['error'].replace('Okilum', ''), r'[a-zA-Z0-9/#`$]')

    def test_prompt_spec_has_15s_countdown_and_cancel_button(self):
        spec = D.prompt_spec(7760)
        self.assertEqual(spec['countdown'], 15)
        self.assertEqual(spec['buttons']['later'], 'Отменить')
        self.assertIn('15', spec['hint'])
        self.assertIn('{seconds}', spec['countdown_template'])

    def test_child_dies_without_a_response(self):
        with D.open_prompt(7760, [sys.executable, '-c', 'raise SystemExit(1)']) as child:
            self.assertEqual(D.wait_for_prompt(child, lambda: True), 'unavailable')

    def test_app_exits_while_child_is_waiting(self):
        checks = iter((True, False, False))
        with D.open_prompt(7760, [sys.executable, '-c', 'import time; time.sleep(30)']) as child:
            self.assertEqual(D.wait_for_prompt(child, lambda: next(checks), interval=0.01), 'closed')
        self.assertIsNotNone(child.poll())

    def test_show_timeout_returns_timeout_show_and_kills_silent_child(self):
        with D.open_prompt(7760, [sys.executable, '-c', 'import time; time.sleep(30)']) as child:
            self.assertEqual(
                D.wait_for_prompt(child, lambda: True, interval=0.02, show_timeout=0.1, total_timeout=5.0),
                'timeout-show',
            )
        self.assertIsNotNone(child.poll())

    def test_total_timeout_returns_timeout_response_for_hung_child_after_shown(self):
        shown = []
        cmd = [sys.executable, '-c', 'import sys, time; sys.stdin.readline(); print("shown", flush=True); time.sleep(30)']
        with D.open_prompt(7760, cmd) as child:
            self.assertEqual(
                D.wait_for_prompt(child, lambda: True, interval=0.02,
                                  on_shown=lambda: shown.append(True),
                                  show_timeout=2.0, total_timeout=0.15),
                'timeout-response',
            )
            self.assertEqual(shown, [True])
        self.assertIsNotNone(child.poll())

    def test_error_prompt_timeout_returns_timeout_response(self):
        cmd = [sys.executable, '-c',
               'import sys, time; sys.stdin.buffer.readline(); print("install", flush=True); '
               'sys.stdin.buffer.read(1); time.sleep(30)']
        with D.open_prompt(7760, cmd) as child:
            self.assertEqual(D.wait_for_prompt(child, lambda: True), 'install')
            self.assertEqual(D.show_prompt_error(child, timeout=0.15), 'timeout-response')
        self.assertIsNotNone(child.poll())


class FakeProc:
    """A /proc with Okilum windows: exe link, lock fd, stat and environ."""

    def __init__(self, root):
        self.root = Path(root)
        self.root.mkdir()

    def add(self, pid, exe, lock, appimage, start=100):
        base = self.root / str(pid)
        (base / 'fd').mkdir(parents=True)
        os.symlink(exe, base / 'exe')
        os.symlink(lock, base / 'fd' / '7')
        self.state(pid, 'S', start)
        (base / 'environ').write_bytes(f'APPIMAGE={appimage}\0HOME=/h\0'.encode())

    def state(self, pid, state, start=100):
        fields = [state] + ['0'] * 18 + [str(start)] + ['0'] * 5
        (self.root / str(pid) / 'stat').write_text(f'{pid} (okilum main) ' + ' '.join(fields))

    def exit(self, pid):
        shutil.rmtree(self.root / str(pid))


class Kernel:
    """Stands in for pidfd_open / pidfd_send_signal / poll on a FakeProc."""

    def __init__(self, test, proc, on_term='exit', on_open=None):
        self.proc, self.on_term, self.on_open, self.sent, self.pinned = proc, on_term, on_open, [], {}
        test.patches = getattr(test, 'patches', {})
        for name in ('open_pidfd', 'close_pidfd', 'send_signal', 'wait_exit'):
            test.patches.setdefault(name, getattr(D, name))
            setattr(D, name, getattr(self, name))

    def open_pidfd(self, pid):
        if not (self.proc.root / str(pid)).exists():
            raise ProcessLookupError(pid)
        if self.on_open:
            self.on_open(pid)
        fd = 1000 + pid
        self.pinned[fd] = pid
        return fd

    def close_pidfd(self, fd):
        self.pinned.pop(fd, None)

    def send_signal(self, fd, sig):
        pid = self.pinned[fd]
        self.sent.append((pid, sig))
        if sig == signal.SIGTERM and self.on_term == 'exit':
            self.proc.exit(pid)

    def wait_exit(self, fd, seconds):
        return not (self.proc.root / str(self.pinned[fd])).exists()


def restore(test):
    for name, value in getattr(test, 'patches', {}).items():
        setattr(D, name, value)


class Quit(unittest.TestCase):
    IMAGE = '/h/.local/share/okilum/Okilum.AppImage'

    def setUp(self):
        self.dir = tempfile.mkdtemp()
        self.proc = FakeProc(os.path.join(self.dir, 'proc'))
        self.lock = os.path.join(self.dir, 'state/okilum/reader-instance.lock')
        self.proc.add(41, '/tmp/.mount_x/usr/bin/okilum', self.lock, self.IMAGE)
        self.proc.add(42, '/tmp/.mount_x/usr/bin/okilum', '/h/.local/state/okilum-sprint/reader-instance.lock', '/s')
        self.proc.add(43, '/usr/bin/okilum-sprint', self.lock, '/s')

    def tearDown(self):
        restore(self)
        shutil.rmtree(self.dir)

    def windows(self):
        return D.gui_processes(str(self.proc.root), self.lock)

    def quit(self):
        return D.quit_app(str(self.proc.root), self.lock, self.IMAGE, 1)

    def test_only_the_window_of_this_state_directory(self):
        self.assertEqual([(w['pid'], w['appimage']) for w in self.windows()], [(41, self.IMAGE)])

    def test_term_is_enough(self):
        kernel = Kernel(self, self.proc)
        self.assertEqual((self.quit(), kernel.sent), ('TERM', [(41, signal.SIGTERM)]))

    def test_ignored_term_is_never_followed_by_kill(self):
        # Review P1 (15760a27): no SIGKILL without proof that everything is saved.
        kernel = Kernel(self, self.proc, on_term='ignore')
        self.assertEqual((self.quit(), kernel.sent), ('still running', [(41, signal.SIGTERM)]))
        self.assertTrue((self.proc.root / '41').exists())

    def test_pid_reused_during_the_wait_is_never_signalled(self):
        # Review P1 (15760a27): the window seen before the prompt is gone and
        # its pid now names another program; the old code signalled the stale pid.
        kernel = Kernel(self, self.proc)
        self.proc.exit(41)
        self.proc.add(41, '/usr/bin/foot', '/dev/null', '')
        self.assertEqual((self.quit(), kernel.sent), ('closed', []))

    def test_restarted_window_gets_the_signal_under_its_new_identity(self):
        kernel = Kernel(self, self.proc)
        self.proc.exit(41)
        self.proc.add(57, '/tmp/.mount_y/usr/bin/okilum', self.lock, self.IMAGE, start=900)
        self.assertEqual((self.quit(), kernel.sent), ('TERM', [(57, signal.SIGTERM)]))

    def test_window_restarted_between_scan_and_pidfd_defers(self):
        # Re-review P1 (ea19f7d8): a rejected identity was taken as «closed», so
        # the install went ahead under a GUI that kept running.
        kernel = Kernel(self, self.proc, on_open=lambda pid: self.proc.state(pid, 'S', start=999))
        self.assertEqual((self.quit(), kernel.sent), ('changed', []))
        self.assertEqual(kernel.pinned, {})

    def test_window_that_exited_between_scan_and_pidfd_is_closed(self):
        kernel = Kernel(self, self.proc, on_open=lambda pid: self.proc.state(pid, 'Z'))
        self.assertEqual((self.quit(), kernel.sent), ('closed', []))

    def test_zombie_is_not_the_window(self):
        window = self.windows()[0]
        self.proc.state(41, 'Z')
        self.assertFalse(D.same_process(str(self.proc.root), window))

    def test_real_pidfd_on_a_child(self):
        child = subprocess.Popen(['sleep', '30'])
        try:
            fd = D.open_pidfd(child.pid)
            D.send_signal(fd, signal.SIGTERM)
            self.assertTrue(D.wait_exit(fd, 5))
            D.close_pidfd(fd)
        finally:
            child.kill()
            child.wait()


class Feed(BaseHTTPRequestHandler):
    files = {}

    def do_GET(self):
        body = self.files.get(self.path.lstrip('/'))
        if body is None:
            self.send_response(404)
            self.end_headers()
            return
        self.send_response(200)
        self.send_header('Content-Length', str(len(body)))
        self.send_header('Last-Modified', 'Sat, 14 Nov 2026 08:07:20 GMT')
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_):
        pass


@unittest.skipUnless(have_gpg(), 'gpg/gpgv not installed')
class Delivery(unittest.TestCase):
    """deliver() against a signed loopback feed and a fake managed install."""

    @classmethod
    def setUpClass(cls):
        cls.keydir = tempfile.mkdtemp()
        cls.key = TestKey(cls.keydir)
        cls.saved = D.KEY, D.FINGERPRINT
        D.KEY, D.FINGERPRINT = cls.key.armored, cls.key.fingerprint
        cls.server = HTTPServer(('127.0.0.1', 0), Feed)
        threading.Thread(target=cls.server.serve_forever, daemon=True).start()

    @classmethod
    def tearDownClass(cls):
        cls.server.shutdown()
        cls.server.server_close()
        D.KEY, D.FINGERPRINT = cls.saved
        cls.key.close()
        shutil.rmtree(cls.keydir)

    def setUp(self):
        self.dir = tempfile.mkdtemp()
        self.home = Path(self.dir, 'home')
        self.image = self.home / '.local/share/okilum/Okilum.AppImage'
        self.image.parent.mkdir(parents=True)
        self.old = b'#!/bin/sh\necho old 7746\n'
        self.image.write_bytes(self.old)
        self.image.chmod(0o755)
        (self.image.parent / '.appimage-owner').write_bytes(b'Okilum managed AppImage v1\n')
        D.write_build(self.image, 7746, self.image)
        self.payload = b'#!/bin/sh\necho new 7760\n' * 100
        self.publish(7760, self.payload)
        self.settings = D.Settings({'HOME': str(self.home), 'WAYLAND_DISPLAY': 'wayland-test',
                                    'XDG_RUNTIME_DIR': self.dir,
                                    'OKILUM_DELIVER_ORIGIN': f'http://127.0.0.1:{self.server.server_port}/',
                                    'OKILUM_DELIVER_START_SECONDS': '2'})
        self.proc = FakeProc(os.path.join(self.dir, 'proc'))
        self.launches, self.signals = [], []
        self.patches = {}
        self.choice, self.on_wait = 'install', None
        self.error_choices, self.errors_shown = [], 0
        self.prompts, self.prompt_open = [], False
        self.patch('open_prompt', self.fake_prompt)
        self.patch('wait_for_prompt', self.fake_response)
        self.patch('show_prompt_error', self.fake_error_response)
        self.patch('quit_app', self.fake_quit)
        self.patch('launch', self.fake_launch)
        self.patch('unit_active', lambda unit: self.app_runs)
        self.app_confirms, self.app_runs = True, True
        self.on_quit = None

    def tearDown(self):
        restore(self)
        shutil.rmtree(self.dir)

    def patch(self, name, value):
        self.patches.setdefault(name, getattr(D, name))
        setattr(D, name, value)

    def publish(self, build, payload, provenance_sha=None, source='a' * 40):
        folder = Path(self.dir, 'feed')
        shutil.rmtree(folder, ignore_errors=True)
        folder.mkdir(parents=True)
        provenance = json.dumps({'source_sha': source, 'build_version': str(build),
                                 'release_version': f'0.1.{build}', 'sha256': provenance_sha or sha(payload)}).encode()
        release = release_for(build, payload, provenance, self.key.fingerprint)
        release['source'] = source
        files = {'okilum/linux/beta/latest.json': json.dumps(release).encode(),
                 release['key']: payload, release['key'].replace(D.IMAGE, 'provenance.json'): provenance}
        for key, body in list(files.items()):
            path = folder / key.replace('/', '_')
            path.write_bytes(body)
            if not key.endswith('provenance.json'):
                self.key.sign(path)
                files[key + '.sig'] = Path(f'{path}.sig').read_bytes()
        Feed.files = files

    def open_window(self):
        lock = str(self.settings.app_state / D.INSTANCE_LOCK)
        self.proc.add(51058, '/tmp/x/usr/bin/okilum', lock, str(self.image))

    @contextlib.contextmanager
    def fake_prompt(self, build, countdown=15):
        self.prompts.append((build, countdown))
        self.prompt_open = True
        try:
            yield None
        finally:
            self.prompt_open = False

    def fake_response(self, child, running, on_shown=None, **_):
        if on_shown:
            on_shown()
        if self.on_wait:
            self.on_wait()
        return self.choice if running() else 'closed'

    def fake_error_response(self, child, **_):
        self.assertTrue(self.prompt_open)
        self.errors_shown += 1
        return self.error_choices.pop(0) if self.error_choices else 'unavailable'

    def fake_quit(self, proc, lock, image, term_wait):
        windows = D.gui_processes(proc, lock)
        self.signals.append([w['pid'] for w in windows])
        for window in windows:
            self.proc.exit(window['pid'])
        if self.on_quit:
            self.on_quit()
        return 'TERM'

    def lock_free(self, name):
        import fcntl
        try:
            fd = os.open(self.image.parent / name, os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW, 0o600)
        except OSError:
            return None
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            return True
        except BlockingIOError:
            return False
        finally:
            os.close(fd)

    def fake_launch(self, image, receipt=None, **_):
        # An ordinary launch blocks on .install-lock (installation::install), so
        # only the update lock may be held while the new build starts (APPLY).
        self.locks_at_launch = (self.lock_free('.install-lock'), self.lock_free('.Okilum.AppImage.update-lock'))
        self.launches.append((Path(image).read_bytes(), receipt))
        if receipt and self.app_confirms:
            Path(receipt, 'started').write_text('startup confirmed\n')
        return f'app-test-{len(self.launches)}.service'

    def deliver(self):
        with contextlib.redirect_stdout(open(os.devnull, 'w')) as quiet, quiet:
            return D.deliver(self.settings, proc=str(self.proc.root))

    def log(self):
        return self.settings.log.read_text() if self.settings.log.exists() else ''

    def stages(self):
        return sorted(p for p in self.image.parent.iterdir() if p.name.startswith('.okilum-update-'))

    def test_open_app_is_quit_installed_and_reopened_with_receipt(self):
        self.open_window()
        self.assertEqual(self.deliver(), 'installed 7760')
        self.assertEqual(self.image.read_bytes(), self.payload)
        self.assertEqual(self.signals, [[51058]])
        self.assertEqual(self.locks_at_launch, (True, False))
        (content, receipt), = self.launches
        self.assertEqual(content, self.payload)
        stage = Path(receipt)
        self.assertEqual(stage.parent, self.image.parent)
        self.assertEqual(stage.stat().st_mode & 0o777, 0o700)
        self.assertEqual((stage / 'previous.AppImage').read_bytes(), self.old)
        self.assertEqual((stage / 'completed').read_text(), 'committed\n')
        expected = json.loads((stage / 'expected.json').read_text())
        self.assertEqual(tuple(expected), D.RELEASE_FIELDS)
        self.assertEqual((expected['build'], expected['sha256']), (7760, sha(self.payload)))
        self.assertEqual(D.recorded_build(self.image), 7760)
        self.assertEqual(os.lstat(self.image).st_nlink, 1)
        self.assertEqual(self.image.stat().st_mode & 0o777, 0o755)
        self.assertRegex(self.log(), r'installed build 7760 source aaaaaaaaa · beta published \d\d:07:20 .*quit TERM'
                                     r'.*start confirmed by the app')
        self.assertEqual(self.deliver(), 'up to date (7760)')
        self.assertEqual(len(self.launches), 1)
        self.assertEqual(json.loads((self.settings.own_state / 'last-check.json').read_text())['installed'], 7760)

    def test_install_never_writes_into_the_running_inode(self):
        # 14.11 13:41: a QA instance on idunn, running from the managed AppImage
        # through its FUSE runtime, died with SIGBUS. Delivery is safe for such
        # processes only while it never writes into the file they run.
        self.open_window()
        held = os.open(self.image, os.O_RDONLY)          # what the AppImage runtime holds
        try:
            before = os.fstat(held)
            self.assertEqual(self.deliver(), 'installed 7760')
            after = os.fstat(held)
            self.assertEqual((after.st_ino, after.st_size, after.st_mtime_ns),
                             (before.st_ino, before.st_size, before.st_mtime_ns))
            self.assertGreaterEqual(after.st_nlink, 1)   # still linked as previous.AppImage
            self.assertEqual(os.pread(held, len(self.old), 0), self.old)
            self.assertNotEqual(os.stat(self.image).st_ino, before.st_ino)
            for stage in self.stages():                  # pruning only unlinks
                shutil.rmtree(stage)
            self.assertEqual(os.pread(held, len(self.old), 0), self.old)
        finally:
            os.close(held)

    def hold(self, text, age_days=0):
        path = self.settings.own_state / 'hold'
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
        written = time.time() - age_days * 86400
        os.utime(path, (written, written))

    def test_a_held_build_is_neither_closed_nor_replaced(self):
        later = (datetime.datetime.now().astimezone() + datetime.timedelta(days=3)).isoformat()
        self.open_window()
        for text in (later + '\nunmerged fixes\n', 'not a date\n', ''):
            with self.subTest(text=text):
                self.hold(text)
                self.assertRegex(self.deliver(), r'^held until ')
                self.assertEqual((self.image.read_bytes(), self.signals, self.launches), (self.old, [], []))
        self.assertEqual(self.log().count('build 7760 waits'), 1)
        (self.settings.own_state / 'hold').unlink()
        self.assertEqual(self.deliver(), 'installed 7760')

    def test_a_hold_set_while_the_prompt_is_open_keeps_the_app_open(self):
        self.open_window()
        self.on_wait = lambda: self.hold('')
        self.assertRegex(self.deliver(), r'^held until ')
        self.assertEqual((self.image.read_bytes(), self.signals, self.launches), (self.old, [], []))

    def test_a_hold_set_after_the_quit_reopens_the_shared_build(self):
        self.open_window()
        self.on_quit = lambda: self.hold('')
        self.assertRegex(self.deliver(), r'^held until ')
        self.assertEqual((self.image.read_bytes(), self.signals, self.launches), (self.old, [[51058]], [(self.old, None)]))
        self.assertEqual(self.stages(), [])
        self.assertIn('build 7760 waits', self.log())
        self.assertIn('reopened', self.log())

    def test_a_hold_set_before_the_locks_keeps_a_closed_app_closed(self):
        locks = D.install_locks

        def late(*args):
            self.hold('')
            return locks(*args)
        self.patch('install_locks', late)
        self.assertRegex(self.deliver(), r'^held until ')
        self.assertEqual((self.image.read_bytes(), self.launches, self.stages()), (self.old, [], []))

    def test_hold_deadline_forms(self):
        utc = datetime.datetime.now(datetime.timezone.utc)
        later = (utc + datetime.timedelta(days=3)).replace(microsecond=0, tzinfo=None).isoformat()
        for text, days in ((later + 'Z', 3), (later, 1)):       # without an offset: one day
            with self.subTest(text=text):
                self.hold(text)
                self.assertAlmostEqual((D.held(self.settings) - utc).total_seconds(), days * 86400, delta=60)

    def test_an_unreadable_hold_lasts_a_day(self):
        (self.settings.own_state / 'hold').mkdir(parents=True)
        self.assertRegex(self.deliver(), r'^held until ')
        self.assertEqual(self.image.read_bytes(), self.old)

    def test_a_hold_ends_by_itself(self):
        at = lambda days: (datetime.datetime.now().astimezone() + datetime.timedelta(days=days)).isoformat()
        for text, age in ((at(-1), 2), (at(30), 8), ('not a date', 2)):
            with self.subTest(text=text):
                self.hold(text, age)
                self.assertIsNone(D.held(self.settings))

    def test_closed_app_is_installed_but_not_started(self):
        self.assertEqual(self.deliver(), 'installed 7760')
        self.assertEqual((self.image.read_bytes(), self.launches, self.signals), (self.payload, [], []))
        self.assertIn('Okilum was not open, not started', self.log())

    def test_unpacked_active_record_is_private_on_first_and_later_deliveries(self):
        # #3910 F2: under the usual umask 0022 the record came out 0644, and
        # this script's own reader (like the launcher) refuses anything but an
        # owned 0600 record: the first apply failed after the AppImage was
        # already replaced, and every later delivery was refused.
        previous_umask = os.umask(0o022)
        self.addCleanup(os.umask, previous_umask)
        extracted = []

        def fake_unpack(image, stage):
            # --appimage-extract of a type-2 image: the runtime tree in the stage.
            build = json.loads((stage / 'expected.json').read_text())['build']
            runtime = stage / 'unpacked-next' / 'usr' / 'bin' / 'okilum'
            runtime.parent.mkdir(parents=True)
            runtime.write_text(f'#!/bin/sh\necho {build}\n', encoding='utf-8')
            runtime.chmod(0o755)
            extracted.append(build)
            return True
        self.patch('unpack_image_into_stage', fake_unpack)
        record = self.image.parent / '.unpacked-active'

        def type2(build):
            return b'\x7fELF' + b'\x00' * 4 + b'AI\x02' + f'\nbuild {build}\n'.encode() * 50

        self.publish(7760, type2(7760))
        self.assertEqual(self.deliver(), 'installed 7760')
        self.assertEqual(os.lstat(record).st_mode & 0o777, 0o600)
        self.assertEqual(record.read_text(), '7760\n')
        self.assertEqual(D.read_active_unpacked_build(self.image), 7760)

        self.publish(7761, type2(7761))
        self.assertEqual(self.deliver(), 'installed 7761')
        self.assertEqual(extracted, [7760, 7761])
        self.assertEqual(os.lstat(record).st_mode & 0o777, 0o600)
        self.assertEqual(D.read_active_unpacked_build(self.image), 7761)
        self.assertEqual(sorted(p.name for p in (self.image.parent / 'unpacked').iterdir()), ['7760', '7761'])
        stage, = (s for s in self.stages() if json.loads((s / 'expected.json').read_text())['build'] == 7761)
        previous = stage / 'previous-unpacked-build'
        self.assertEqual(os.lstat(previous).st_mode & 0o777, 0o600)
        self.assertEqual(previous.read_text(), '7760')
        self.assertNotIn('refused', self.log())

        # A failed start rolls back to the previous unpacked build, still private.
        release = json.loads((stage / 'expected.json').read_text())
        self.assertTrue(D.roll_back(self.settings, release, stage, 7760))
        self.assertEqual(os.lstat(record).st_mode & 0o777, 0o600)
        self.assertEqual(D.read_active_unpacked_build(self.image), 7760)
        self.assertEqual(self.image.read_bytes(), type2(7760))

    def record_events(self, exit_code=0):
        path = Path(self.dir, 'delivery events')
        hook = Path(self.dir, 'delivery hook')
        hook.write_text('#!/bin/sh\nprintf "%s %s\\n" "$2" "$3" >> "$1"\n'
                        f'exit {exit_code}\n')
        hook.chmod(0o755)
        self.settings.event_cmd = shlex.join([str(hook), str(path)])
        return lambda: path.read_text().splitlines()

    def test_closed_delivery_emits_events_even_when_the_hook_fails(self):
        for code, build in ((0, 7760), (42, 7761)):
            with self.subTest(code=code):
                self.publish(build, self.payload + str(build).encode())
                events = self.record_events(code)
                self.assertEqual(self.deliver(), f'installed {build}')
                self.assertEqual(events()[-2:], [f'ready {build}', f'installed {build}'])
        self.assertIn('warning: delivery event hook failed', self.settings.log.read_text())

    def test_closed_delivery_emits_failed_on_payload_verification_error(self):
        events = self.record_events()
        self.publish(7760, self.payload, provenance_sha='b' * 64)
        with self.assertRaises(D.Refused):
            self.deliver()
        self.assertEqual(events(), ['ready 7760', 'failed 7760'])

    def test_closed_app_installs_without_prompt_or_reopen(self):
        self.assertEqual(self.deliver(), 'installed 7760')
        self.assertEqual((self.prompts, self.signals, self.launches), ([], [], []))
        self.assertEqual(self.image.read_bytes(), self.payload)

    def test_install_consent_keeps_prompt_open_during_graceful_quit_and_reopen(self):
        self.open_window()
        kernel = self.real_quit()
        launch = D.launch

        def reopen(*args, **kwargs):
            self.assertTrue(self.prompt_open)
            self.assertEqual(kernel.sent, [(51058, signal.SIGTERM)])
            return launch(*args, **kwargs)

        self.patch('launch', reopen)
        self.assertEqual(self.deliver(), 'installed 7760')
        self.assertEqual(self.prompts, [(7760, 15)])
        self.assertFalse(self.prompt_open)
        self.assertEqual(len(self.launches), 1)

    def test_later_suppresses_same_build_for_one_hour_or_until_app_closes(self):
        events = self.record_events()
        self.open_window()
        self.choice = 'later'
        before = D.now()
        self.assertEqual(self.deliver(), 'deferred by user')
        until = D.deferred_until(self.settings, 7760)
        self.assertIsNotNone(until)
        self.assertAlmostEqual((until - before).total_seconds(), 3600, delta=10)
        self.assertEqual(self.deliver(), 'deferred while Okilum is open')
        self.assertEqual(events(), ['ready 7760', 'prompt 7760', 'deferred 7760'])
        self.assertEqual((self.prompts, self.signals, self.launches), ([(7760, 15)], [], []))
        self.assertEqual(self.image.read_bytes(), self.old)
        self.proc.exit(51058)
        self.assertEqual(self.deliver(), 'installed 7760')
        self.assertEqual((self.prompts, self.signals, self.launches), ([(7760, 15)], [], []))
        self.assertFalse((self.settings.own_state / 'deferred-7760').exists())

    def test_cancel_defer_expires_after_one_hour_and_reoffers(self):
        events = self.record_events()
        self.open_window()
        self.choice = 'later'
        self.assertEqual(self.deliver(), 'deferred by user')
        self.assertEqual(self.deliver(), 'deferred while Okilum is open')
        # Simulate the 1-hour defer deadline expiring.
        expired = (D.now() - datetime.timedelta(seconds=5)).isoformat(timespec='seconds')
        (self.settings.own_state / 'deferred-7760').write_text(expired + '\n')
        self.choice = 'install'
        self.assertEqual(self.deliver(), 'installed 7760')
        self.assertEqual(self.prompts, [(7760, 15), (7760, 15)])
        self.assertEqual(events(), ['ready 7760', 'prompt 7760', 'deferred 7760',
                                    'ready 7760', 'prompt 7760', 'installed 7760'])

    def test_countdown_expiry_auto_installs_without_click(self):
        events = self.record_events()
        self.open_window()
        self.choice = 'install'
        self.assertEqual(self.deliver(), 'installed 7760')
        self.assertEqual(self.prompts, [(7760, 15)])
        self.assertEqual(self.signals, [[51058]])
        self.assertEqual(len(self.launches), 1)
        self.assertEqual(self.image.read_bytes(), self.payload)
        self.assertEqual(events(), ['ready 7760', 'prompt 7760', 'installed 7760'])

    def test_screen_locked_installs_immediately_without_prompt(self):
        events = self.record_events()
        self.open_window()
        self.settings.screen_locked_override = '1'
        self.assertEqual(self.deliver(), 'installed 7760')
        self.assertEqual(self.prompts, [])
        self.assertEqual(self.signals, [[51058]])
        self.assertEqual(len(self.launches), 1)
        self.assertEqual(self.image.read_bytes(), self.payload)
        self.assertEqual(events(), ['ready 7760', 'installed 7760'])
        self.assertIn('screen is locked', self.log())

    def unlock_during_download(self, then=None):
        """Lock the screen now and unlock it while the payload downloads."""
        self.settings.screen_locked_override = '1'
        download = D.download_payload

        def unlocking(*args):
            payload = download(*args)
            self.settings.screen_locked_override = '0'
            if then:
                then()
            return payload

        self.patch('download_payload', unlocking)

    def test_unlock_during_download_shows_countdown_before_quit(self):
        events = self.record_events()
        self.open_window()
        self.unlock_during_download()
        self.on_wait = lambda: self.assertEqual(self.signals, [])
        self.assertEqual(self.deliver(), 'installed 7760')
        self.assertEqual(self.prompts, [(7760, 15)])
        self.assertEqual(self.signals, [[51058]])
        self.assertEqual(len(self.launches), 1)
        self.assertEqual(self.image.read_bytes(), self.payload)
        self.assertEqual(events(), ['ready 7760', 'prompt 7760', 'installed 7760'])

    def test_unlock_during_download_cancel_defers_without_quit(self):
        events = self.record_events()
        self.open_window()
        self.unlock_during_download()
        self.choice = 'later'
        before = D.now()
        self.assertEqual(self.deliver(), 'deferred by user')
        self.assertEqual(self.prompts, [(7760, 15)])
        self.assertEqual((self.signals, self.launches), ([], []))
        self.assertEqual(self.image.read_bytes(), self.old)
        until = D.deferred_until(self.settings, 7760)
        self.assertAlmostEqual((until - before).total_seconds(), 3600, delta=10)
        self.assertEqual(events(), ['ready 7760', 'prompt 7760', 'deferred 7760'])

    def test_unlock_during_download_prompt_failure_still_installs(self):
        events = self.record_events()
        self.open_window()
        self.unlock_during_download()
        attempts = []

        def broken_prompt(build, countdown=15):
            attempts.append(build)
            raise OSError('no compositor')

        self.patch('open_prompt', broken_prompt)
        self.assertEqual(self.deliver(), 'installed 7760')
        self.assertEqual(attempts, [7760])
        self.assertEqual(self.signals, [[51058]])
        self.assertIn('prompt failed to start (no compositor)', self.log())
        self.assertEqual(events(), ['ready 7760', 'installed 7760'])

    def test_unlock_and_close_during_download_installs_without_prompt(self):
        events = self.record_events()
        self.open_window()
        self.unlock_during_download(then=lambda: self.proc.exit(51058))
        self.assertEqual(self.deliver(), 'installed 7760')
        self.assertEqual((self.prompts, self.signals, self.launches), ([], [], []))
        self.assertEqual(events(), ['ready 7760', 'installed 7760'])

    def test_screen_locked_install_failure_emits_failed_without_prompt(self):
        events = self.record_events()
        self.open_window()
        self.settings.screen_locked_override = '1'
        self.publish(7760, self.payload, provenance_sha='b' * 64)
        self.assertEqual(self.deliver(), 'install failed')
        self.assertEqual(self.prompts, [])
        self.assertEqual(self.errors_shown, 0)
        self.assertEqual(self.image.read_bytes(), self.old)
        self.assertEqual(events(), ['ready 7760', 'failed 7760'])

    def test_screen_locked_detection_mechanisms(self):
        # Explicit override
        self.settings.screen_locked_override = '1'
        self.assertTrue(D.screen_locked(self.settings, proc=str(self.proc.root)))
        self.settings.screen_locked_override = '0'
        self.assertFalse(D.screen_locked(self.settings, proc=str(self.proc.root)))
        self.settings.screen_locked_override = ''

        # Hook command override
        self.settings.lock_check_cmd = f'{sys.executable} -c "import sys; sys.exit(0)"'
        self.assertTrue(D.screen_locked(self.settings, proc=str(self.proc.root)))
        self.settings.lock_check_cmd = f'{sys.executable} -c "import sys; sys.exit(1)"'
        self.assertFalse(D.screen_locked(self.settings, proc=str(self.proc.root)))
        self.settings.lock_check_cmd = ''

        # Hyprland monitors solitaryBlockedBy LOCK
        self.settings.hyprland_signature = 'test-sig'
        with patch.object(subprocess, 'run') as mock_run:
            mock_run.return_value = subprocess.CompletedProcess(
                ['hyprctl'], 0, json.dumps([{'name': 'eDP-1', 'solitaryBlockedBy': ['LOCK']}]), '')
            self.assertTrue(D.screen_locked(self.settings, proc=str(self.proc.root)))
            mock_run.return_value = subprocess.CompletedProcess(
                ['hyprctl'], 0, json.dumps([{'name': 'eDP-1', 'solitaryBlockedBy': ['WINDOWED']}]), '')
            self.assertFalse(D.screen_locked(self.settings, proc=str(self.proc.root)))
        self.settings.hyprland_signature = ''

        # loginctl LockedHint
        self.settings.xdg_session_id = '3'
        with patch.object(subprocess, 'run') as mock_run:
            mock_run.return_value = subprocess.CompletedProcess(['loginctl'], 0, 'yes\n', '')
            self.assertTrue(D.screen_locked(self.settings, proc=str(self.proc.root)))
            mock_run.return_value = subprocess.CompletedProcess(['loginctl'], 0, 'no\n', '')
            self.assertFalse(D.screen_locked(self.settings, proc=str(self.proc.root)))
        self.settings.xdg_session_id = ''

        # Locker process in /proc
        self.proc.add(90001, '/usr/bin/hyprlock', '/dev/null', '')
        self.assertTrue(D.screen_locked(self.settings, proc=str(self.proc.root)))
        self.proc.state(90001, 'Z')
        self.assertFalse(D.screen_locked(self.settings, proc=str(self.proc.root)))

    def test_later_allows_a_newer_offer(self):
        self.open_window()
        self.choice = 'later'
        self.assertEqual(self.deliver(), 'deferred by user')
        self.publish(7761, self.payload + b'#')
        self.assertEqual(self.deliver(), 'deferred by user')
        self.assertEqual((self.prompts, self.signals, self.launches), ([(7760, 15), (7761, 15)], [], []))

    def test_app_closes_during_prompt(self):
        self.open_window()
        self.on_wait = lambda: self.proc.exit(51058)
        apply = D.apply

        def apply_without_prompt(*args):
            self.assertFalse(self.prompt_open)
            return apply(*args)

        self.patch('apply', apply_without_prompt)
        self.assertEqual(self.deliver(), 'installed 7760')
        self.assertEqual((self.prompts, self.signals, self.launches), ([(7760, 15)], [], []))

    def test_unavailable_prompt_logs_reason_and_auto_installs(self):
        events = self.record_events()
        self.open_window()
        self.choice = 'unavailable'
        self.assertEqual(self.deliver(), 'installed 7760')
        self.assertEqual((self.image.read_bytes(), self.signals, len(self.launches)),
                         (self.payload, [[51058]], 1))
        self.assertIn('prompt unavailable; installing build 7760 immediately', self.log())
        self.assertEqual(events(), ['ready 7760', 'prompt 7760', 'installed 7760'])
        self.assertFalse(self.prompt_open)

    def test_prompt_holds_the_run_lock(self):
        self.open_window()
        self.choice = 'later'

        def check_overlap():
            with D.single_run(self.settings) as overlapping:
                self.assertFalse(overlapping)

        self.on_wait = check_overlap
        with D.single_run(self.settings) as mine:
            self.assertTrue(mine)
            self.assertEqual(self.deliver(), 'deferred by user')
        self.assertEqual(self.prompts, [(7760, 15)])

    def test_prompt_spawn_failure_logs_reason_and_auto_installs(self):
        events = self.record_events()
        self.open_window()

        def unavailable(build, **_):
            raise FileNotFoundError('prompt command')

        self.patch('open_prompt', unavailable)
        self.assertEqual(self.deliver(), 'installed 7760')
        self.assertEqual((self.image.read_bytes(), self.signals, len(self.launches)),
                         (self.payload, [[51058]], 1))
        self.assertIn('prompt failed to start (prompt command); installing build 7760 immediately', self.log())
        self.assertEqual(events(), ['ready 7760', 'installed 7760'])

    def test_crashed_prompt_logs_stderr_tail_and_auto_installs(self):
        events = self.record_events()
        self.open_window()
        real_open = self.patches['open_prompt']
        real_wait = self.patches['wait_for_prompt']
        crash_cmd = [sys.executable, '-c',
                     'import sys; sys.stdin.buffer.readline(); '
                     'sys.stderr.write("Vulkan/MESA startup warning\\n" * 32); '
                     'sys.stderr.write("cannot open wayland display\\n"); sys.exit(1)']
        self.patch('open_prompt', lambda build, countdown=15: real_open(build, command=crash_cmd, countdown=countdown))
        self.patch('wait_for_prompt', real_wait)
        self.assertEqual(self.deliver(), 'installed 7760')
        self.assertEqual(self.image.read_bytes(), self.payload)
        self.assertIn('exit 1', self.log())
        self.assertIn('cannot open wayland display', self.log())
        self.assertEqual(events(), ['ready 7760', 'installed 7760'])

    def test_hung_prompt_before_shown_times_out_kills_child_logs_and_installs(self):
        self.open_window()
        self.settings.prompt_show_timeout = 0.15
        real_open = self.patches['open_prompt']
        real_wait = self.patches['wait_for_prompt']
        children = []
        hang_cmd = [sys.executable, '-c', 'import time; time.sleep(30)']

        @contextlib.contextmanager
        def open_hung(build, countdown=15):
            with real_open(build, command=hang_cmd, countdown=countdown) as child:
                children.append(child)
                yield child

        self.patch('open_prompt', open_hung)
        self.patch('wait_for_prompt', real_wait)
        self.assertEqual(self.deliver(), 'installed 7760')
        self.assertEqual(self.image.read_bytes(), self.payload)
        self.assertIsNotNone(children[0].poll())
        self.assertIn('prompt did not show within', self.log())

    def test_hung_prompt_after_shown_times_out_kills_child_logs_and_installs(self):
        self.open_window()
        self.settings.countdown_seconds = 0.1
        self.settings.prompt_margin_seconds = 0.1
        self.settings.prompt_show_timeout = 2.0
        real_open = self.patches['open_prompt']
        real_wait = self.patches['wait_for_prompt']
        children = []
        hang_cmd = [sys.executable, '-c', 'import sys, time; sys.stdin.readline(); print("shown", flush=True); time.sleep(30)']

        @contextlib.contextmanager
        def open_hung(build, countdown=15):
            with real_open(build, command=hang_cmd, countdown=countdown) as child:
                children.append(child)
                yield child

        self.patch('open_prompt', open_hung)
        self.patch('wait_for_prompt', real_wait)
        self.assertEqual(self.deliver(), 'installed 7760')
        self.assertEqual(self.image.read_bytes(), self.payload)
        self.assertIsNotNone(children[0].poll())
        self.assertIn('prompt hung after countdown', self.log())

    def test_corrupted_far_future_defer_timestamp_is_capped_by_mtime(self):
        self.settings.own_state.mkdir(parents=True, exist_ok=True)
        path = self.settings.own_state / 'deferred-7760'
        path.write_text('2099-01-01T00:00:00+00:00\n')
        until = D.deferred_until(self.settings, 7760)
        self.assertIsNotNone(until)
        self.assertAlmostEqual((until - D.now()).total_seconds(), 3600, delta=15)
        old_mtime = time.time() - 7200
        os.utime(path, (old_mtime, old_mtime))
        self.assertIsNone(D.deferred_until(self.settings, 7760))
        self.assertFalse(path.exists())

    def test_error_prompt_timeout_logs_and_exits_cleanly(self):
        self.open_window()
        self.publish(7760, self.payload, provenance_sha='b' * 64)
        self.error_choices = ['timeout-response']
        self.assertEqual(self.deliver(), 'install failed')
        self.assertIn('error prompt timed out', self.log())
        self.assertFalse(self.prompt_open)

    def test_install_without_owner_marker_records_the_build(self):
        # #3248: muninn's managed AppImage had no .appimage-owner (its launch never
        # adopted it), so a delivery left no .appimage-build and the build unknown.
        (self.image.parent / '.appimage-owner').unlink()
        (self.image.parent / '.appimage-build').unlink()
        self.assertEqual(self.deliver(), 'installed 7760')
        self.assertEqual(self.image.read_bytes(), self.payload)
        self.assertEqual(D.recorded_build(self.image), 7760)
        self.assertFalse((self.image.parent / '.appimage-owner').exists())
        self.assertEqual(self.deliver(), 'up to date (7760)')

    def test_failed_start_rolls_back_reopens_and_gives_up_after_two(self):
        self.open_window()
        self.app_confirms, self.app_runs = False, False
        self.assertEqual(self.deliver(), 'rolled back')
        self.assertEqual(self.image.read_bytes(), self.old)
        self.assertEqual(D.recorded_build(self.image), 7746)
        self.assertEqual([(c == self.payload, r is not None) for c, r in self.launches], [(True, True), (False, False)])
        self.assertIn('previous AppImage restored, reopened', self.log())
        self.open_window()
        self.assertEqual(self.deliver(), 'rolled back')
        self.assertEqual(self.deliver(), 'gave up on this build')
        self.assertEqual(len(self.launches), 4)
        self.publish(7761, self.payload + b'#')
        self.open_window()
        self.app_confirms, self.app_runs = True, True
        self.assertEqual(self.deliver(), 'installed 7761')
        self.assertEqual(sorted(p.name for p in self.settings.own_state.glob('*-*')), ['last-check.json', 'last-log-line'])

    def test_unconfirmed_start_keeps_the_new_build(self):
        self.open_window()
        self.app_confirms = False
        self.assertEqual(self.deliver(), 'unconfirmed')
        self.assertEqual(self.image.read_bytes(), self.payload)
        self.assertIn('no start confirmation', self.log())

    def test_bad_payload_offers_retry_before_quitting(self):
        self.open_window()
        self.publish(7760, self.payload, provenance_sha='b' * 64)
        self.assertEqual(self.deliver(), 'install failed')
        self.assertEqual(self.errors_shown, 1)
        self.assertEqual((self.image.read_bytes(), self.signals, self.launches), (self.old, [], []))

    def test_retry_rechecks_payload_and_installs_in_the_same_prompt(self):
        events = self.record_events()
        self.open_window()
        self.error_choices = ['retry']
        download = D.download_payload
        attempts = []

        def fail_once(settings, release):
            attempts.append(self.prompt_open)
            if len(attempts) == 1:
                raise OSError('simulated network failure')
            return download(settings, release)

        self.patch('download_payload', fail_once)
        self.assertEqual(self.deliver(), 'installed 7760')
        self.assertEqual(events(), ['ready 7760', 'prompt 7760', 'failed 7760', 'installed 7760'])
        self.assertEqual(attempts, [True, True])
        self.assertEqual((self.prompts, self.errors_shown, self.signals), ([(7760, 15)], 1, [[51058]]))

    def test_later_after_install_failure_defers_and_reopens_the_old_build(self):
        self.open_window()
        self.error_choices = ['later']
        os.symlink('/nonexistent', self.image.parent / '.Okilum.AppImage.update-lock')
        self.assertEqual(self.deliver(), 'deferred by user')
        self.assertEqual(self.image.read_bytes(), self.old)
        self.assertEqual(self.launches, [(self.old, None)])
        self.assertIsNotNone(D.deferred_until(self.settings, 7760))
        self.open_window()
        self.assertEqual(self.deliver(), 'deferred while Okilum is open')
        self.assertEqual((self.prompts, self.errors_shown), ([(7760, 15)], 1))

    def real_quit(self, **kernel):
        D.quit_app = self.patches['quit_app']           # the real one; restore() keeps the original
        return Kernel(self, self.proc, **kernel)

    def test_window_that_ignores_term_keeps_running_and_nothing_is_installed(self):
        self.open_window()
        kernel = self.real_quit(on_term='ignore')
        self.settings.term_wait = 0.2
        self.assertEqual(self.deliver(), 'Okilum did not quit')
        self.assertEqual(self.deliver(), 'Okilum did not quit')
        self.assertEqual(kernel.sent, [(51058, signal.SIGTERM)] * 2)
        self.assertEqual((self.image.read_bytes(), self.launches), (self.old, []))
        self.assertEqual(self.log().count('never killed'), 1)

    def newer_in_app_update(self):
        self.image.write_bytes(b'in-app 7761')
        self.image.chmod(0o755)
        D.write_build(self.image, 7761, self.image)

    def test_in_app_update_during_the_quit_is_not_downgraded(self):
        # Review P1 (15760a27): re-check under both locks right before installing.
        self.open_window()
        self.on_quit = self.newer_in_app_update
        self.assertEqual(self.deliver(), 'up to date (7761)')
        self.assertEqual(self.image.read_bytes(), b'in-app 7761')
        self.assertEqual(D.recorded_build(self.image), 7761)
        self.assertEqual(self.launches, [(b'in-app 7761', None)])   # reopened unchanged
        self.assertIn('build 7760 not installed: build 7761 is already installed, reopened', self.log())
        self.assertEqual(self.stages(), [])

    def test_newer_build_after_the_first_check_is_kept_with_the_app_closed(self):
        original = self.patches.setdefault('download_payload', D.download_payload)

        def download_then_update(settings, release):
            payload = original(settings, release)
            self.newer_in_app_update()                   # lands before the locks are taken
            return payload
        D.download_payload = download_then_update
        self.assertEqual(self.deliver(), 'up to date (7761)')
        self.assertEqual((self.image.read_bytes(), self.launches), (b'in-app 7761', []))

    def test_in_app_update_while_the_prompt_is_open_skips_the_quit(self):
        self.open_window()
        self.on_wait = self.newer_in_app_update
        self.assertEqual(self.deliver(), 'up to date (7761)')
        self.assertEqual((self.signals, self.launches, self.image.read_bytes()), ([], [], b'in-app 7761'))

    def test_restart_during_the_quit_installs_nothing(self):
        self.open_window()
        self.real_quit(on_open=lambda pid: self.proc.state(pid, 'S', start=999))
        self.assertEqual(self.deliver(), 'Okilum changed')
        self.assertEqual((self.image.read_bytes(), self.launches), (self.old, []))
        self.assertIn('Okilum restarted while it was being quit; nothing sent', self.log())

    def test_window_reopened_after_the_quit_is_not_installed_under(self):
        self.open_window()
        self.on_quit = lambda: self.proc.add(61000, '/tmp/z/usr/bin/okilum',
                                             str(self.settings.app_state / D.INSTANCE_LOCK), str(self.image), start=5)
        self.assertEqual(self.deliver(), 'Okilum running')
        self.assertEqual((self.image.read_bytes(), self.launches), (self.old, []))
        self.assertIn('is running again; not installed under it', self.log())

    def test_held_updater_lock_is_respected(self):
        import fcntl
        self.settings.lock_wait = 0.5
        fd = os.open(self.image.parent / '.Okilum.AppImage.update-lock', os.O_RDWR | os.O_CREAT, 0o600)
        fcntl.flock(fd, fcntl.LOCK_EX)
        try:
            with self.assertRaises(D.Refused):
                self.deliver()
        finally:
            os.close(fd)
        self.assertEqual(self.image.read_bytes(), self.old)

    def test_unknown_record_with_same_bytes_counts_as_installed(self):
        self.image.write_bytes(self.payload)
        self.assertEqual(self.deliver(), 'up to date (7760)')

    def test_stages_are_pruned_like_the_updater(self):
        parent = self.image.parent
        made = []
        for index, kind in enumerate(['completed', 'completed', 'previous.AppImage', 'previous.AppImage', 'new.AppImage']):
            stage = D.create_stage(self.image)
            (stage / kind).write_text('x')
            os.utime(stage / kind, ns=(index * 10**9, index * 10**9))
            os.utime(stage, ns=(index * 10**9, index * 10**9))
            made.append(stage)
        other_stage = D.create_stage(parent / 'Other.AppImage')
        (other_stage / 'new.AppImage').write_text('other')
        legacy_stage = parent / '.okilum-update-legacy'
        legacy_stage.mkdir(mode=0o700)
        (legacy_stage / 'previous.AppImage').write_text('legacy')
        D.prune_stages(self.image)
        self.assertEqual(sorted(self.stages()), sorted([made[1], made[3], other_stage, legacy_stage]))
        self.assertEqual((other_stage / 'new.AppImage').read_text(), 'other')
        self.assertEqual((legacy_stage / 'previous.AppImage').read_text(), 'legacy')

    def test_recover_interrupted_ignores_other_and_unproven_stages(self):
        parent = self.image.parent
        owned = D.create_stage(self.image)
        os.link(self.image, owned / 'previous.AppImage')
        other = parent / 'Other.AppImage'
        other.write_bytes(b'other')
        other_stage = D.create_stage(other)
        os.link(other, other_stage / 'previous.AppImage')
        legacy = parent / '.okilum-update-legacy'
        legacy.mkdir(mode=0o700)
        os.link(self.image, legacy / 'previous.AppImage')
        D.recover_interrupted(self.image)
        self.assertFalse((owned / 'previous.AppImage').exists())
        self.assertTrue((other_stage / 'previous.AppImage').exists())
        self.assertTrue((legacy / 'previous.AppImage').exists())


class Locks(unittest.TestCase):
    """Re-review P2 (ea19f7d8): holding .install-lock while waiting for the update
    lock deadlocks with APPLY, which holds the update lock until the new GUI has
    started, and that start takes .install-lock."""

    def test_no_cycle_with_the_apply_helper(self):
        import fcntl
        with tempfile.TemporaryDirectory() as directory:
            image = Path(directory, 'Okilum.AppImage')
            image.write_bytes(b'x')
            update = os.open(Path(directory, '.Okilum.AppImage.update-lock'), os.O_RDWR | os.O_CREAT, 0o600)
            fcntl.flock(update, fcntl.LOCK_EX)
            started = threading.Event()

            def apply_helper():
                # The GUI APPLY waits for: it needs .install-lock, then APPLY ends.
                install = os.open(Path(directory, '.install-lock'), os.O_RDWR | os.O_CREAT, 0o644)
                try:
                    time.sleep(0.3)                      # the script takes .install-lock first
                    deadline = time.monotonic() + 5
                    while time.monotonic() < deadline:
                        try:
                            fcntl.flock(install, fcntl.LOCK_EX | fcntl.LOCK_NB)
                            started.set()
                            break
                        except BlockingIOError:
                            time.sleep(0.05)
                finally:
                    os.close(install)
                    os.close(update)
            helper = threading.Thread(target=apply_helper)
            helper.start()
            try:
                with D.install_locks(image, 4):          # ea19f7d8: Refused after 4 s
                    pass
            finally:
                helper.join()
            self.assertTrue(started.is_set())


class Log(unittest.TestCase):
    def test_repeated_lines_once_and_rotation(self):
        # Re-review P2 (ea19f7d8): the same refusal was appended on every tick.
        with tempfile.TemporaryDirectory() as home, contextlib.redirect_stdout(open(os.devnull, 'w')) as quiet, quiet:
            settings = D.Settings({'HOME': home, 'OKILUM_DELIVER_LOG_BYTES': '400'})
            for _ in range(3):
                D.log_line(settings, 'refused: an Okilum install or update holds its lock')
            self.assertEqual(settings.log.read_text().count('refused:'), 1)
            D.log_line(settings, 'installed build 7761')
            D.log_line(settings, 'refused: an Okilum install or update holds its lock')
            self.assertEqual(settings.log.read_text().count('refused:'), 2)
            for index in range(20):
                D.log_line(settings, f'installed build {7800 + index} · ' + 'x' * 40)
            old = settings.log.with_name('okilum-deliver.log.1')
            self.assertTrue(old.is_file())
            self.assertLessEqual(settings.log.stat().st_size, 400)
            self.assertLessEqual(old.stat().st_size, 400)
            self.assertEqual(sorted(p.name for p in settings.log.parent.glob('okilum-deliver.log*')),
                             ['okilum-deliver.log', 'okilum-deliver.log.1'])
            self.assertIn('installed build 7819', settings.log.read_text())


class Units(unittest.TestCase):
    def test_units_run_the_installed_script_in_the_session(self):
        service = (ROOT / 'scripts/dev/systemd/okilum-beta-deliver.service').read_text()
        timer = (ROOT / 'scripts/dev/systemd/okilum-beta-deliver.timer').read_text()
        self.assertIn('ExecStart=/usr/bin/python3 -I %h/.local/bin/okilum-beta-deliver', service)
        self.assertIn('Type=oneshot', service)
        self.assertIn('PartOf=graphical-session.target', service)
        self.assertIn('WantedBy=graphical-session.target', timer)
        self.assertIn('OnUnitInactiveSec=150s', timer)
        self.assertIn('TimeoutStartSec=infinity', service)

    def test_launch_command(self):
        calls = []

        def run(command, **_):
            calls.append(command)
            return subprocess.CompletedProcess(command, 0, '', '')
        unit = D.launch(Path('/h/Okilum.AppImage'), receipt='/h/.okilum-update-x', run=run, suffix='1')
        self.assertEqual(unit, 'app-okilum-beta-deliver-1.service')
        command = calls[0]
        self.assertEqual(command[:3], ['systemd-run', '--user', '--quiet'])
        self.assertIn('app-graphical.slice', command)
        # #3077: the unit must outlive Okilum's main process, or in-app
        # Restart now loses its update helper together with the unit.
        self.assertEqual(command[command.index('ExitType=cgroup') - 1], '--property')
        self.assertIn('OKILUM_APPIMAGE_UPDATE_RECEIPT=/h/.okilum-update-x', command)
        unset = next(part for part in command if part.startswith('UnsetEnvironment='))
        # systemd applies UnsetEnvironment= after --setenv (14.11 on idunn: the
        # receipt vanished and the new build could not confirm its start).
        self.assertNotIn('OKILUM_APPIMAGE_UPDATE_RECEIPT', unset)
        self.assertIn('APPIMAGE', unset.split('=', 1)[1].split())
        self.assertEqual(command[-2:], ['--', '/h/Okilum.AppImage'])
        D.launch(Path('/h/Okilum.AppImage'), run=run, suffix='2')
        self.assertFalse(any('RECEIPT=/' in part for part in calls[1]))
        unset = next(part for part in calls[1] if part.startswith('UnsetEnvironment='))
        self.assertIn('OKILUM_APPIMAGE_UPDATE_RECEIPT', unset)


class UnpackedHelpers(unittest.TestCase):
    def test_type2_appimage_header(self):
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            real = root / 'real.AppImage'
            real.write_bytes(b'\x7fELF' + b'\x00' * 4 + b'AI\x02')
            self.assertTrue(D.looks_like_type2_appimage(real))
            fake = root / 'fake.AppImage'
            fake.write_bytes(b'AI\x02')
            self.assertFalse(D.looks_like_type2_appimage(fake))

    def test_promote_squashfs_extract(self):
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch) / 'next'
            runtime = root / 'squashfs-root' / 'usr' / 'bin' / 'okilum'
            runtime.parent.mkdir(parents=True)
            runtime.write_text('#!/bin/sh\n', encoding='utf-8')
            runtime.chmod(0o755)
            self.assertTrue(D.promote_squashfs_extract(root))
            self.assertTrue((root / 'usr' / 'bin' / 'okilum').is_file())

    def test_activate_unpacked_from_stage_seals_tree(self):
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            share = root / 'okilum'
            share.mkdir()
            image = share / 'Okilum.AppImage'
            image.write_bytes(b'image')
            stage = root / 'stage'
            src = stage / 'unpacked-next'
            runtime = src / 'usr' / 'bin' / 'okilum'
            lib = src / 'usr' / 'lib' / 'libsample.so'
            helper = src / 'usr' / 'lib' / 'okilum' / 'helper'
            hidden = src / 'usr' / 'bin' / '.hidden'
            for path, data in [
                (runtime, b'#!/bin/sh\n'),
                (lib, b'library'),
                (helper, b'helper'),
                (hidden, b'dot'),
            ]:
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(data)
            runtime.chmod(0o755)
            os.symlink('usr/bin/okilum', src / 'AppRun')
            self.assertTrue(D.activate_unpacked_from_stage(image, 8899, stage))
            tree = share / 'unpacked' / '8899'
            proof = tree / '.okilum-tree'
            self.assertTrue(proof.is_file())
            self.assertEqual(os.lstat(proof).st_mode & 0o777, 0o600)
            link_len = len('usr/bin/okilum')
            expected_start = (2, len(b'#!/bin/sh\n') + len(b'library'))
            expected_all = (5, len(b'#!/bin/sh\n') + len(b'library') + len(b'helper') + len(b'dot') + link_len)
            self.assertEqual(
                proof.read_text(encoding='utf-8'),
                f'8899 {expected_start[0]} {expected_start[1]}\n{expected_all[0]} {expected_all[1]}\n',
            )
            self.assertEqual((share / '.unpacked-active').read_text(encoding='utf-8'), '8899\n')

    def test_apply_rolls_back_on_every_oserror_after_image_replace(self):
        import errno
        from unittest import mock

        for point in (
            'first_image_sync',
            'unpack',
            'seal',
            'rename',
            'fsync_dest',
            'fsync_parent',
            'write_active',
            'post_select_sync',
            'persistent_post_select_sync',
            'persistent_post_select_with_stale_receipt',
        ):
            with self.subTest(point=point), tempfile.TemporaryDirectory() as scratch:
                root = Path(scratch)
                share = root / 'okilum'
                share.mkdir()
                image = share / 'Okilum.AppImage'
                old_bytes = b'\x7fELF' + b'\x00' * 4 + b'AI\x02' + b'old-payload'
                image.write_bytes(old_bytes)
                image.chmod(0o755)
                prev_runtime = share / 'unpacked' / '8898' / 'usr' / 'bin' / 'okilum'
                prev_runtime.parent.mkdir(parents=True)
                prev_runtime.write_bytes(b'#!/bin/sh\n')
                prev_runtime.chmod(0o755)
                stale_receipt = point == 'persistent_post_select_with_stale_receipt'
                D.write_private_atomic(share / '.unpacked-active', '8899\n' if stale_receipt else '8898\n')

                new_bytes = b'\x7fELF' + b'\x00' * 4 + b'AI\x02' + b'new-payload'
                new_file = root / 'new.AppImage'
                new_file.write_bytes(new_bytes)
                sig_file = root / 'payload.sig'
                sig_file.write_bytes(b'sig')
                prov_file = root / 'provenance.json'
                prov_file.write_bytes(b'{}')
                release = {'build': 8899, 'sha256': D.sha256(new_file)}
                settings = mock.Mock(image=image)

                def fake_unpack(_img, st):
                    if point == 'unpack':
                        raise OSError(errno.ENOSPC, 'unpack full')
                    nxt = st / 'unpacked-next' / 'usr' / 'bin' / 'okilum'
                    nxt.parent.mkdir(parents=True, exist_ok=True)
                    nxt.write_bytes(b'#!/bin/sh\n')
                    nxt.chmod(0o755)
                    return True

                real_fsync_dir = D.fsync_dir
                real_write_private = D.write_private_atomic
                real_rename = Path.rename
                dest_tree = share / 'unpacked' / '8899'
                unpacked_dir = share / 'unpacked'
                failed_once = {'done': False}

                def flaky_fsync_dir(path):
                    if point == 'fsync_dest' and path == dest_tree and not failed_once['done']:
                        failed_once['done'] = True
                        raise OSError(errno.EIO, 'fsync dest failed')
                    if point == 'fsync_parent' and path == unpacked_dir and not failed_once['done']:
                        failed_once['done'] = True
                        raise OSError(errno.EIO, 'fsync parent failed')
                    if path == share and (
                        (point == 'first_image_sync' and (failed_once['done'] or image.read_bytes() == new_bytes))
                        or (point.startswith('persistent_post_select') and (
                            failed_once['done'] or (
                                dest_tree.exists() and D.read_active_unpacked_build(image) == 8899
                            )
                        ))
                    ):
                        failed_once['done'] = True
                        raise OSError(errno.EIO, 'image directory sync failed')
                    return real_fsync_dir(path)

                def flaky_write_private(path, text):
                    if path == share / '.unpacked-active' and text == '8899\n' and not failed_once['done']:
                        if point == 'write_active':
                            failed_once['done'] = True
                            raise OSError(errno.ENOSPC, 'active record full')
                        if point == 'post_select_sync':
                            failed_once['done'] = True
                            real_write_private(path, text)
                            raise OSError(errno.EIO, 'post-select sync failed')
                    return real_write_private(path, text)

                def flaky_rename(self_path, target):
                    if point == 'rename' and target == dest_tree and not failed_once['done']:
                        failed_once['done'] = True
                        raise OSError(errno.EIO, 'rename failed')
                    return real_rename(self_path, target)

                patches = [
                    mock.patch.object(D, 'unpack_image_into_stage', side_effect=fake_unpack),
                    mock.patch.object(D, 'fsync_dir', side_effect=flaky_fsync_dir),
                    mock.patch.object(D, 'write_private_atomic', side_effect=flaky_write_private),
                    mock.patch.object(Path, 'rename', autospec=True, side_effect=flaky_rename),
                ]
                if point == 'seal':
                    patches.append(
                        mock.patch.object(D, 'seal_unpacked_tree', side_effect=OSError(errno.ENOSPC, 'seal full'))
                    )
                with contextlib.ExitStack() as stack:
                    for p in patches:
                        stack.enter_context(p)
                    with self.assertRaises(D.Refused) as ctx:
                        D.apply(settings, release, (new_file, sig_file, prov_file))
                self.assertIn('restored previous AppImage', str(ctx.exception))
                if point == 'first_image_sync' or point.startswith('persistent_post_select'):
                    self.assertIn('rollback errors:', str(ctx.exception))
                    self.assertIn('install directory sync', str(ctx.exception))
                self.assertEqual(image.read_bytes(), old_bytes)
                self.assertEqual(D.read_active_unpacked_build(image), None if stale_receipt else 8898)

    def test_restore_without_previous_clears_active(self):
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            share = root / 'okilum'
            share.mkdir()
            image = share / 'Okilum.AppImage'
            image.write_bytes(b'image')
            D.atomic_write(image.parent / '.unpacked-active', '9000\n')
            stage = root / 'stage'
            stage.mkdir()
            D.restore_previous_unpacked_active(image, stage, 9000)
            self.assertFalse((image.parent / '.unpacked-active').exists())


if __name__ == '__main__':
    unittest.main()
