#!/bin/bash
# Local-only Mac sprint build. Run in Terminal, never through the release lane.
# From the one checkout: bash <(git show origin/main:scripts/dev/okilum-sprint.sh) <branch>
set -Eeuo pipefail
if [[ $# != 1 ]]; then echo "Usage: $0 <branch>" >&2; exit 2; fi
if [[ $(uname -s) != Darwin || $(uname -m) != arm64 ]]; then
    echo 'Okilum Sprint requires an Apple Silicon Mac.' >&2; exit 1
fi
# Bootstrap diagnostics before fetch: this one downloaded file is sufficient.
umask 077
started=$(date +%s)
stage=preflight
stage_started=$started
lock_owned=0
target_lock_owned=0
heavy_build_active=0
# Never inherited: a set value would silence the report and the rollback.
build_queue_problem=0
sprint_deferred_reason=
waiting_for_close=0
restore_on_failure=0
swap_state=none
swap_started_by_this_run=0
staged_next_owned=0
SPRINT_BUNDLE_ID=com.befeast.okilum
bootstrap=$(mktemp -d "${TMPDIR:-/tmp}/okilum-sprint.XXXXXX")
reporter="$bootstrap/sprint-report.py"
context="$bootstrap/sprint-context.json"
branch=$1
sha=unknown
root="$bootstrap"
# One app (Oleg, 2026-11-04 #2589): the fast local build replaces the working Okilum.
# It lives in ~/Applications (28.11): an account without admin rights can
# neither replace /Applications/Okilum.app nor let Sparkle update it there.
app="$HOME/Applications/Okilum.app"
legacy_app=/Applications/Okilum.app
app_dir="${app%/*}"
app_work_dir=
staged_next=
backup=
swap_state_file=
sprint_manifest=
legacy_backup=
bundle_stage=
STAGE_DIR=staging.noindex
lsregister=/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister
log="$bootstrap/build.log"
run_log="$bootstrap/stages.log"
cat > "$reporter" <<'SPRINT_REPORTER'
#!/usr/bin/env python3
"""Bounded Sprint diagnostics; no clipboard API, no credentials, no retries."""
import argparse
import contextlib
import ctypes
from decimal import Decimal, InvalidOperation
import errno
import hashlib
import json
import os
from pathlib import Path
import plistlib
import re
import shutil
import signal
import struct
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
import uuid
import xml.etree.ElementTree as ElementTree

ENDPOINT = 'https://pomoi.co/api/feedback/okilum'
MAX_LOG = 250 * 1024
SPARKLE = '{http://www.andymatuschak.org/xml-namespaces/sparkle}'
# Staged and previous bundles live here: Spotlight skips *.noindex, so
# LaunchServices does not register them next to ~/Applications/Okilum.app.
STAGE_DIR = 'staging.noindex'


def next_build(appcast, minimum=1):
    """Pick a build above the appcast and respect the local reservation floor."""
    builds, betas = [], []
    for item in ElementTree.fromstring(appcast).iter('item'):
        version = item.findtext(SPARKLE + 'version')
        enclosure = item.find('enclosure')
        if version is None and enclosure is not None:
            version = enclosure.get(SPARKLE + 'version')
        if version and version.strip().isdigit():
            builds.append(int(version.strip()))
            if (item.findtext(SPARKLE + 'channel') or '').strip() == 'beta':
                betas.append(int(version.strip()))
    if not builds:
        raise ValueError('no published Mac build in the update feed')
    return max(max(builds) + 1, minimum), max(builds), max(betas) if betas else 0


# Main commits the build contains, newest first (#3769). A hosted beta of an
# older main commit can finish after this Sprint with a higher build number;
# the app refuses an update whose okilum:source is in this list. Bounded so
# Info.plist stays small (far more merges than one hosted beta stays in flight).
ANCESTOR_LIMIT = 256


def source_ancestors(sha, main_ref='refs/remotes/origin/main', limit=ANCESTOR_LIMIT, cwd=None):
    def git(*args):
        return subprocess.run(['git', *args], cwd=cwd, check=True, capture_output=True, text=True).stdout.split()
    try:
        base = git('merge-base', sha, main_ref)[0]
    except (subprocess.CalledProcessError, IndexError):
        return []  # no shared main history: no ancestry claim
    # First-parent main only: published betas are built from main tips. The
    # build's own commit stays allowed (a hosted beta of the same source).
    commits = git('rev-list', '--first-parent', f'--max-count={limit + 1}', base)
    return [commit for commit in commits if commit != sha][:limit]


def canonical_target(path):
    path = os.path.normpath(path)
    parent = os.path.realpath(os.path.dirname(path))
    return os.path.normpath(os.path.join(parent, os.path.basename(path)))


def target_key(path):
    return hashlib.sha256(canonical_target(path).encode('utf-8')).hexdigest()[:16]


def registered_copies(dump, bundle_id, keep, owned_roots=None, exact_paths=None):
    """Bundles `lsregister -dump` lists for bundle_id other than keep (or inside it).
    When exact_paths is provided, only exact normalized paths in exact_paths are returned.
    Otherwise, when owned_roots is provided, only bundles inside those roots are returned."""
    keep = os.path.normpath(keep)
    exact = {os.path.normpath(p) for p in (exact_paths or []) if p}
    roots = [os.path.normpath(r) for r in (owned_roots or []) if r]
    copies = []
    for block in re.split(r'(?m)^-{20,}\s*$', dump):
        identifier = re.search(r'(?m)^\s*identifier:\s*(\S+)\s*$', block)
        path = re.search(r'(?m)^\s*path:\s*(.+?)(?:\s+\(0x[0-9a-fA-F]+\))?\s*$', block)
        if not identifier or not path or identifier.group(1) != bundle_id:
            continue
        candidate = os.path.normpath(path.group(1))
        if not candidate.endswith('.app') or candidate == keep or candidate.startswith(keep + '/'):
            continue
        if exact_paths is not None:
            if candidate not in exact:
                continue
        elif owned_roots is not None:
            if not any(candidate == r or candidate.startswith(r + '/') for r in roots):
                continue
        if candidate not in copies:
            copies.append(candidate)
    return copies


def bundle_id_status(bundle_path, expected_id):
    plist_path = Path(bundle_path) / 'Contents/Info.plist'
    if not plist_path.is_file():
        return 'incomplete'
    try:
        info = plistlib.loads(plist_path.read_bytes())
    except (OSError, ValueError, plistlib.InvalidFileException):
        return 'incomplete'
    actual = info.get('CFBundleIdentifier')
    if actual == expected_id:
        return 'match'
    return 'mismatch'


def verify_bundle_id(bundle_path, expected_id):
    return bundle_id_status(bundle_path, expected_id) == 'match'


def legacy_backup_matches_target(root, target):
    """Legacy backups under $root/staging.noindex/previous-Okilum.app are only eligible
    for recovery when a backup-specific sidecar file binds that exact backup inode to target.
    Unattributed legacy backups are left in place rather than trusting sprint-context.json."""
    stage_dir = Path(root) / STAGE_DIR
    backup_path = stage_dir / 'previous-Okilum.app'
    sidecar = stage_dir / 'previous-Okilum.app.target.json'
    if not backup_path.is_dir() or not sidecar.is_file():
        return False
    try:
        meta = json.loads(sidecar.read_text())
    except (OSError, ValueError):
        return False
    recorded = meta.get('target')
    recorded_ino = meta.get('backup_ino')
    if not isinstance(recorded, str) or not recorded or not isinstance(recorded_ino, str) or not recorded_ino:
        return False
    return canonical_target(recorded) == canonical_target(target) and path_inode(backup_path) == recorded_ino


def path_inode(path):
    try:
        return str(os.lstat(path).st_ino)
    except OSError:
        return ''


def write_swap_state_file(state_file, target, phase, had_previous, staged, backup):
    state_path = Path(state_file)
    state_path.parent.mkdir(parents=True, exist_ok=True)
    canon = canonical_target(target)
    existing = {}
    if state_path.is_file():
        try:
            data = json.loads(state_path.read_text())
            if data.get('target') == canon:
                existing = data
        except (OSError, ValueError):
            pass
    prev_ino = existing.get('previous_ino', '')
    staged_ino = existing.get('staged_ino', '')
    conf_backup = existing.get('confirmed_backup', '')
    conf_backup_ino = existing.get('confirmed_backup_ino', '')
    # Validate any previously recorded confirmed backup is still at the same inode.
    if conf_backup and conf_backup_ino:
        if path_inode(conf_backup) != conf_backup_ino:
            conf_backup = ''
            conf_backup_ino = ''
    # Upgrade legacy deferred_launch_confirm journals that lacked confirmed_backup_ino
    # BEFORE transitioning into a new exchanging/moving_to_backup phase.
    if existing.get('phase') == 'deferred_launch_confirm' and not conf_backup_ino:
        legacy_bak = existing.get('backup') or backup
        if legacy_bak:
            b_ino = path_inode(legacy_bak)
            if b_ino:
                conf_backup = os.path.normpath(legacy_bak)
                conf_backup_ino = b_ino
    if phase in ('exchanging', 'moving_to_backup'):
        prev_ino = path_inode(target)
        staged_ino = path_inode(staged)
    if phase in ('unconfirmed', 'deferred_launch_confirm') and not conf_backup_ino and backup:
        b_ino = path_inode(backup)
        if b_ino:
            conf_backup = os.path.normpath(backup)
            conf_backup_ino = b_ino
    payload = {
        'target': canon,
        'phase': phase,
        'had_previous': str(had_previous) == '1',
        'previous_ino': prev_ino,
        'staged_ino': staged_ino,
        'staged': os.path.normpath(staged) if staged else '',
        'backup': os.path.normpath(backup) if backup else '',
        'confirmed_backup': conf_backup,
        'confirmed_backup_ino': conf_backup_ino,
    }
    tmp = state_path.with_suffix('.json.tmp.' + str(os.getpid()))
    tmp.write_text(json.dumps(payload, sort_keys=True) + '\n')
    os.replace(tmp, state_path)


def read_swap_state_file(state_file, target):
    state_path = Path(state_file)
    if not state_path.is_file():
        return {'phase': 'none'}
    try:
        data = json.loads(state_path.read_text())
    except (OSError, ValueError):
        return {'phase': 'none'}
    if data.get('target') != canonical_target(target):
        return {'phase': 'none'}
    return data


def process_ancestors(pid):
    processes = subprocess.check_output(['ps', '-ww', '-axo', 'pid=,ppid=,command='], text=True)
    parents = {}
    for line in processes.splitlines():
        fields = line.split(None, 2)
        if len(fields) == 3:
            child, parent, command = fields
            parents[int(child)] = int(parent), command
    while pid > 1:
        if pid not in parents:
            raise ValueError(f'PID {pid} is missing from the process list')
        parent, command = parents[pid]
        yield pid, command
        if parent == pid:
            raise ValueError(f'PID {pid} is its own parent')
        pid = parent


def inside_build_lease(pid):
    # The build supervisor starts a new session without an environment marker.
    # Match the script and subcommand. macOS may display the framework Python
    # executable, and the build supervisor uses --keep-fds only for build.
    tool = r'(?:\S*/)?machine-lease'
    installed = shutil.which('machine-lease')
    if installed:
        tool = rf'(?:{tool}|{re.escape(installed)}|{re.escape(os.path.realpath(installed))})'
    pattern = rf'^(?:\S+\s+)?{tool}\s+(?:build|_child\s+--keep-fds)(?:\s|$)'
    return any(re.match(pattern, command) for _, command in process_ancestors(pid))


def sparkle_installing(app, timeout):
    processes = subprocess.run(['ps', '-ww', '-axo', 'command='], capture_output=True,
                               text=True, check=True, timeout=timeout).stdout
    for line in processes.splitlines():
        autoupdate = re.match(r'^\s*/.*/Autoupdate\s+(.*)', line)
        updater = re.match(r'^\s*/.*/Updater\.app/Contents/MacOS/Updater\s+(.*)', line)
        if autoupdate and re.search(r'(?<!\S)com\.befeast\.okilum(?!\S)', autoupdate[1]):
            return True
        if updater and re.search(r'(?:^|[\s"\'])' + re.escape(app) + r'(?=$|[\s"\'])', updater[1]):
            return True
    return False


def wait_for_sparkle(app, installer_seen):
    # A Sparkle update can temporarily replace or remove the installed bundle.
    # Require a valid installed signature only if an installer was seen. An
    # already-damaged bundle stays replaceable by Sprint.
    deadline = time.monotonic() + 120
    while (remaining := deadline - time.monotonic()) > 0:
        try:
            if sparkle_installing(app, remaining):
                installer_seen = True
            elif not installer_seen:
                return True
            else:
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    return False
                result = subprocess.run(['codesign', '--verify', '--deep', '--strict', app],
                                        capture_output=True, timeout=remaining)
                remaining = deadline - time.monotonic()
                if result.returncode == 0 and remaining > 0 and not sparkle_installing(app, remaining):
                    return True
        except (OSError, subprocess.SubprocessError):
            pass
        remaining = deadline - time.monotonic()
        if remaining > 0:
            time.sleep(min(1, remaining))
    return False


def record_startup_probe(result_file, probe, app, build, threshold):
    summary = ''
    failed = False
    early_exit = re.compile(rf'^Sprint startup: build {re.escape(build)} exited -?[0-9]+ before first frame$')
    with subprocess.Popen([sys.executable, probe, 'run', app, build, threshold, '--prewarm-appkit'],
                          stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True) as process:
        for line in process.stdout:
            print(line, end='', flush=True)
            line = line.rstrip('\n')
            if re.match(r'^start .* ms · START ', line):
                summary = line
            elif early_exit.fullmatch(line):
                failed = True
    if process.returncode == 0 and summary:
        # Publish a completed result only from inside the leased command.
        # An interrupted probe or a lease that never starts it leaves no result.
        Path(result_file).write_text(('failed' if failed else 'measured') + '\n' + summary + '\n')


def atomic_swap(first, second):
    """Atomically exchange two existing directories on the same filesystem.
    Uses renamex_np(RENAME_SWAP) on macOS and renameat2(RENAME_EXCHANGE) on Linux."""
    if sys.platform.startswith('linux') or sys.platform == 'darwin':
        libc = ctypes.CDLL(None, use_errno=True)
    else:
        raise OSError(errno.ENOSYS, 'no atomic directory exchange on this platform')
    if sys.platform.startswith('linux') and hasattr(libc, 'renameat2'):
        call = libc.renameat2
        call.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_int, ctypes.c_char_p, ctypes.c_uint]
        result = call(-100, os.fsencode(first), -100, os.fsencode(second), 2)  # AT_FDCWD, RENAME_EXCHANGE
    elif sys.platform == 'darwin' and hasattr(libc, 'renamex_np'):
        call = libc.renamex_np
        call.argtypes = [ctypes.c_char_p, ctypes.c_char_p, ctypes.c_uint]
        result = call(os.fsencode(first), os.fsencode(second), 0x2)  # RENAME_SWAP
    else:
        raise OSError(errno.ENOSYS, 'no atomic directory exchange on this platform')
    if result != 0:
        err = ctypes.get_errno()
        raise OSError(err, os.strerror(err), first, None, second)


class KernelProcesses:
    """Processes as the kernel reports them: libproc on macOS, /proc on Linux (tests).
    `ps` cannot name a launchd agent's program: launchd starts a BundleProgram
    with its bundle-relative path as argv[0], and macOS ps prints that (#4340)."""
    PROC_UID_ONLY, PROC_PIDTBSDINFO, ZOMBIE = 4, 3, 5
    BSD_INFO = struct.Struct('=12I16s32s5Ii2Q')  # struct proc_bsdinfo, <sys/proc_info.h>

    def __init__(self):
        self.libproc = None
        if sys.platform == 'darwin':
            self.libproc = ctypes.CDLL('/usr/lib/libproc.dylib', use_errno=True)
            self.libproc.proc_listpids.argtypes = [ctypes.c_uint32, ctypes.c_uint32, ctypes.c_void_p, ctypes.c_int]
            self.libproc.proc_pidinfo.argtypes = [ctypes.c_int, ctypes.c_int, ctypes.c_uint64,
                                                  ctypes.c_void_p, ctypes.c_int]
            self.libproc.proc_pidpath.argtypes = [ctypes.c_int, ctypes.c_void_p, ctypes.c_uint32]
        elif not sys.platform.startswith('linux'):
            raise OSError(errno.ENOSYS, 'no kernel process paths on this platform')

    def call(self, function, *arguments):
        ctypes.set_errno(0)
        result = function(*arguments)
        if result <= 0:
            code = ctypes.get_errno() or errno.EIO
            raise OSError(code, os.strerror(code))  # ESRCH and ENOENT get their own exception types
        return result

    def pids(self, uid):
        """Every process of this user."""
        if not self.libproc:
            found = []
            for name in filter(str.isdigit, os.listdir('/proc')):
                try:
                    if os.stat(f'/proc/{name}').st_uid == uid:
                        found.append(int(name))
                except (FileNotFoundError, ProcessLookupError):
                    pass
            return found
        buffer = (ctypes.c_int * 65536)()
        size = self.call(self.libproc.proc_listpids, self.PROC_UID_ONLY, uid, buffer, ctypes.sizeof(buffer))
        if size >= ctypes.sizeof(buffer):
            raise OSError(errno.EOVERFLOW, 'process list incomplete')
        return [pid for pid in buffer[:size // ctypes.sizeof(ctypes.c_int)] if pid > 1]

    def process(self, pid):
        """(uid, start time, name) of a live process; None when it is gone or a zombie."""
        try:
            if not self.libproc:
                uid = os.stat(f'/proc/{pid}').st_uid
                name, fields = Path(f'/proc/{pid}/stat').read_text().split('(', 1)[1].rsplit(')', 1)
                fields = fields.split()
                return None if fields[0] in 'ZX' else (uid, fields[19], name)
            buffer = ctypes.create_string_buffer(self.BSD_INFO.size)
            size = self.call(self.libproc.proc_pidinfo, pid, self.PROC_PIDTBSDINFO, 0, buffer, len(buffer))
        except (FileNotFoundError, ProcessLookupError):
            return None
        if size != self.BSD_INFO.size:
            raise OSError(errno.EIO, 'process information incomplete')
        info = self.BSD_INFO.unpack(buffer.raw)
        if info[1] == self.ZOMBIE or info[3] != pid:
            return None
        name = (info[13].split(b'\0', 1)[0] or info[12].split(b'\0', 1)[0]).decode(errors='replace')
        return info[5], f'{info[20]}.{info[21]:06d}', name

    def path(self, pid):
        """Where the program file is now: it follows renames. FileNotFoundError once it was deleted."""
        if not self.libproc:
            path = os.readlink(f'/proc/{pid}/exe')
            if path.endswith(' (deleted)'):
                raise FileNotFoundError(errno.ENOENT, 'program file deleted')
            return path
        buffer = ctypes.create_string_buffer(4096)
        self.call(self.libproc.proc_pidpath, pid, buffer, len(buffer))
        path = os.fsdecode(buffer.value)
        # macOS can go on naming the last path of a deleted file.
        try:
            os.lstat(path)
        except NotADirectoryError as error:
            raise FileNotFoundError(errno.ENOENT, 'program file deleted') from error
        except PermissionError:
            pass
        return path


def same_program(path, executable):
    """Same file name in the same folder, whatever the spelling (/var, letter case)."""
    if path == os.path.realpath(executable):
        return True
    try:
        return (os.path.basename(path) == os.path.basename(executable)
                and os.path.samefile(os.path.dirname(path), os.path.dirname(executable)))
    except OSError:
        return False


class SyncHelpers:
    """The launchd helpers started from `executables`: the installed bundle and the
    copies this Sprint keeps of it. A process belongs here only by the kernel's
    path and its owner. A name alone makes the answer unknown, never a match."""

    def __init__(self, kernel, uid, executables):
        self.kernel, self.uid, self.executables = kernel, uid, executables
        self.name = os.path.basename(executables[0])
        self.label = ('New draft shortcut helper' if self.name == 'okilum-draft-shortcut'
                      else 'Sync helper')

    def named_like_helper(self, name):
        # The kernel may cut a name: 15 characters on Linux, 16 in pbi_comm.
        return name == self.name or (len(name) >= 15 and self.name.startswith(name))

    def inspect(self, pid):
        """None when it is gone or not ours, else (start, path, problem, name)."""
        before = self.kernel.process(pid)
        if before is None or before[0] != self.uid:
            return None
        path = problem = None
        try:
            path = self.kernel.path(pid)
        except ProcessLookupError:
            return None
        except FileNotFoundError:
            # On Linux also a process that ended just now: the check below decides.
            problem = 'deleted'
        except OSError as error:
            problem = str(error)
        after = self.kernel.process(pid)
        if after is None or after[:2] != before[:2]:
            return None
        return before[1], path, problem, after[2]

    def find(self, known=()):
        """`helper PID START PATH`, or `unknown REASON [PID START]`. `known`: helpers of an
        earlier find(). The same process still counts after its file was moved or deleted."""
        known = {(pid, start): path for kind, pid, start, path in
                 (entry for entry in known if entry[0] == 'helper')}
        found = []
        for pid in sorted(set(self.kernel.pids(self.uid))):
            try:
                seen = self.inspect(pid)
            except OSError as error:
                found.append(('unknown', f'process {pid} could not be read: {error}'))
                continue
            if seen is None:
                continue
            start, path, problem, name = seen
            before = known.get((str(pid), start))
            if before and self.named_like_helper(name) and (path or problem == 'deleted'):
                found.append(('helper', str(pid), start, path or before))
            elif path is None:
                if self.named_like_helper(name):
                    found.append(('unknown', f'pid {pid} has the name of the helper, its program path is {problem}',
                                  str(pid), start))
            elif any(same_program(path, executable) for executable in self.executables):
                found.append(('helper', str(pid), start, path))
        return found

    def state(self, pid, start):
        """A process from an earlier find(): gone, running, or why it is left alone."""
        try:
            seen = self.inspect(pid)
        except OSError as error:
            return f'it could not be read: {error}'
        if seen is None or seen[0] != start:
            return 'gone'
        _, path, problem, name = seen
        if path is None:
            # Same process as before. The Sprint deletes the older kept bundle at the swap.
            if problem == 'deleted' and self.named_like_helper(name):
                return 'running'
            return f'its program path is {problem}'
        if any(same_program(path, executable) for executable in self.executables):
            return 'running'
        return f'it now runs {path}'

    def stop(self, captured, wait):
        """SIGTERM exactly the captured processes, never SIGKILL. True once all are gone."""
        left = False
        signalled = []
        for pid, start in captured:
            state = self.state(pid, start)
            if state == 'running':
                print(f'{self.label} (pid {pid}) still runs the replaced binary; '
                      'SIGTERM so launchd restarts it from the new bundle.', flush=True)
                # Checked again right before the signal: a reused pid is never signalled.
                state = self.state(pid, start)
            if state == 'running':
                try:
                    os.kill(pid, signal.SIGTERM)
                except ProcessLookupError:
                    continue
                except OSError as error:
                    state = f'SIGTERM failed: {error}'
                else:
                    signalled.append((pid, start))
                    continue
            if state != 'gone':
                left = True
                print(f'WARNING: {self.label} (pid {pid}): unknown whether it is still the replaced one; '
                      f'not signalled ({state}).')
        deadline = time.monotonic() + wait
        while True:
            signalled = [entry for entry in signalled if self.state(*entry) != 'gone']
            if not signalled or time.monotonic() >= deadline:
                break
            time.sleep(0.2)
        for pid, _ in signalled:
            left = True
            print(f'WARNING: {self.label} (pid {pid}) still runs {wait}s after SIGTERM; '
                  'left running, no SIGKILL.')
        return not left

    def restart(self, snapshot, target, stop_wait, confirm_wait):
        """After the swap: replace the helpers of the snapshot with one of the new bundle."""
        entries = parse_helpers(snapshot)
        captured = [(int(entry[1]), entry[2]) for entry in entries if entry[0] == 'helper']
        ended = False
        for entry in entries:
            if entry[0] != 'unknown':
                continue
            if len(entry) == 4 and self.state(int(entry[2]), entry[3]) == 'gone':
                ended = True
                continue
            print(f'WARNING: {self.label}: unknown whether one runs from the replaced bundle; '
                  f'nothing was signalled for it: {entry[1]}.')
        if not entries:
            print(f'{self.label}: none ran from the replaced bundle.')
        if captured:
            ended = ended or all(self.state(*entry) == 'gone' for entry in captured)
            if not self.stop(captured, stop_wait):
                return
        elif not ended:
            return
        if ended:
            print(f'{self.label}: the replaced one had already ended.')
        # The app or launchd may have started the new one already. Otherwise start it
        # now rather than after launchd's 30 s throttle.
        if self.report_new(captured):
            return
        if captured and not kickstart(target, label=self.label):
            return
        self.confirm(captured, confirm_wait)

    def report_new(self, captured):
        for kind, pid, start, path in (entry for entry in self.find() if entry[0] == 'helper'):
            if (int(pid), start) not in captured and same_program(path, self.executables[0]):
                print(f'{self.label}: pid {pid} runs from the new bundle ({path}).')
                return True
        return False

    def confirm(self, captured, wait):
        """Report which helper runs after the restart. `executables[0]` is the installed one."""
        deadline = time.monotonic() + wait
        while not self.report_new(captured):
            if time.monotonic() >= deadline:
                break
            time.sleep(0.2)
        else:
            return
        seen = '; '.join(f'pid {entry[1]} runs {entry[3]}' for entry in self.find()
                         if entry[0] == 'helper' and (int(entry[1]), entry[2]) not in captured)
        print(f'WARNING: {self.label}: none seen running from the new bundle within {wait}s'
              f'{" (" + seen + ")" if seen else ""}; launchd may still start it.')


def parse_helpers(snapshot):
    return [line.split('\t') for line in snapshot.splitlines() if line]


def kickstart(target, wait=5, label="Sync helper"):
    """Ask launchd to start the agent now. True unless launchctl reported a failure.
    launchctl can hang and ignore SIGTERM, so only this command itself is killed."""
    command = f'launchctl kickstart {target}'
    try:
        process = subprocess.Popen(['launchctl', 'kickstart', target], stdin=subprocess.DEVNULL,
                                   stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, errors='replace')
    except OSError as error:
        print(f'WARNING: {label} restart request failed: {command}: {error}')
        return False
    try:
        output, _ = process.communicate(timeout=wait)
    except subprocess.TimeoutExpired:
        process.kill()
        with contextlib.suppress(subprocess.TimeoutExpired):
            process.wait(timeout=1)
        print(f"WARNING: {command} did not answer within {wait} s; "
              f"the {label} may start only after launchd's 30 s throttle.")
        return True
    if process.returncode != 0:
        print(f'WARNING: {label} restart request failed: {command} exit {process.returncode}: '
              + ' '.join(output.split()))
        return False
    print(f'{label}: {command} exit 0.')
    return True


def sync_helper(action, *arguments):
    if action == 'find':
        known, *executables = arguments
        for entry in SyncHelpers(KernelProcesses(), os.getuid(), executables).find(parse_helpers(known)):
            print(*entry, sep='\t')
        return 0
    if action == 'restart':
        snapshot, target, stop_wait, confirm_wait, *executables = arguments
        SyncHelpers(KernelProcesses(), os.getuid(), executables).restart(
            snapshot, target, int(stop_wait), int(confirm_wait))
        return 0
    raise ValueError(f'unknown Sync helper action: {action}')


def confirm_launch(app_path, expected_build=None, timeout=30):
    """Verify the installed bundle launches and reports the expected build."""
    executable = Path(app_path) / 'Contents/MacOS/okilum'
    if not executable.is_file():
        return False, f'missing executable: {executable}'
    with tempfile.TemporaryDirectory(prefix='okilum-sprint-confirm.') as directory:
        home = Path(directory).resolve()
        profile = home / 'profile'
        tmp = home / 'tmp'
        profile.mkdir()
        tmp.mkdir()
        env = {k: v for k, v in os.environ.items() if not k.startswith('OKILUM_')}
        env.update(HOME=str(home), TMPDIR=str(tmp), OKILUM_STATE_DIR=str(profile))
        try:
            result = subprocess.run([str(executable), '--build-info'], env=env, cwd=home,
                                    capture_output=True, text=True, timeout=timeout)
        except (OSError, subprocess.SubprocessError) as error:
            return False, f'launch probe failed: {error}'
    if result.returncode != 0:
        return False, f'launch probe exited {result.returncode}'
    if expected_build and str(expected_build) != '0':
        info = {}
        for raw in result.stdout.splitlines():
            if ':' in raw:
                k, v = raw.split(':', 1)
                info[k.strip().lower().replace(' ', '_')] = v.strip()
        actual = info.get('build')
        if actual != str(expected_build):
            return False, f'launch probe build mismatch (expected {expected_build}, got {actual!r})'
    return True, 'ok'


FRONTMOST_IDENTITY = '''ObjC.import('AppKit');
var app = $.NSWorkspace.sharedWorkspace.frontmostApplication;
JSON.stringify({bundle: ObjC.unwrap(app.bundleIdentifier), pid: Number(app.processIdentifier)});
'''


def frontmost_identity():
    # NSWorkspace reads app identity only: no AppleEvents, Accessibility,
    # System Events, window contents, or activation of the observed app.
    result = subprocess.run(['osascript', '-l', 'JavaScript', '-e', FRONTMOST_IDENTITY],
                            check=True, capture_output=True, text=True, timeout=3)
    identity = json.loads(result.stdout)
    bundle, pid = identity['bundle'], identity['pid']
    if not isinstance(bundle, str) or not bundle or type(pid) is not int or pid <= 0:
        raise ValueError('unknown foreground application')
    return bundle, pid


def app_activity(bundle_id):
    """Which app is in front and how long the whole Mac has had no input.

    An open Okilum behind another app is still in use, so its idle time counts too.
    """
    try:
        before = frontmost_identity()
        result = subprocess.run(['ioreg', '-c', 'IOHIDSystem'], check=True,
                                capture_output=True, text=True, timeout=3)
        match = re.search(r'"HIDIdleTime"\s*=\s*(\d+)\s*$', result.stdout, re.M)
        if not match:
            raise ValueError('unknown input idle time')
        idle = int(match[1]) // 1_000_000_000
        after = frontmost_identity()
        # A switch between any two apps during the probe means someone is there:
        # the idle sample is stale. The next delivery tick can retry.
        if before != after:
            return 'unknown 0'
        return f'{"foreground" if after[0] == bundle_id else "background"} {idle}'
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError):
        return 'unknown 0'


def redact(text):
    # Known secret environment values are removed even without a field label.
    for key, value in os.environ.items():
        if len(value) >= 8 and re.search(r'token|secret|password|authorization|api_key', key, re.I):
            text = text.replace(value, '[redacted]')
    text = re.sub(r'(?i)(bearer\s+)[^\s"\']+', r'\1[redacted]', text)
    text = re.sub(r'(?i)((?:[\w-]*(?:token|password|secret|authorization|clipboard|api[_-]?key)[\w-]*)["\']?\s*[:=]\s*["\']?)[^\n,;"\']*', r'\1[redacted]', text)
    text = re.sub(r'\beyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\b', '[redacted-jwt]', text)
    text = re.sub(r'(?i)(https?://)[^\s/@]+:[^\s/@]+@', r'\1[redacted]@', text)
    return text


def tail(path, lines=200, cap=40000):
    try:
        with Path(path).open('rb') as f:
            f.seek(max(0, f.seek(0, 2) - cap))
            return f.read(cap).decode('utf-8', errors='replace').splitlines()[-lines:]
    except (OSError, ValueError):
        return ['(not available)']


def run(command, timeout=8, env=None, cap=18000):
    try:
        with tempfile.TemporaryFile() as output:
            process = subprocess.Popen(command, stdout=output, stderr=subprocess.STDOUT,
                                       env=env, start_new_session=True)
            timed_out = False
            try:
                process.wait(timeout=timeout)
            except subprocess.TimeoutExpired:
                timed_out = True
                os.killpg(process.pid, signal.SIGKILL)
                process.wait()
            output.seek(0, 2)
            output.seek(max(0, output.tell() - cap))
            return f'exit={process.returncode} timeout={timed_out}\n' + output.read(cap).decode('utf-8', errors='replace')
    except OSError as error:
        return f'(unavailable: {error})'


def repair_cache(root):
    root = Path(root).resolve()
    target = root / 'target'
    stamp = target / '.okilum-sprint-root'
    previous = stamp.read_text().strip() if stamp.is_file() else ''
    # macOS temp/workspace paths can name the same root through /var and
    # /private/var. Such aliases do not make a warm build output stale.
    old = {value for origin in [previous, str(Path.home() / 'okilum-sprint')]
           if origin and Path(origin).resolve() != root
           for value in [origin, str(Path(origin).resolve())]}
    removed = []
    for build in [target / 'sprint' / 'build', *target.glob('*/sprint/build')]:
        if not build.is_dir() or build.is_symlink() or not build.resolve().is_relative_to(target.resolve()):
            continue
        for directory in build.iterdir():
            output = directory / 'output'
            if directory.is_symlink() or output.is_symlink() or not output.is_file():
                continue
            text = output.read_text(errors='replace')
            icons = re.findall(r'cargo::?rustc-env=GPUI_KIT_DEFAULT_ICONS_DIR=([^\n]+)', text)
            stale = any(path in text for path in old) or any(
                not Path(path).resolve().is_relative_to(root / 'src') for path in icons)
            if stale:
                # Only dedicated build-script outputs and their Cargo fingerprint.
                fingerprint = build.parent / '.fingerprint' / directory.name
                shutil.rmtree(directory)
                if fingerprint.is_dir() and not fingerprint.is_symlink():
                    shutil.rmtree(fingerprint)
                removed.append(directory.name)
    target.mkdir(parents=True, exist_ok=True)
    stamp.write_text(str(root) + '\n')
    print('Sprint cache: invalidated stale build-script outputs: ' + (', '.join(removed) or 'none'))


def trim_target(root, lock_pid=None):
    """Bound only the dedicated Mac Sprint profile while its owner is an ancestor."""
    root = Path(root)
    if not root.is_absolute() or root == Path('/') or root == Path.home():
        raise ValueError('Sprint cache requires an absolute dedicated root')
    target = root / 'target'
    profile = target / 'aarch64-apple-darwin/sprint'
    lock = root / 'build.lock'
    owner = lock / 'owner'
    for path in [root, target, target / 'aarch64-apple-darwin', profile,
                 profile / 'incremental', lock, owner]:
        if path.is_symlink():
            raise ValueError(f'Refusing Sprint cache symlink: {path}')
    pid, _, since = owner.read_text().strip().partition(' ')
    if lock_pid is None:
        lock_pid = os.getppid()
    if (pid != str(lock_pid) or not since or
            not any(ancestor == lock_pid for ancestor, _ in process_ancestors(os.getppid())) or
            subprocess.check_output(['ps', '-o', 'lstart=', '-p', pid], text=True).strip() != since):
        raise ValueError('Sprint cache cleanup requires an ancestor that owns build.lock')
    try:
        cap = Decimal(os.environ.get('OKILUM_SPRINT_TARGET_CAP_GIB', '8'))
        if not cap.is_finite() or cap <= 0 or cap * 1024**2 < 1:
            raise ValueError('Sprint target cap must be at least 1 KiB')
        cap_kib = int(cap * 1024**2)
    except InvalidOperation as error:
        raise ValueError('OKILUM_SPRINT_TARGET_CAP_GIB must be a positive GiB value') from error

    def size():
        if not target.exists():
            return 0
        return int(subprocess.check_output(['du', '-sk', str(target)], text=True).split()[0])

    free = shutil.disk_usage(target if target.exists() else root).free / 1024**3
    print(f'Sprint target volume: free={free:.2f} GiB' +
          ('; WARNING below 50 GiB' if free < 50 else ''), flush=True)
    before = after = size()
    removed = []
    for path in [profile / 'incremental', profile]:
        if after <= cap_kib:
            break
        if path.is_dir():
            # The profile's parents are not symlinks; rmtree does not follow
            # symlinks nested in either disposable directory.
            shutil.rmtree(path)
            removed.append(str(path.relative_to(target)))
            after = size()
    # Cargo can recreate the empty scaffold even with incremental compilation
    # disabled. Remove only that empty directory under the same build lock;
    # an existing populated warm cache still follows the cap policy above.
    incremental = profile / 'incremental'
    if (os.environ.get('CARGO_INCREMENTAL') == '0' and incremental.is_dir()
            and not any(incremental.iterdir())):
        incremental.rmdir()
        removed.append(str(incremental.relative_to(target)) + '(empty)')
        after = size()
    print(f'Sprint target: before_kib={before} after_kib={after} cap_gib={cap} '
          f'removed={",".join(removed) or "none"}', flush=True)
    if after > cap_kib:
        # A cache must not stop a build, least of all one that is signed already.
        print('Sprint target: WARNING still over cap outside the allowed Mac Sprint profile; '
              'other target outputs were kept', flush=True)


def collect(context, stage, app_log=None):
    app = Path(context['app'])
    sections = []
    def add(name, value):
        sections.append(f'\n=== {name} ===\n' + str(value))
    add('Sprint context', json.dumps(context, sort_keys=True))
    add('Stage log (last 200 lines)', '\n'.join(tail(context.get('stage_log', context['build_log']))))
    add('Build log (last 200 lines)', '\n'.join(tail(context['build_log'])))
    add('codesign staged bundle', run(['codesign', '--verify', '--deep', '--strict', '-v', str(Path(context['root']) / STAGE_DIR / 'Okilum.app')]))
    add('codesign installed bundle', run(['codesign', '--verify', '--deep', '--strict', '-v', str(app)]))
    try:
        info = plistlib.loads((app / 'Contents/Info.plist').read_bytes())
        keys = ['CFBundleIdentifier', 'CFBundleExecutable', 'CFBundleVersion', 'CFBundleShortVersionString', 'OkilumSourceCommit', 'LSEnvironment']
        safe = {k: info.get(k) for k in keys}
        if isinstance(safe.get('LSEnvironment'), dict):
            safe['LSEnvironment'] = {k: v if k == 'OKILUM_SPRINT_KEYS' else '[redacted]' for k, v in safe['LSEnvironment'].items()}
        add('Installed Info.plist', json.dumps(safe, default=str))
    except (OSError, ValueError, plistlib.InvalidFileException) as error:
        add('Installed Info.plist', f'(unavailable: {error})')
    if stage == 'launch' and os.environ.get('OKILUM_SPRINT_NO_LAUNCH') != '1':
        env = dict(os.environ)
        state = Path.home() / 'Library/Application Support/com.befeast.okilum.sprint'
        env.update(OKILUM_STATE_DIR=str(state), OKILUM_SPRINT_KEYS='1',
                   XDG_CONFIG_HOME=str(state / 'config'), XDG_CACHE_HOME=str(state / 'cache'),
                   XDG_STATE_HOME=str(state / 'state'), XDG_DATA_HOME=str(state / 'data'))
        add('Direct binary execution (10 second deadline)', run([str(app / 'Contents/MacOS/okilum')], timeout=10, env=env))
    add('Unified app log (last 2 minutes)', run(['/usr/bin/log', 'show', '--style', 'compact', '--predicate', 'process == "okilum"', '--last', '2m']))
    if app_log:
        add('App diagnostics', '\n'.join(tail(app_log, 250)))
    add('Sprint key diagnostics', '\n'.join(tail(Path.home() / 'Library/Logs/okilum-sprint-keys.log', 500)))
    return redact('\n'.join(sections)).encode('utf-8')[-MAX_LOG:].decode('utf-8', errors='replace')


def send(context, stage, log, endpoint=ENDPOINT):
    title = f"[Sprint report] {context['branch']} {context['sha'][:8]} {stage} FAILED"
    meta = dict(context, os='macos', os_version=run(['sw_vers', '-productVersion']).split('\n', 1)[-1].strip(),
                arch=run(['uname', '-m']).split('\n', 1)[-1].strip(), stage=stage)
    fields = {'title': title[:240], 'text': title[:240] + '\nAutomatic Sprint failure diagnostics attached.',
              'kind': 'bug', 'meta': json.dumps(meta)}
    boundary = 'okilum-sprint-' + uuid.uuid4().hex
    body = bytearray()
    for name, value in fields.items():
        body.extend(f'--{boundary}\r\nContent-Disposition: form-data; name="{name}"\r\n\r\n{redact(value)}\r\n'.encode())
    body.extend(f'--{boundary}\r\nContent-Disposition: form-data; name="log"; filename="sprint-report.txt"\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n'.encode())
    body.extend(log.encode())
    body.extend(f'\r\n--{boundary}--\r\n'.encode())
    request = urllib.request.Request(endpoint, data=body, headers={'Content-Type': f'multipart/form-data; boundary={boundary}'})
    # No redirects: diagnostics must only go to the explicitly selected endpoint.
    class NoRedirect(urllib.request.HTTPRedirectHandler):
        def redirect_request(self, *args):
            return None
    with urllib.request.build_opener(NoRedirect).open(request, timeout=20) as response:
        if response.status != 201:
            raise ValueError(f'Unexpected feedback HTTP {response.status}')
        receipt = json.loads(response.read(16385))
    expected = f"https://git.oklabs.uk/BeFeast/okilum/issues/{int(receipt['issue_number'])}"
    if receipt['issue_url'] != expected:
        raise ValueError('Unexpected feedback issue URL')
    return receipt


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--context')
    parser.add_argument('--stage', default='manual')
    parser.add_argument('--collect', action='store_true')
    parser.add_argument('--app-log')
    parser.add_argument('--repair-cache')
    parser.add_argument('--trim-target')
    parser.add_argument('--build-lock-owner', type=int)
    parser.add_argument('--next-build', action='store_true', help='appcast on stdin')
    parser.add_argument('--minimum-build', type=int, default=1)
    parser.add_argument('--source-ancestors', metavar='SHA', help='main commits the build contains')
    parser.add_argument('--registered-copies', nargs=2, metavar=('BUNDLE_ID', 'KEEP'), help='dump on stdin')
    parser.add_argument('--owned-root', action='append', default=[], help='limit --registered-copies to these roots')
    parser.add_argument('--exact-path', action='append', default=[], help='limit --registered-copies to exact Sprint-created paths')
    parser.add_argument('--exact-paths-file', help='file listing exact Sprint-created bundle paths')
    parser.add_argument('--target-key', metavar='APP')
    parser.add_argument('--canonical-target', metavar='APP')
    parser.add_argument('--inode', metavar='PATH')
    parser.add_argument('--swap-state', nargs='+')
    parser.add_argument('--bundle-id-status', nargs=2, metavar=('APP', 'BUNDLE_ID'))
    parser.add_argument('--legacy-backup-matches', nargs=2, metavar=('ROOT', 'TARGET'))
    parser.add_argument('--verify-bundle-id', nargs=2, metavar=('APP', 'BUNDLE_ID'))
    parser.add_argument('--inside-build-lease', type=int, metavar='PID')
    parser.add_argument('--wait-for-sparkle', nargs=2, metavar=('APP', 'INSTALLER_SEEN'))
    parser.add_argument('--sparkle-quiet', metavar='APP')
    parser.add_argument('--verify-staged-build', nargs=3, metavar=('APP', 'BUILD', 'SOURCE'))
    parser.add_argument('--atomic-swap', nargs=2, metavar=('FIRST', 'SECOND'))
    parser.add_argument('--record-startup-probe', nargs=5,
                        metavar=('RESULT', 'PROBE', 'APP', 'BUILD', 'LIMIT'))
    parser.add_argument('--confirm-launch', nargs=2, metavar=('APP', 'BUILD'))
    parser.add_argument('--app-activity', metavar='BUNDLE_ID')
    parser.add_argument('--sync-helper', nargs='+', metavar='ACTION',
                        help='find SNAPSHOT EXECUTABLE... | '
                             'restart SNAPSHOT TARGET STOP_SECONDS CONFIRM_SECONDS EXECUTABLE...')
    args = parser.parse_args()
    if args.sync_helper:
        raise SystemExit(sync_helper(*args.sync_helper))
    if args.app_activity:
        print(app_activity(args.app_activity))
        return
    if args.target_key:
        print(target_key(args.target_key))
        return
    if args.canonical_target:
        print(canonical_target(args.canonical_target))
        return
    if args.inode:
        print(path_inode(args.inode))
        return
    if args.swap_state:
        action = args.swap_state[0]
        if action == 'write' and len(args.swap_state) == 7:
            write_swap_state_file(*args.swap_state[1:])
            return
        if action == 'read' and len(args.swap_state) == 3:
            data = read_swap_state_file(args.swap_state[1], args.swap_state[2])
            print(f"{data.get('phase', 'none')}\t{1 if data.get('had_previous') else 0}\t"
                  f"{data.get('previous_ino', '')}\t{data.get('staged_ino', '')}\t"
                  f"{data.get('confirmed_backup_ino', '')}")
            return
        if action == 'clear' and len(args.swap_state) == 2:
            try:
                Path(args.swap_state[1]).unlink()
            except FileNotFoundError:
                pass
            return
        raise SystemExit(2)
    if args.bundle_id_status:
        print(bundle_id_status(*args.bundle_id_status))
        return
    if args.legacy_backup_matches:
        raise SystemExit(0 if legacy_backup_matches_target(*args.legacy_backup_matches) else 1)
    if args.verify_bundle_id:
        raise SystemExit(0 if verify_bundle_id(*args.verify_bundle_id) else 1)
    if args.inside_build_lease:
        try:
            raise SystemExit(0 if inside_build_lease(args.inside_build_lease) else 1)
        except (OSError, subprocess.SubprocessError, ValueError) as error:
            print(f'Cannot inspect the Sprint process ancestry: {error}', file=sys.stderr)
            raise SystemExit(2)
    if args.wait_for_sparkle:
        app, installer_seen = args.wait_for_sparkle
        raise SystemExit(0 if wait_for_sparkle(app, installer_seen == '1') else 75)
    if args.sparkle_quiet:
        try:
            raise SystemExit(1 if sparkle_installing(args.sparkle_quiet, 5) else 0)
        except (OSError, subprocess.SubprocessError):
            raise SystemExit(75)
    if args.verify_staged_build:
        app, build, sha = args.verify_staged_build
        try:
            info = plistlib.loads((Path(app) / 'Contents/Info.plist').read_bytes())
        except (OSError, ValueError, plistlib.InvalidFileException):
            raise SystemExit(1)
        raise SystemExit(0 if isinstance(info, dict) and all(info.get(key) == value for key, value in {
            'CFBundleVersion': build,
            'OkilumSourceCommit': sha,
            'SUFeedURL': 'https://updates.befeast.com/okilum/appcast.xml',
            'SUPublicEDKey': 'TH/Jc6vRfSSFtR3R2rLqBGBnFylMUWdKJ6dr18Ys8CY=',
        }.items()) else 1)
    if args.atomic_swap:
        try:
            atomic_swap(*args.atomic_swap)
            return
        except OSError as error:
            unsupported = {errno.ENOSYS, errno.EXDEV, errno.EINVAL}
            for name in ('ENOTSUP', 'EOPNOTSUPP'):
                if hasattr(errno, name):
                    unsupported.add(getattr(errno, name))
            if error.errno in unsupported:
                raise SystemExit(2)
            print(f'atomic swap failed: {error}', file=sys.stderr)
            raise SystemExit(1)
    if args.record_startup_probe:
        record_startup_probe(*args.record_startup_probe)
        return
    if args.confirm_launch:
        ok, message = confirm_launch(*args.confirm_launch)
        if not ok:
            print(message, file=sys.stderr)
            raise SystemExit(1)
        return
    if args.trim_target:
        trim_target(args.trim_target, args.build_lock_owner)
        return
    if args.repair_cache:
        repair_cache(args.repair_cache)
        return
    if args.next_build:
        print(*next_build(sys.stdin.buffer.read(), args.minimum_build))
        return
    if args.source_ancestors:
        print(*source_ancestors(args.source_ancestors), sep='\n')
        return
    if args.registered_copies:
        exact_requested = bool(args.exact_path) or args.exact_paths_file is not None
        exact = list(args.exact_path)
        if args.exact_paths_file and Path(args.exact_paths_file).is_file():
            for line in Path(args.exact_paths_file).read_text().splitlines():
                if line.strip():
                    exact.append(line.strip())
        for copy in registered_copies(sys.stdin.read(), *args.registered_copies,
                                      owned_roots=args.owned_root or None,
                                      exact_paths=(exact if exact_requested else None)):
            print(copy)
        return
    context = json.loads(Path(args.context).read_text())
    latest = Path(context['root']) / 'sprint-context.json'
    if args.collect and latest.is_file():
        candidate = json.loads(latest.read_text())
        if candidate.get('sha') == context.get('sha'): context = candidate
    log = collect(context, args.stage, args.app_log)
    if args.collect:
        print(json.dumps({'log': log}))
        return
    report_path = Path.home() / 'Library/Logs/OkilumSprint/last-sprint-report.txt'
    report_path.parent.mkdir(parents=True, exist_ok=True)
    report_path.write_text(log)
    report_path.chmod(0o600)
    try:
        receipt = send(context, args.stage, log)
        print('Sprint report: ' + receipt['issue_url'])
    except Exception as error:
        print(f'Sprint report could not be delivered ({type(error).__name__}); kept at {report_path}', file=__import__('sys').stderr)
        raise SystemExit(1)


if __name__ == '__main__':
    main()
SPRINT_REPORTER
write_context() {
    local now
    now=$(date +%s)
    python3 - "$context" "$root" "$app" "$branch" "$sha" "$stage" "$((now - started))" "$((now - stage_started))" "$log" "$run_log" <<'CONTEXT'
import json, pathlib, sys
path, root, app, branch, sha, stage, total, elapsed, log, run_log = sys.argv[1:]
p = pathlib.Path(path)
previous = json.loads(p.read_text()) if p.exists() else {}
durations = previous.get('durations', {})
durations[stage] = int(elapsed)
p.write_text(json.dumps(dict(root=root, app=app, branch=branch, sha=sha, stage=stage,
                            duration_seconds=int(total), durations=durations,
                            build_log=log, stage_log=run_log)))
CONTEXT
}
set_stage() {
    write_context
    stage=$1
    stage_started=$(date +%s)
    write_context
    printf '\nSprint stage: %s\n' "$stage"
}
restore_sprint_app() {
    local restore_src='' swap_rc=0 state=${swap_state:-} aside
    reconcile_exchanging_state || true
    state=${swap_state:-}
    if (( ! restore_on_failure )); then
        return 0
    fi
    # Safety gates when invoked from a full Sprint run (not standalone unit tests):
    # refuse to touch an unrelated app or a running process / unavailable ps.
    if [[ -n $state && -n ${reporter:-} && -f $reporter ]]; then
        if [[ -e $app ]]; then
            local running_target
            if ! verify_target_bundle_path "$app"; then
                return 1
            fi
            if ! running_target=$(bundle_processes okilum); then
                echo 'Sprint rollback skipped: process list unavailable; backup and journal preserved.' >&2
                return 1
            fi
            if [[ -n $running_target ]]; then
                printf 'Sprint rollback skipped: %s is running; backup and journal preserved.\n' "$app" >&2
                return 1
            fi
        fi
    fi
    case $state in
        none)
            restore_on_failure=0
            swap_started_by_this_run=0
            return 0
            ;;
        exchanged)
            if [[ -n ${staged_next:-} && -e $staged_next && ! -L $staged_next ]]; then
                restore_src=$staged_next
            elif [[ -n ${backup:-} && -e $backup && ! -L $backup ]]; then
                restore_src=$backup
            fi
            ;;
        moved_to_backup|swapped|'')
            if [[ -n ${backup:-} && -e $backup && ! -L $backup ]]; then
                restore_src=$backup
            fi
            ;;
        fresh_installed)
            restore_src=''
            ;;
    esac
    if [[ -n $restore_src ]]; then
        if [[ -e $app ]]; then
            if [[ -n ${reporter:-} && -f $reporter ]]; then
                python3 "$reporter" --atomic-swap "$restore_src" "$app" 2>/dev/null || swap_rc=$?
            else
                swap_rc=2
            fi
            if ((swap_rc == 0)); then
                rm -rf "$restore_src" || true
            else
                if [[ -n ${app_work_dir:-} ]]; then
                    mkdir -p "$app_work_dir" || return 1
                    aside="$app_work_dir/rejected-Okilum.app.$$"
                else
                    aside="${app}.rejected.$$"
                fi
                mv "$app" "$aside" || return 1
                if ! mv "$restore_src" "$app"; then
                    mv "$aside" "$app" 2>/dev/null || true
                    return 1
                fi
                rm -rf "$aside" || true
            fi
        else
            mv "$restore_src" "$app" || return 1
        fi
    elif [[ $state == fresh_installed || $state == '' ]]; then
        rm -rf "$app" || return 1
    else
        # Rollback was armed for an existing-target swap, but no restore source was found:
        # keep the journal intact rather than clearing it without restoring.
        return 1
    fi
    if [[ -n ${swap_state_file:-} && -n ${reporter:-} && -f $reporter ]]; then
        clear_swap_state || true
    fi
    if [[ -x ${lsregister:-} ]]; then "$lsregister" -f "$app" >/dev/null 2>&1 || true; fi
    restore_on_failure=0
    swap_state=none
    swap_started_by_this_run=0
    echo 'Rejected Sprint installation removed; previous app restored when available.'
}
reconcile_exchanging_state() {
    local state_line phase prev_ino conf_ino _ cur_staged_ino cur_backup_ino
    (( ${swap_started_by_this_run:-0} )) || return 0
    [[ -n ${swap_state_file:-} && -f $swap_state_file && -n ${reporter:-} && -f $reporter ]] || return 0
    state_line=$(python3 "$reporter" --swap-state read "$swap_state_file" "$app" 2>/dev/null || printf 'none\t0\t\t\t')
    IFS=$'\t' read -r phase _ prev_ino _ conf_ino <<< "$state_line"
    if [[ ( $phase == exchanging || $phase == moving_to_backup ) && -n $prev_ino ]]; then
        if [[ $phase == exchanging && -n ${staged_next:-} && -e $staged_next ]]; then
            cur_staged_ino=$(python3 "$reporter" --inode "$staged_next" 2>/dev/null || true)
            if [[ $cur_staged_ino == "$prev_ino" ]]; then
                swap_state=exchanged
                restore_on_failure=1
                if [[ -n $conf_ino && -n ${backup:-} && $(python3 "$reporter" --inode "$backup" 2>/dev/null || true) == "$conf_ino" ]]; then
                    if [[ -e $app ]]; then
                        local running_target
                        verify_target_bundle_path "$app" || return 1
                        running_target=$(bundle_processes okilum) || return 1
                        [[ -z $running_target ]] || return 1
                    fi
                    restore_bundle_from_path "$staged_next" "interrupted exchange on exit" || return 1
                    write_swap_state deferred_launch_confirm 1 || true
                    restore_on_failure=0
                    swap_state=none
                    swap_started_by_this_run=0
                    return 0
                fi
                return 0
            fi
        fi
        # TERM can arrive after moving the previous bundle but before updating
        # the in-memory state in either swap path.
        if [[ -n ${backup:-} && -e $backup ]]; then
            cur_backup_ino=$(python3 "$reporter" --inode "$backup" 2>/dev/null || true)
            if [[ $cur_backup_ino == "$prev_ino" ]]; then
                swap_state=swapped
                restore_on_failure=1
                return 0
            fi
        fi
    fi
}
staged_next_holds_previous_bundle() {
    local state_line phase prev_ino conf_ino _ cur_staged_ino
    [[ -n ${staged_next:-} && -e $staged_next && -n ${swap_state_file:-} && -f $swap_state_file && -n ${reporter:-} && -f $reporter ]] || return 1
    state_line=$(python3 "$reporter" --swap-state read "$swap_state_file" "$app" 2>/dev/null || printf 'none\t0\t\t\t')
    IFS=$'\t' read -r phase _ prev_ino _ conf_ino <<< "$state_line"
    cur_staged_ino=$(python3 "$reporter" --inode "$staged_next" 2>/dev/null || true)
    [[ -n $cur_staged_ino && ( ( $phase == exchanging && -n $prev_ino && $cur_staged_ino == "$prev_ino" ) || ( -n $conf_ino && $cur_staged_ino == "$conf_ino" ) ) ]]
}
target_work_dir_for() {
    local candidate=${1%/} parent key
    parent=${candidate%/*}
    key=$(python3 "$reporter" --target-key "$candidate")
    printf '%s/.okilum-sprint-%s.noindex\n' "$parent" "$key"
}
init_swap_paths() {
    app_dir=${app%/*}
    app_work_dir=$(target_work_dir_for "$app")
    staged_next="$app_work_dir/next-Okilum.app"
    backup="$app_work_dir/previous-Okilum.app"
    swap_state_file="$app_work_dir/swap-state.json"
    sprint_manifest="${root:-}/$STAGE_DIR/sprint-created-bundles.txt"
    legacy_backup=''
    if [[ -n ${root:-} ]] && python3 "$reporter" --legacy-backup-matches "$root" "$app" 2>/dev/null; then
        legacy_backup="$root/$STAGE_DIR/previous-Okilum.app"
    fi
}
record_sprint_bundle() {
    local path=${1:-}
    [[ -n $path && -n ${sprint_manifest:-} ]] || return 0
    mkdir -p "${sprint_manifest%/*}"
    if [[ ! -f $sprint_manifest ]] || ! grep -qxF "$path" "$sprint_manifest" 2>/dev/null; then
        printf '%s\n' "$path" >> "$sprint_manifest"
    fi
}
is_sprint_recorded_bundle() {
    local path=${1:-}
    [[ -n $path ]] || return 1
    if [[ -n ${sprint_manifest:-} && -f $sprint_manifest ]] && grep -qxF "$path" "$sprint_manifest" 2>/dev/null; then
        return 0
    fi
    if (( staged_next_owned )) && [[ -n ${staged_next:-} && $path == "$staged_next" ]]; then
        return 0
    fi
    return 1
}
write_swap_state() {
    local phase=$1 had_previous=${2:-0}
    [[ -n ${swap_state_file:-} ]] || return 0
    python3 "$reporter" --swap-state write "$swap_state_file" "$app" "$phase" "$had_previous" "${staged_next:-}" "${backup:-}"
}
clear_swap_state() {
    [[ -n ${swap_state_file:-} ]] || return 0
    python3 "$reporter" --swap-state clear "$swap_state_file"
}
bundle_is_complete() {
    [[ -n ${1:-} && -d $1 && ! -L $1 && -f $1/Contents/Info.plist && -e $1/Contents/MacOS/okilum ]]
}
bundle_is_valid() {
    bundle_is_complete "${1:-}" &&
        python3 "$reporter" --verify-bundle-id "$1" "${SPRINT_BUNDLE_ID:-com.befeast.okilum}"
}
has_validated_recovery_backup() {
    local candidate=${1%/} work cand_backup cand_staged cand_state state_line phase prev_ino _
    work=$(target_work_dir_for "$candidate")
    cand_backup="$work/previous-Okilum.app"
    cand_staged="$work/next-Okilum.app"
    cand_state="$work/swap-state.json"
    if bundle_is_valid "$cand_backup"; then
        return 0
    fi
    if [[ -f $cand_state ]]; then
        state_line=$(python3 "$reporter" --swap-state read "$cand_state" "$candidate" 2>/dev/null || true)
        IFS=$'\t' read -r phase _ prev_ino _ <<< "$state_line"
        if [[ $phase == exchanging && -n $prev_ino ]] && bundle_is_valid "$cand_staged"; then
            if [[ $(python3 "$reporter" --inode "$cand_staged") == "$prev_ino" ]]; then
                return 0
            fi
        fi
    fi
    if [[ -n ${root:-} ]] && python3 "$reporter" --legacy-backup-matches "$root" "$candidate" 2>/dev/null &&
          bundle_is_valid "$root/$STAGE_DIR/previous-Okilum.app"; then
        return 0
    fi
    return 1
}
running_app_bundles() {
    local uid processes pid owner command bundle seen=''
    uid=$(id -u)
    if ! processes=$(ps -axo pid=,uid=,comm= 2>/dev/null); then
        echo 'Process list unavailable; refusing to guess active Okilum target.' >&2
        return 1
    fi
    while read -r pid owner command; do
        [[ $owner == "$uid" ]] || continue
        case $command in
            *.app/Contents/MacOS/okilum)
                bundle=${command%/Contents/MacOS/okilum}
                case $bundle in
                    /Volumes/*|*.noindex/*) continue ;;
                esac
                if [[ -n ${root:-} && ( $bundle == "$root" || $bundle == "$root/"* ) ]]; then
                    continue
                fi
                if [[ $seen != *$'\n'"$bundle"$'\n'* ]]; then
                    seen="$seen"$'\n'"$bundle"$'\n'
                    printf '%s\n' "$bundle"
                fi
                ;;
        esac
    done <<< "$processes"
}
verify_target_bundle_path() {
    local candidate=${1%/} id_status
    if [[ $candidate != /* || $candidate != *.app || $candidate == / || $candidate == "$HOME" ]]; then
        printf 'Invalid Sprint target bundle path: %s (must be an absolute .app path)\n' "$1" >&2
        return 1
    fi
    if [[ -L $candidate || -L ${candidate%/*} ]]; then
        printf 'Refusing symlink target bundle path: %s\n' "$candidate" >&2
        return 1
    fi
    if [[ -e $candidate && ! -d $candidate ]]; then
        printf 'Sprint target path is not a bundle directory: %s\n' "$candidate" >&2
        return 1
    fi
    if [[ -e $candidate ]]; then
        id_status=$(python3 "$reporter" --bundle-id-status "$candidate" "${SPRINT_BUNDLE_ID:-com.befeast.okilum}")
        case $id_status in
            match) ;;
            mismatch)
                printf 'Refusing Sprint target with conflicting CFBundleIdentifier (expected %s): %s\n' \
                    "${SPRINT_BUNDLE_ID:-com.befeast.okilum}" "$candidate" >&2
                return 1
                ;;
            *)
                if ! has_validated_recovery_backup "$candidate"; then
                    printf 'Refusing incomplete Sprint target without validated recovery backup: %s\n' "$candidate" >&2
                    return 1
                fi
                ;;
        esac
    fi
}
# A test or review copy that happens to be open is never the target while the
# installed app exists. Sprint used to update such a copy in place; macOS then
# reopened it after a restart, and Sync, which belongs to the installed app,
# refused to start. The open copy defers the swap (check_no_other_running_instances).
# -ef: the installed app reported by another spelling of its path (symlinked
# parent, letter case) is still that app, and its processes are found only by the
# spelling they run from. A link at an install path is not an installed app. An
# absent or damaged app with a validated backup counts as installed, so its
# recovery is not skipped for the open copy.
runs_beside_installed_app() {
    local installed="$HOME/Applications/Okilum.app" place
    for place in "$installed" "$legacy_app"; do
        if [[ ! -L $place && $1 -ef $place ]]; then return 1; fi
    done
    # A link there is selected too: the target check then refuses it by name.
    [[ -L $installed ]] || bundle_is_valid "$installed" || has_validated_recovery_backup "$installed"
}
resolve_target_app() {
    local default_app="$HOME/Applications/Okilum.app"
    local running_out running=() line
    if [[ -n ${OKILUM_SPRINT_APP:-} ]]; then
        verify_target_bundle_path "$OKILUM_SPRINT_APP" || return 1
        app=${OKILUM_SPRINT_APP%/}
        init_swap_paths
        return 0
    fi
    if ! running_out=$(running_app_bundles); then
        return 1
    fi
    while IFS= read -r line; do
        [[ -n $line ]] && running+=("$line")
    done <<< "$running_out"
    if ((${#running[@]} > 1)); then
        printf 'Multiple Okilum instances are running; quit the extra copy or set OKILUM_SPRINT_APP:\n' >&2
        printf '  %s\n' "${running[@]}" >&2
        return 1
    elif ((${#running[@]} == 1)) && ! runs_beside_installed_app "${running[0]}"; then
        verify_target_bundle_path "${running[0]}" || return 1
        app=${running[0]}
        init_swap_paths
        return 0
    fi
    app="$default_app"
    # Keep default_app if an interrupted swap left a validated backup for it.
    # A broken link there is refused below, not replaced by the legacy app.
    if [[ ! -e $app && ! -L $app ]] && ! has_validated_recovery_backup "$default_app" &&
          [[ -e $legacy_app/Contents && -w ${legacy_app%/*} && -w $legacy_app ]]; then
        app=$legacy_app
    fi
    verify_target_bundle_path "$app" || return 1
    init_swap_paths
}
check_no_other_running_instances() {
    local running_out canon_app line canon_line
    if ! running_out=$(running_app_bundles); then
        echo 'Sprint deferred: process list unavailable; the next delivery tick retries.'
        return "$SPRINT_DEFERRED"
    fi
    canon_app=$(python3 "$reporter" --canonical-target "$app")
    while IFS= read -r line; do
        [[ -n $line ]] || continue
        canon_line=$(python3 "$reporter" --canonical-target "$line")
        if [[ $canon_line != "$canon_app" ]]; then
            printf 'Sprint deferred: another Okilum instance is running at %s; quit it, the next delivery tick retries.\n' "$line"
            return "$SPRINT_DEFERRED"
        fi
    done <<< "$running_out"
}
check_target_writable() {
    local target=${1:-$app} parent ancestor work
    parent=${target%/*}
    work=$(target_work_dir_for "$target")
    if [[ -L $target || -L $parent || -L $work ]]; then
        printf 'Refusing symlink in Sprint target path: %s\n' "$target" >&2
        return 1
    fi
    if [[ -e $parent ]]; then
        if [[ ! -d $parent || ! -w $parent ]]; then
            printf 'Sprint target directory is not writable: %s (target %s)\n' "$parent" "$target" >&2
            return 1
        fi
    else
        ancestor=$parent
        while [[ ! -e $ancestor && $ancestor != / ]]; do
            ancestor=${ancestor%/*}
            [[ -n $ancestor ]] || ancestor=/
        done
        if [[ ! -d $ancestor || ! -w $ancestor ]]; then
            printf 'Cannot create Sprint target directory %s: %s is not writable\n' "$parent" "$ancestor" >&2
            return 1
        fi
    fi
    if [[ -e $target && ! -w $target ]]; then
        printf 'Sprint target bundle is not writable: %s\n' "$target" >&2
        return 1
    fi
    if [[ -e $work && ( ! -d $work || ! -w $work ) ]]; then
        printf 'Sprint staging directory is not writable: %s\n' "$work" >&2
        return 1
    fi
}
restore_bundle_from_path() {
    local src=$1 reason=$2 broken swap_rc=0
    if [[ ! -e $app ]]; then
        mkdir -p "$app_dir" || return 1
        mv "$src" "$app" || return 1
    else
        python3 "$reporter" --atomic-swap "$src" "$app" 2>/dev/null || swap_rc=$?
        if ((swap_rc == 0)); then
            rm -rf "$src" || true
        else
            mkdir -p "$app_work_dir" || return 1
            broken="$app_work_dir/broken-Okilum.app.$$"
            mv "$app" "$broken" || return 1
            if ! mv "$src" "$app"; then
                mv "$broken" "$app" 2>/dev/null || true
                return 1
            fi
            rm -rf "$broken" || true
        fi
    fi
    if [[ -x ${lsregister:-} ]]; then "$lsregister" -f "$app" >/dev/null 2>&1 || true; fi
    printf 'Recovered interrupted Sprint swap (%s): restored %s from %s\n' "$reason" "$app" "$src"
}
recover_interrupted_swap() {
    local state_line phase prev_ino conf_ino _ app_ino cur_staged_ino cur_bak_ino='' found_backup='' has_confirmed=0 running_target
    verify_target_bundle_path "$app" || return 1
    state_line=$(python3 "$reporter" --swap-state read "${swap_state_file:-}" "$app" 2>/dev/null || printf 'none\t0\t\t\t')
    IFS=$'\t' read -r phase _ prev_ino _ conf_ino <<< "$state_line"
    if [[ -n ${backup:-} && -e $backup ]]; then
        cur_bak_ino=$(python3 "$reporter" --inode "$backup" 2>/dev/null || true)
        if [[ -n $conf_ino && $cur_bak_ino == "$conf_ino" ]] && bundle_is_valid "$backup"; then
            has_confirmed=1
        fi
    fi
    # Recover only when neither the app nor Sparkle can be changing the target.
    ensure_target_not_running() {
        if ! python3 "$reporter" --sparkle-quiet "$app"; then
            echo 'Sprint deferred: Sparkle installer is active or process list is unavailable.'
            return "$SPRINT_DEFERRED"
        fi
        if [[ -e $app ]]; then
            if ! running_target=$(bundle_processes okilum); then
                echo 'Sprint deferred: process list unavailable before recovery.'
                return "$SPRINT_DEFERRED"
            fi
            if [[ -n $running_target ]]; then
                printf 'Sprint deferred: %s is running; skipping recovery replacement.\n' "$app"
                return "$SPRINT_DEFERRED"
            fi
        fi
    }
    case $phase in
        exchanging)
            app_ino=$(python3 "$reporter" --inode "$app")
            cur_staged_ino=$(python3 "$reporter" --inode "$staged_next")
            if [[ -n $prev_ino && $cur_staged_ino == "$prev_ino" ]] && bundle_is_valid "$staged_next"; then
                ensure_target_not_running || return $?
                restore_bundle_from_path "$staged_next" "interrupted after atomic exchange" || return 1
                if ((has_confirmed)); then
                    write_swap_state deferred_launch_confirm 1 || return 1
                else
                    clear_swap_state || return 1
                fi
                return 0
            elif [[ -n $prev_ino && $cur_bak_ino == "$prev_ino" ]] && bundle_is_valid "$backup"; then
                ensure_target_not_running || return $?
                restore_bundle_from_path "$backup" "interrupted after saving the exchanged bundle" || return 1
                clear_swap_state || return 1
                return 0
            elif [[ -n $prev_ino && $app_ino == "$prev_ino" ]] && bundle_is_valid "$app"; then
                rm -rf "$staged_next" || return 1
                if ((has_confirmed)); then
                    write_swap_state deferred_launch_confirm 1 || return 1
                else
                    clear_swap_state || return 1
                fi
                return 0
            fi
            ;;
        moving_to_backup|unconfirmed)
            if bundle_is_valid "${backup:-}" &&
                [[ -z $prev_ino || $(python3 "$reporter" --inode "$backup") == "$prev_ino" ]]; then
                ensure_target_not_running || return $?
                restore_bundle_from_path "$backup" "interrupted before confirmation ($phase)" || return 1
                clear_swap_state || return 1
                return 0
            fi
            ;;
        deferred_launch_confirm)
            if [[ ! -e $app ]] || ! bundle_is_valid "$app"; then
                if bundle_is_valid "${backup:-}"; then
                    ensure_target_not_running || return $?
                    restore_bundle_from_path "$backup" "missing or partial target after deferred check" || return 1
                    clear_swap_state || return 1
                    return 0
                fi
            fi
            return 0
            ;;
    esac
    if bundle_is_valid "${backup:-}"; then
        found_backup=$backup
    elif bundle_is_valid "${legacy_backup:-}"; then
        found_backup=$legacy_backup
    fi
    [[ -n $found_backup ]] || return 0
    if [[ ! -e $app ]] || ! bundle_is_valid "$app"; then
        ensure_target_not_running || return $?
        restore_bundle_from_path "$found_backup" "missing or partial target" || return 1
        clear_swap_state || return 1
    fi
}
# The New draft shortcut works after Quit only if the bundle carries both files
# (#3473): without the plist the app reports the agent as unavailable. A branch
# from before the helper crate has neither.
draft_shortcut_is_staged() {
    local file
    [[ -f ${root:-}/src/crates/okilum-draft-shortcut/Cargo.toml ]] || return 0
    for file in Contents/MacOS/okilum-draft-shortcut \
            Contents/Library/LaunchAgents/com.befeast.okilum.draft-shortcut.plist; do
        if [[ ! -f $1/$file ]]; then
            printf 'Staged Sprint bundle has no %s: %s\n' "$file" "$1" >&2
            return 1
        fi
    done
}
stage_next_bundle() {
    mkdir -p "$app_work_dir"
    staged_next_owned=1
    rm -rf "$staged_next"
    record_sprint_bundle "$staged_next"
    ditto "$bundle_stage" "$staged_next"
    draft_shortcut_is_staged "$staged_next" || return 1
    plutil -lint "$staged_next/Contents/Info.plist"
    codesign --verify --deep --strict -v "$staged_next"
    unregister "$staged_next"
}
prepare_pre_swap_visual_helper() {
    [[ ${OKILUM_SPRINT_VISUAL_CHECK:-0} == 1 ]] || return 0
    if sprint_no_launch; then return 0; fi
    if [[ -z ${visual_probe:-} || ! -f $visual_probe ]]; then
        echo 'Sprint visual check: visual check did not run: probe script missing.'
        return 0
    fi
    local -a prep_args=(--cache-dir "$root/cache")
    if [[ -n ${OKILUM_SPRINT_VISUAL_HELPER:-} ]]; then
        prep_args+=(--helper "$OKILUM_SPRINT_VISUAL_HELPER")
    fi
    python3 "$visual_probe" prepare "${prep_args[@]}" || true
}
recheck_before_swap() {
    local other_rc remaining
    if ((CLOSED_BY_SPRINT)) && ! app_is_idle; then
        defer_for_user "$APP_IDLE" replacement || true
        return "$SPRINT_DEFERRED"
    fi
    if ! remaining=$(bundle_processes okilum) || [[ -n $remaining ]]; then
        echo 'Sprint deferred: Okilum started or process state changed during the pre-swap visual check.'
        return "$SPRINT_DEFERRED"
    fi
    other_rc=0; check_no_other_running_instances || other_rc=$?
    if ((other_rc == SPRINT_DEFERRED)); then return "$SPRINT_DEFERRED"; fi
    ((other_rc == 0)) || return "$other_rc"
    snapshot_bundle_helpers
    if ! python3 "$reporter" --sparkle-quiet "$app"; then
        echo 'Sprint deferred: Sparkle installer appeared during the pre-swap visual check or process list is unavailable.'
        return "$SPRINT_DEFERRED"
    fi
    return 0
}
run_pre_swap_visual_check() {
    [[ ${OKILUM_SPRINT_VISUAL_CHECK:-0} == 1 ]] || return 0
    if sprint_no_launch; then
        echo 'Sprint visual check: skipped (OKILUM_SPRINT_NO_LAUNCH=1).'
        return 0
    fi
    if [[ -z ${visual_probe:-} || ! -f $visual_probe ]]; then
        echo 'Sprint visual check: visual check did not run: probe script missing.'
        return 0
    fi
    local status_file="$bootstrap/visual-status"
    rm -f "$status_file"
    local -a lock_args=(--cache-dir "$root/cache")
    local -a run_args=(--cache-dir "$root/cache" --evidence-dir "$root/visual-check" --status-file "$status_file")
    if [[ -n ${OKILUM_SPRINT_VISUAL_HELPER:-} ]]; then
        lock_args+=(--helper "$OKILUM_SPRINT_VISUAL_HELPER")
        run_args+=(--helper "$OKILUM_SPRINT_VISUAL_HELPER")
    fi
    # Check screen lock before acquiring a focus lease so locked screens never block install.
    if python3 "$visual_probe" screen-locked "${lock_args[@]}"; then
        echo 'Sprint visual check: skipped (screen locked); proceeding with install.'
        return 0
    fi
    if ! command -v machine-lease >/dev/null; then
        echo 'Sprint visual check: visual check did not run: machine-lease is unavailable.'
        return 0
    fi
    set_stage visual-check
    local visual_rc=0 visual_status=''
    machine-lease run --machine m4 --project okilum --what 'Sprint pre-swap visual check' \
        --minutes 2 --need focus -- python3 "$visual_probe" run "$staged_next" "${build:-0}" \
        "${run_args[@]}" || visual_rc=$?
    if [[ -f $status_file ]]; then
        IFS= read -r visual_status < "$status_file" || true
    fi
    if [[ $visual_status == DEFERRED ]]; then
        echo 'Sprint deferred: pre-swap visual check deferred (running Okilum detected).'
        return "$SPRINT_DEFERRED"
    fi
    # sprint_visual.py reserves 65 for FAILED even if writing the status failed.
    # Lease refusal, expiry (SIGTERM) and generic runner errors remain tool errors.
    if [[ $visual_status == FAILED ]] || ((visual_rc == 65)); then
        echo 'Sprint visual check FAILED; installed Okilum was not replaced.' >&2
        return 1
    fi
    if ((visual_rc != 0)); then
        # Probe exited without recording FAILED/DEFERRED (for example machine-lease refused focus).
        printf 'Sprint visual check: visual check did not run: focus lease or runner exited %s.\n' "$visual_rc"
        return 0
    fi
    return 0
}
swap_sprint_bundle() {
    local swap_rc=0
    verify_target_bundle_path "$app" || return 1
    if ! bundle_is_valid "$staged_next"; then
        printf 'Staged Sprint bundle is missing or incomplete: %s\n' "$staged_next" >&2
        return 1
    fi
    swap_state=none
    restore_on_failure=0
    if [[ -e $app ]]; then
        if [[ ${OKILUM_SPRINT_FORCE_FALLBACK_SWAP:-0} == 1 ]]; then
            swap_rc=2
        else
            swap_started_by_this_run=1
            write_swap_state exchanging 1
            python3 "$reporter" --atomic-swap "$staged_next" "$app" || swap_rc=$?
        fi
        if ((swap_rc == 0)); then
            # Atomic swap succeeded: $app is now the new bundle and $staged_next holds the previous bundle.
            swap_state=exchanged
            restore_on_failure=1
            # The rollback source is what was installed at the exchange.
            rm -rf "$backup"
            mv "$staged_next" "$backup"
            record_sprint_bundle "$backup"
            swap_state=swapped
            write_swap_state unconfirmed 1
            unregister "$backup"
        elif ((swap_rc == 2)); then
            # Fallback: same-volume rename window (no copy while target is absent).
            swap_started_by_this_run=1
            rm -rf "$backup"
            write_swap_state moving_to_backup 1
            mv "$app" "$backup"
            swap_state=moved_to_backup
            restore_on_failure=1
            record_sprint_bundle "$backup"
            mv "$staged_next" "$app"
            swap_state=swapped
            write_swap_state unconfirmed 1
            unregister "$backup"
        else
            # Atomic exchange failed without moving $app: keep working bundle untouched.
            clear_swap_state || true
            swap_state=none
            restore_on_failure=0
            swap_started_by_this_run=0
            return "$swap_rc"
        fi
    else
        mkdir -p "$app_dir"
        swap_started_by_this_run=1
        mv "$staged_next" "$app"
        swap_state=fresh_installed
        restore_on_failure=1
        write_swap_state fresh_unconfirmed 0
    fi
    plutil -lint "$app/Contents/Info.plist"
    codesign --verify --deep --strict -v "$app"
    unregister "$bundle_stage" "$staged_next" "$backup"
}
startup_measurement_is_confirmed() {
    [[ ${1:-} =~ ^start[[:space:]][0-9]+(\.[0-9]+)?/[0-9]+(\.[0-9]+)?[[:space:]]ms[[:space:]]·[[:space:]]START[[:space:]]OK([[:space:]]|$) ]]
}
confirm_sprint_launch() {
    # Fast CLI verification (--build-info). Does NOT delete $backup or disarm
    # rollback: the previous bundle stays preserved until real GUI startup is observed.
    if python3 "$reporter" --confirm-launch "$app" "${build:-0}"; then
        printf 'Sprint binary verified (--build-info): %s (build %s); awaiting GUI startup confirmation.\n' "$app" "${build:-unknown}"
        return 0
    fi
    printf 'Sprint launch verification failed; previous app backup retained at %s\n' "${backup:-none}" >&2
    return 1
}
finalize_sprint_launch() {
    local outcome=$1
    case $outcome in
        confirmed)
            restore_on_failure=0
            swap_state=none
            swap_started_by_this_run=0
            clear_swap_state || true
            if [[ -n ${backup:-} && -e $backup ]]; then
                unregister "$backup"
                rm -rf "$backup"
            fi
            printf 'Sprint GUI launch confirmed: %s (build %s); previous backup cleared.\n' "$app" "${build:-unknown}"
            ;;
        deferred)
            restore_on_failure=0
            swap_state=none
            swap_started_by_this_run=0
            if [[ -n ${backup:-} && -e $backup ]]; then
                write_swap_state deferred_launch_confirm 1 || true
                printf 'Sprint GUI launch check deferred; previous app backup preserved at %s\n' "$backup"
            else
                clear_swap_state || true
            fi
            ;;
        failed)
            printf 'Sprint GUI launch check failed; previous app backup preserved at %s\n' "${backup:-none}" >&2
            return 1
            ;;
    esac
}
# Bundle copies Sprint itself creates/stages must not stay registered next to $app:
# with several com.befeast.okilum bundles SMAppService and Sync helper registration
# pick the wrong one (04.11). Unregister ONLY exact paths Sprint created (#3311).
unregister() {
    local path
    [[ -x $lsregister ]] || return 0
    for path in "$@"; do
        [[ -n $path ]] || continue
        is_sprint_recorded_bundle "$path" || continue
        "$lsregister" -u "$path" >/dev/null 2>&1 || true
    done
}
keep_one_registration() {
    local copies copy
    if [[ ! -x $lsregister ]]; then echo 'lsregister not found: LaunchServices left as is.'; return 0; fi
    "$lsregister" -f "$app" >/dev/null 2>&1 || true
    [[ -n ${sprint_manifest:-} && -f $sprint_manifest ]] || return 0
    copies=$("$lsregister" -dump 2>/dev/null | python3 "$reporter" \
        --registered-copies "$SPRINT_BUNDLE_ID" "$app" \
        --exact-paths-file "$sprint_manifest") || copies=
    while IFS= read -r copy; do
        [[ -n $copy ]] || continue
        "$lsregister" -u "$copy" >/dev/null 2>&1 || true
        printf 'LaunchServices: unregistered %s\n' "$copy"
    done <<< "$copies"
}
# A lock left by a build that died (crash, closed Terminal, reboot) is taken
# over; a live build keeps it. Owner = pid + start time, so a reused pid is stale.
process_start() { ps -o lstart= -p "$1" 2>/dev/null | sed 's/^ *//;s/ *$//'; }
acquire_lock() {
    local lock=$1 owner pid since age
    if mkdir "$lock" 2>/dev/null; then
        printf '%s %s\n' "$$" "$(process_start $$)" > "$lock/owner"
        return 0
    fi
    owner=$(cat "$lock/owner" 2>/dev/null || true)
    pid=${owner%% *}
    since=${owner#* }
    if [[ -n $owner ]]; then
        if [[ $pid =~ ^[0-9]+$ ]] && kill -0 "$pid" 2>/dev/null && [[ $(process_start "$pid") == "$since" ]]; then
            echo "A build is already running (pid $pid, lock $lock)." >&2
            return 1
        fi
    else
        # No owner record: a lock from an older script version, or one created
        # this instant. Only an old one can be stale.
        age=$(($(date +%s) - $(stat -c %Y "$lock" 2>/dev/null || stat -f %m "$lock" 2>/dev/null || date +%s)))
        if ((age < 7200)); then
            echo "A build may be running (lock $lock without an owner, ${age}s old). Remove it if none is." >&2
            return 1
        fi
    fi
    # Rename first: of two builds that both saw a stale lock, only one wins.
    mv "$lock" "$lock.stale.$$" 2>/dev/null || { echo "Lock $lock changed hands; retry." >&2; return 1; }
    rm -rf "$lock.stale.$$"
    echo "Removed a stale build lock (${owner:-no owner})."
    mkdir "$lock" 2>/dev/null || { echo "Another build took $lock." >&2; return 1; }
    printf '%s %s\n' "$$" "$(process_start $$)" > "$lock/owner"
}
# Defer for a busy build.lock or a Sprint waiting for Okilum to close.
acquire_sprint_lock() {
    local lock=$1 waiting owner pid since age
    if acquire_lock "$lock"; then return 0; fi
    if waiting=$(cat "$lock/waiting" 2>/dev/null); then
        printf 'Sprint deferred: %s waits for Okilum to close.\n' "$waiting" >&2
        return "$SPRINT_DEFERRED"
    fi
    if [[ $lock == "$root/build.lock" && -d $lock ]]; then
        owner=$(cat "$lock/owner" 2>/dev/null || true)
        pid=${owner%% *}
        since=${owner#* }
        if [[ -n $owner ]]; then
            if [[ $pid =~ ^[0-9]+$ ]] && kill -0 "$pid" 2>/dev/null && [[ $(process_start "$pid") == "$since" ]]; then
                sprint_deferred_reason='build.lock is busy'
                return "$SPRINT_DEFERRED"
            fi
        else
            age=$(($(date +%s) - $(stat -c %Y "$lock" 2>/dev/null || stat -f %m "$lock" 2>/dev/null || date +%s)))
            if ((age < 7200)); then
                sprint_deferred_reason='build.lock is busy'
                return "$SPRINT_DEFERRED"
            fi
        fi
    fi
    return 1
}
# The script runs from origin/main against any branch (README): a branch from
# before okilum-macos-bundle-tools (#2880) still has the old examples, which
# link dev-dependencies but produce the same bytes. Prints the cargo argv.
sprint_bundle_tool() {
    local tool=$1
    if [[ -f crates/okilum-macos-bundle-tools/Cargo.toml ]]; then
        printf '%s\n' cargo run --locked --profile sprint --target aarch64-apple-darwin \
            -p okilum-macos-bundle-tools --bin "$tool" --
    elif [[ $tool == okilum-launch-agent-plist ]]; then
        printf '%s\n' cargo run --locked --profile sprint --target aarch64-apple-darwin \
            -p okilum-sync-controller --example bundled_plist --
    else
        printf '%s\n' env DYLD_FRAMEWORK_PATH="$PWD/vendor/sparkle" cargo run --locked --profile sprint \
            --target aarch64-apple-darwin -p okilum-shell --example macos_app_icon --
    fi
}
# Close the installed app before its bundle is replaced (Oleg, 14.11), the same
# way as the Linux beta delivery (scripts/dev/okilum-beta-deliver.py):
# - by default, ask an open Okilum to quit as soon as the build is ready;
# - a positive OKILUM_SPRINT_IDLE_NEEDED requires that many seconds of Mac
#   input idle before Quit, SIGTERM and replacement. Unknown probes defer;
# - an Okilum that the Sprint closed is opened again on every way out: after the
#   replacement, a deferral or a failure. It restores its own windows;
# - only the processes captured at the start are signalled, re-validated by
#   pid + start time + exact executable path + uid right before each signal;
# - no SIGKILL: Okilum shows no "everything is saved" state while it runs, so
#   if it is still open 30 s after SIGTERM it keeps running;
# - whenever a step cannot run, the Sprint exits SPRINT_DEFERRED (75) with the
#   build ready, and the next delivery tick retries;
# - with OKILUM_SPRINT_WAIT_FOR_CLOSE=1 it does not exit then: it keeps the
#   finished build and both locks and tries again, without a time limit, until
#   Okilum is closed or the Mac is idle. SIGTERM ends that wait cleanly.
# Quit may be answered "User canceled. (-128)" although nobody declined: while
# Sparkle holds a prepared update, applicationShouldTerminate
# (crates/okilum-shell/src/updater/bridge.m) cancels the first Quit, runs the
# updater/editor guard and then quits by itself (14.11: Quit 08:50:08,
# app_quit 08:50:11). So after any reply the Sprint waits up to 60 s for that.
# SIGTERM takes the same path as Quit from the menu (reader_recovery.rs).
SPRINT_DEFERRED=75
QUIT_WAIT=${OKILUM_SPRINT_QUIT_WAIT:-60}
IDLE_WAIT=${OKILUM_SPRINT_IDLE_WAIT:-120}
IDLE_NEEDED=${OKILUM_SPRINT_IDLE_NEEDED:-0}
TERM_GRACE=${OKILUM_SPRINT_TERM_GRACE:-30}
WAIT_FOR_CLOSE=0
if [[ ${OKILUM_SPRINT_WAIT_FOR_CLOSE:-0} == 1 ]]; then WAIT_FOR_CLOSE=1; fi
QUIT_RETRY=1800       # after a Quit that led to no replacement, leave Okilum open this long
quit_not_before=0
SYNC_HELPER=okilum-sync-supervisor
SYNC_HELPER_LABEL=com.befeast.okilum.sync
SYNC_HELPER_WAIT=${OKILUM_SPRINT_SYNC_HELPER_WAIT:-15}
SYNC_HELPER_CONFIRM_WAIT=${OKILUM_SPRINT_SYNC_HELPER_CONFIRM_WAIT:-10}
old_sync_helper=
DRAFT_HELPER=okilum-draft-shortcut
DRAFT_HELPER_LABEL=com.befeast.okilum.draft-shortcut
old_draft_helper=
CLOSED_BY_SPRINT=0    # stays 1 until Okilum is open again: reopen_closed_app
APP_ACTIVITY=unknown
APP_IDLE=0
sparkle_seen=0
remember_sparkle_installer() {
    local status=0
    ((sparkle_seen == 0)) || return 0
    python3 "$reporter" --sparkle-quiet "$app" || status=$?
    case $status in
        0) ;;
        1) sparkle_seen=1 ;;
        *)
            echo 'Sprint deferred: process list unavailable while checking for Sparkle.'
            return "$SPRINT_DEFERRED"
            ;;
    esac
}
# A stopped wait may leave Sparkle replacing the closed Okilum. Let it finish
# before Okilum opens again; a hung installer does not keep it closed for good.
await_sparkle_exit() {
    local attempt status
    for ((attempt=0; attempt<600; attempt++)); do
        status=0; python3 "$reporter" --sparkle-quiet "$app" || status=$?
        ((status == 1)) || return 0
        sleep 1
    done
    echo 'WARNING: the Sparkle installer still runs after 10 minutes.' >&2
}
sprint_no_launch() {
    [[ ${OKILUM_SPRINT_NO_LAUNCH:-0} == 1 ]]
}
# "pid start-time" of this user's processes running exactly
# $app/Contents/MacOS/$1: never a QA or staged copy, another executable of the
# bundle, or another user's session. macOS ps prints the path the process was
# started with: the full one for Okilum itself, not for a launchd agent.
bundle_processes() {
    local executable="$app/Contents/MacOS/$1" uid processes pid owner day month date time year command
    uid=$(id -u)
    if ! processes=$(ps -axo pid=,uid=,lstart=,comm= 2>/dev/null); then
        return 1
    fi
    while read -r pid owner day month date time year command; do
        if [[ $owner == "$uid" && $command == "$executable" ]]; then
            printf '%s %s %s %s %s %s\n' "$pid" "$day" "$month" "$date" "$time" "$year"
        fi
    done <<< "$processes"
}
# Captured identities ($1) that are still the same process of $app/.../$2.
live_identities() {
    local current pid start
    current=$(bundle_processes "$2") || return 1
    while read -r pid start; do
        if [[ -n $pid ]] && grep -qxF "$pid $start" <<< "$current"; then printf '%s %s\n' "$pid" "$start"; fi
    done <<< "$1"
}
identity_pids() {
    local pid rest pids=
    while read -r pid rest; do
        if [[ -n $pid ]]; then pids="$pids $pid"; fi
    done <<< "$1"
    printf '%s\n' "${pids# }"
}
installed_app_pids() {
    local procs
    procs=$(bundle_processes okilum) || return 1
    identity_pids "$procs"
}
read_app_activity() {
    local snapshot extra
    snapshot=$(python3 "$reporter" --app-activity "${SPRINT_BUNDLE_ID:-com.befeast.okilum}" 2>/dev/null) || snapshot=
    APP_ACTIVITY=unknown APP_IDLE=0
    read -r APP_ACTIVITY APP_IDLE extra <<< "$snapshot" || true
    if [[ -n $extra || ! $APP_IDLE =~ ^[0-9]+$ ]]; then
        APP_ACTIVITY=unknown APP_IDLE=0
    fi
    case $APP_ACTIVITY in
        foreground|background) ;;
        *) APP_ACTIVITY=unknown APP_IDLE=0 ;;
    esac
}
app_is_idle() {
    # Windowless mode may not open Okilum again, so it never closes one either.
    sprint_no_launch && return 1
    ((IDLE_NEEDED == 0)) && return 0
    read_app_activity
    [[ $APP_ACTIVITY != unknown ]] && ((APP_IDLE >= IDLE_NEEDED))
}
# Runs on every exit of the Sprint, with whichever bundle is installed by then
# and while the target lock is still held. It does not ask whether the user is
# back: an app that an install closed and left closed is worse than one that
# comes to the front once.
reopen_closed_app() {
    local running attempt
    ((CLOSED_BY_SPRINT)) && ! sprint_no_launch || return 0
    for ((attempt=1; ; attempt++)); do
        if running=$(bundle_processes okilum); then break; fi
        if ((attempt == 3)); then
            echo 'WARNING: process list unavailable; Okilum was asked to quit and was not opened again.' >&2
            return 0
        fi
        sleep 1
    done
    if [[ -n $running ]]; then CLOSED_BY_SPRINT=0; return 0; fi
    if open -g "$app"; then
        CLOSED_BY_SPRINT=0
        echo 'Okilum was open before the Sprint and is open again.'
    else
        echo 'WARNING: Okilum was open before the Sprint and could not be opened again.' >&2
    fi
}
# Wait up to $3 s until none of the identities $1 of executable $2 is alive.
wait_for_identities() {
    local attempt live
    for ((attempt=0; attempt<$3; attempt++)); do
        if live=$(live_identities "$1" "$2") && [[ -z $live ]]; then return 0; fi
        sleep 1
    done
    live=$(live_identities "$1" "$2") && [[ -z $live ]]
}
# $1 = idle seconds of the read that decided, $2 = the step not taken.
defer_for_user() {
    if sprint_no_launch; then
        printf 'Sprint deferred: Okilum is open and may not be reopened (OKILUM_SPRINT_NO_LAUNCH=1); Okilum was not sent %s.\n' "$2"
    elif [[ $APP_ACTIVITY == unknown ]]; then
        printf 'Sprint deferred: foreground/activity probe unavailable; Okilum was not sent %s.\n' "$2"
    else
        printf 'Sprint deferred: Okilum is open and the Mac is in use (idle %ss < %ss); Okilum was not sent %s.\n' "$1" "$IDLE_NEEDED" "$2"
    fi
    return "$SPRINT_DEFERRED"
}
stop_installed_app() {
    local captured live reply attempt activity= step=5
    if ! captured=$(bundle_processes okilum); then
        echo 'Sprint deferred: process list unavailable; Okilum was not sent Quit.'
        return "$SPRINT_DEFERRED"
    fi
    [[ -n $captured ]] || return 0
    if sprint_no_launch; then
        printf 'Okilum runs (pid %s); a windowless install leaves it open (OKILUM_SPRINT_NO_LAUNCH=1).\n' \
            "$(identity_pids "$captured")"
    elif ((IDLE_NEEDED == 0)); then
        printf 'Okilum runs (pid %s).\n' "$(identity_pids "$captured")"
    elif ((WAIT_FOR_CLOSE)); then
        printf 'Okilum runs (pid %s); waiting until it is closed or the Mac has had no input for %ss.\n' \
            "$(identity_pids "$captured")" "$IDLE_NEEDED"
    else
        printf 'Okilum runs (pid %s); waiting up to %ss until the Mac has had no input for %ss.\n' \
            "$(identity_pids "$captured")" "$IDLE_WAIT" "$IDLE_NEEDED"
    fi
    # Someone who restarts Okilum closes it only briefly: look every second then.
    if ((WAIT_FOR_CLOSE)); then step=1; fi
    for ((attempt=0; ; attempt+=step)); do
        if ((attempt % 5 == 0)); then remember_sparkle_installer || return $?; fi
        # This wait can last for hours, and the user may quit at any time.
        if ((attempt && attempt % 60 == 0)); then snapshot_bundle_helpers; fi
        if ! live=$(live_identities "$captured" okilum); then
            echo 'Sprint deferred: process list unavailable; Okilum was not sent Quit.'
            return "$SPRINT_DEFERRED"
        fi
        [[ -n $live ]] || { echo 'Okilum quit by itself.'; return 0; }
        if ((attempt % 5 == 0 && SECONDS >= quit_not_before)); then
            app_is_idle && break
            if ((! WAIT_FOR_CLOSE)) &&
                    { [[ $APP_ACTIVITY == unknown ]] || sprint_no_launch || ((attempt >= IDLE_WAIT)); }; then
                defer_for_user "$APP_IDLE" Quit; return
            fi
        fi
        sleep "$step"
    done
    if ((IDLE_NEEDED == 0)); then
        echo 'Asking Okilum to quit.'
    else
        printf 'Okilum activity: %s, idle %ss; asking Okilum to quit.\n' "$APP_ACTIVITY" "$APP_IDLE"
    fi
    CLOSED_BY_SPRINT=1
    snapshot_bundle_helpers
    # The path form targets this bundle, not a QA copy with the same bundle ID.
    if ! reply=$(osascript -e "if application \"$app\" is running then" \
            -e 'with timeout of 10 seconds' -e "tell application \"$app\" to quit" \
            -e 'end timeout' -e 'end if' 2>&1); then
        printf 'Okilum answered Quit with: %s\n' "$reply"
    fi
    printf 'Waiting up to %ss for Okilum to quit by itself.\n' "$QUIT_WAIT"
    wait_for_identities "$captured" okilum "$QUIT_WAIT" && { echo 'Okilum quit.'; return 0; }
    remember_sparkle_installer || return $?
    app_is_idle || { defer_for_user "$APP_IDLE" SIGTERM; return; }
    # Re-validated immediately before the signal: a reused pid is never signalled.
    if ! live=$(live_identities "$captured" okilum); then
        echo 'Sprint deferred: process list unavailable; Okilum was not sent SIGTERM.'
        return "$SPRINT_DEFERRED"
    fi
    [[ -n $live ]] || { echo 'Okilum quit.'; return 0; }
    if ((IDLE_NEEDED > 0)); then activity=" (activity $APP_ACTIVITY, idle ${APP_IDLE}s)"; fi
    printf 'Okilum still runs after %ss; SIGTERM pid %s%s: it saves and quits as from the menu.\n' \
        "$QUIT_WAIT" "$(identity_pids "$live")" "$activity"
    # shellcheck disable=SC2046 # one word per pid
    kill -TERM $(identity_pids "$live") 2>/dev/null || true
    wait_for_identities "$live" okilum "$TERM_GRACE" && { echo 'Okilum quit after SIGTERM.'; return 0; }
    printf 'Okilum (pid %s) still runs %ss after SIGTERM; left running, no SIGKILL (its buffers may be unsaved).\n' \
        "$(identity_pids "$(live_identities "$live" okilum || true)")" "$TERM_GRACE"
    printf 'Sprint deferred: the next delivery tick retries.\n'
    return "$SPRINT_DEFERRED"
}
# Closes Okilum for the replacement. Recheck foreground app/activity right
# before replacing the bundle.
close_for_replacement() {
    local status=0 remaining
    stop_installed_app || status=$?
    ((status == 0)) || return "$status"
    # A closed Okilum can be replaced at any time. One that the Sprint closed is
    # put back into use as soon as someone returns.
    if ((CLOSED_BY_SPRINT)) && ! app_is_idle; then
        defer_for_user "$APP_IDLE" replacement || true
        echo 'Blocked right before the replacement; the previous Okilum is still installed.'
        return "$SPRINT_DEFERRED"
    fi
    if ! remaining=$(bundle_processes okilum); then
        echo 'Sprint deferred: process list unavailable right before replacement.'
        return "$SPRINT_DEFERRED"
    fi
    if [[ -n $remaining ]]; then
        printf 'Sprint deferred: Okilum (pid %s) started during quit wait; replacement skipped.\n' "$(identity_pids "$remaining")"
        return "$SPRINT_DEFERRED"
    fi
}
# The Sync helper is a launchd agent (SMAppService, KeepAlive on failure) that
# survives the app: after a bundle replacement it keeps running the replaced
# binary (14.11: one running since 13.11 15:56). Snapshot this user's helpers of
# this target BEFORE the replacement; afterwards SIGTERM exactly those processes
# (same pid, owner and start time). The TERM handler flushes and exits for a
# restart (reader_settings_sync/health.rs restarts it the same way), and
# launchd starts it again from the new bundle. Never SIGKILL: that orphans its
# Sync runtime, which the helper lease then refuses.
# They are found by the kernel's program path, not by ps, which shows only
# "Contents/MacOS/okilum-sync-supervisor" for a launchd agent: from 19.11 to
# 27.12 every Sprint logged "none" (#4340). The path follows a renamed bundle,
# so the kept previous bundle counts too, also when an earlier Sprint left its
# helper running. The app never restarts such a helper: its file still exists.
# The restart waits until the launch outcome is settled. Before that a failed
# check brings the previous bundle back, and its helper must still be running:
# one restarted from the rejected build would go on running a deleted file.
bundle_helper() {
    local name=$1 bundle executables=()
    shift
    for bundle in "$app" "${backup:-}" "${staged_next:-}"; do
        if [[ -n $bundle ]]; then executables+=("$bundle/Contents/MacOS/$name"); fi
    done
    python3 "$reporter" --sync-helper "$@" "${executables[@]}"
}
# Taken before Quit and renewed before the swap. Keep known live processes
# when their executable disappears during a Sparkle update.
snapshot_bundle_helper() {
    local name=$1 variable=$2 found known newline=$'\n'
    local unreadable=$'unknown\tthe process list could not be read'
    known=${!variable}
    if found=$(bundle_helper "$name" find "$known"); then
        printf -v "$variable" '%s' "$found"
    elif [[ $known != *"$unreadable"* ]]; then
        printf -v "$variable" '%s' "${known:+$known$newline}$unreadable"
    fi
}
snapshot_sync_helper() {
    snapshot_bundle_helper "$SYNC_HELPER" old_sync_helper
}
snapshot_bundle_helpers() {
    snapshot_sync_helper
    if [[ -x ${staged_next:-}/Contents/MacOS/$DRAFT_HELPER &&
          -f ${staged_next:-}/Contents/Library/LaunchAgents/$DRAFT_HELPER_LABEL.plist ]]; then
        snapshot_bundle_helper "$DRAFT_HELPER" old_draft_helper
    fi
}
restart_old_sync_helper() {
    bundle_helper "$SYNC_HELPER" restart "$1" "gui/$(id -u)/$SYNC_HELPER_LABEL" \
        "$SYNC_HELPER_WAIT" "$SYNC_HELPER_CONFIRM_WAIT" ||
        echo 'WARNING: Sync helper: unknown whether one runs from the replaced bundle; the check failed.'
}
restart_old_draft_helper() {
    [[ -n $old_draft_helper && -x $app/Contents/MacOS/$DRAFT_HELPER &&
       -f $app/Contents/Library/LaunchAgents/$DRAFT_HELPER_LABEL.plist ]] || return 0
    bundle_helper "$DRAFT_HELPER" restart "$old_draft_helper" "gui/$(id -u)/$DRAFT_HELPER_LABEL" \
        "$SYNC_HELPER_WAIT" "$SYNC_HELPER_CONFIRM_WAIT"
}
finish_heavy_build() {
    if ((heavy_build_active)); then
        heavy_build_active=0
        python3 "$heavy_build" --project okilum --label "$build_label" end ||
            echo 'WARNING: could not write the build end event.' >&2
        exec 9>&-
    fi
}
record_sprint_build_exit() {
    local status=$?
    finish_heavy_build
    printf '%s\n' "$status" > "$bootstrap/build-result"
}
run_sprint_build() {
    local worker="$bootstrap/build-sprint.sh" ancestry_rc=0 build_rc=0 worker_rc=
    local queued=0
    local build_lock_owner=$$
    local command=(bash "$worker")
    if command -v machine-lease >/dev/null; then
        python3 "$reporter" --inside-build-lease "$$" || ancestry_rc=$?
        case $ancestry_rc in
            0) echo 'Using the outer machine build lease.' ;;
            1) queued=1
               command=(machine-lease build --machine m4 --project okilum --what "Sprint build $build"
                        --minutes "${OKILUM_SPRINT_BUILD_MINUTES:-10}" -- bash "$worker") ;;
            *) build_queue_problem=1; return "$ancestry_rc" ;;
        esac
    fi
    set_stage queue-build
    # Use a private worker script since the entry point can be bash <(git show ...).
    # This shell continues owning both Sprint locks while the worker runs.
    {
        echo 'set -Eeuo pipefail'
        declare -p app root STAGE_DIR bootstrap reporter context log run_log \
            stage stage_started started branch sha build previous_plist heavy_build lsregister \
            sprint_manifest SPRINT_BUNDLE_ID build_lock_owner
        declare -f write_context set_stage record_sprint_bundle is_sprint_recorded_bundle \
            unregister sprint_bundle_tool finish_heavy_build record_sprint_build_exit build_sprint_bundle
        echo 'staged_next_owned=0; heavy_build_active=0; trap record_sprint_build_exit EXIT'
        echo 'build_sprint_bundle'
    } > "$worker"
    "${command[@]}" || build_rc=$?
    if ((build_rc != 0)); then
        # Lease statuses can overlap with the worker's own exit codes.
        if [[ -f $bootstrap/build-result ]]; then
            read -r worker_rc < "$bootstrap/build-result" || true
        fi
        if ((queued)) && [[ $worker_rc != "$build_rc" ]]; then
            build_queue_problem=1
            return "$build_rc"
        fi
        # Preserve the worker's stage for the failure report.
        stage=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["stage"])' "$context") || stage=build
    else
        stage='stage-bundle'
        stage_started=$(date +%s)
        write_context
        printf '\nSprint stage: %s\n' "$stage"
    fi
    return "$build_rc"
}
emit_sprint_event() {
    [[ -n ${OKILUM_SPRINT_EVENT_CMD:-} ]] || return 0
    if ! python3 - "${OKILUM_SPRINT_EVENT_CMD}" "$1" "$build" <<'PYHOOK'
import subprocess
import sys

try:
    subprocess.run(sys.argv[1:], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                   stderr=subprocess.DEVNULL, timeout=10, check=True)
except (OSError, ValueError, subprocess.SubprocessError):
    sys.exit(1)
PYHOOK
    then
        printf 'WARNING: Sprint event hook failed for %s (build %s).\n' "$1" "$build" >&2
    fi
}
sprint_exit() {
    result=$?
    trap - EXIT INT TERM
    finish_heavy_build
    if (( result != 0 && ${build_queue_problem:-0} )); then
        printf '\nSprint build queue ended before completion (exit %s).\n' "$result" >&2
        if (( lock_owned )) && [[ -n $bundle_stage ]]; then unregister "$bundle_stage" || true; fi
    elif (( ${waiting_for_close:-0} )) && [[ $result == 130 || $result == 143 ]]; then
        # Not a failure either: someone replaced this build with a newer one.
        printf '\nSprint wait stopped (exit %s): build %s stays staged, the installed Okilum is unchanged\n' \
            "$result" "${build:-unknown}" >&2
    elif (( result == SPRINT_DEFERRED )); then
        # Not a failure: no report; the next delivery tick retries.
        printf '\nSprint DEFERRED at stage %s (exit %s): %s\n' "$stage" "$result" "${sprint_deferred_reason:-app not ready for replacement}" >&2
    elif (( result != 0 )); then
        # Visible even when the caller pipes into tee, which reports tee's status.
        printf '\nSprint FAILED at stage %s (exit %s)\n' "$stage" "$result" >&2
        write_context || true
        python3 "$reporter" --context "$context" --stage "$stage" || true
        # Collect the rejected bundle FIRST; only then restore the working app.
        if (( target_lock_owned )); then restore_sprint_app || true; fi
        if (( staged_next_owned )) && [[ -n ${staged_next:-} && -e $staged_next && $swap_state != exchanged ]] &&
              ! staged_next_holds_previous_bundle; then
            unregister "$staged_next" || true
            rm -rf "$staged_next" || true
        fi
        if (( lock_owned )) && [[ -n $bundle_stage ]]; then unregister "$bundle_stage" || true; fi
        if (( ${install_ready:-0} )); then emit_sprint_event failed; fi
    fi
    if (( ${waiting_for_close:-0} && CLOSED_BY_SPRINT )); then await_sparkle_exit || true; fi
    # Before the locks go: another Sprint must not replace the bundle as it opens.
    reopen_closed_app || true
    if (( target_lock_owned )); then rm -f "$app_work_dir/target.lock/owner" "$app_work_dir/target.lock/waiting"; rmdir "$app_work_dir/target.lock" || true; fi
    if (( lock_owned )); then rm -f "$root/build.lock/owner" "$root/build.lock/waiting"; rmdir "$root/build.lock" || true; fi
    rm -rf "$bootstrap"
    exit "$result"
}
trap sprint_exit EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
write_context
exec > >(tee -a "$run_log") 2>&1
if [[ -f $HOME/.cargo/env ]]; then
    # shellcheck disable=SC1091
    source "$HOME/.cargo/env"
fi
# One repository (Oleg, 2026-11-05): the build runs in a git worktree of his
# own checkout, never in a separate clone. Its origin is the Forgejo SSH remote;
# any SSH or HTTPS spelling of the same repository is accepted.
checkout="${OKILUM_CHECKOUT:-$HOME/Developer/personal/okilum}"
checkout=${checkout%/}
origin_pattern='^((ssh://)?git@(git\.oklabs\.uk|10\.10\.0\.27)(:2222)?[:/]|https://git\.oklabs\.uk/)BeFeast/okilum(\.git)?$'
git check-ref-format --branch "$branch" >/dev/null
# $root/src is the worktree; $root/target keeps the warm cargo cache.
root="${OKILUM_SPRINT_HOME:-$HOME/Developer/worktrees/okilum/sprint}"
root=${root%/}
if [[ $root != /* || $root == / || $root == "$HOME" ]]; then
    echo 'OKILUM_SPRINT_HOME must be an absolute, dedicated directory.' >&2; exit 1
fi
resolve_target_app || exit 1
# Refuse symlinked workspaces/destinations rather than affecting another checkout.
for path in "$root" "$root/src" "$root/target" "$root/$STAGE_DIR" "${app%/*}" "$app"; do
    if [[ -L $path ]]; then echo "Refusing symlink: $path" >&2; exit 1; fi
done
check_target_writable "$app" || exit 1
# Earlier versions kept a separate clone; move its warm cache here and delete it.
for legacy in "$HOME/Developer/personal/okilum-sprint" "$HOME/okilum-sprint"; do
    [[ $legacy != "$root" && -d $legacy && ! -L $legacy ]] || continue
    if [[ -d $legacy/src ]] && [[ -n $(git -C "$legacy/src" status --porcelain 2>/dev/null) ]]; then
        echo "Old Sprint clone left in place (local changes): $legacy" >&2; continue
    fi
    # A lock whose build died (the 04.11 one) must not keep the old clone forever.
    if [[ -e $legacy/build.lock ]] && ! acquire_lock "$legacy/build.lock"; then
        echo "Old Sprint clone left in place (a build is running there): $legacy" >&2; continue
    fi
    mkdir -p "$root"
    if [[ ! -e $root/target && -d $legacy/target && ! -L $legacy/target ]]; then mv "$legacy/target" "$root/target"; fi
    if [[ ! -e $root/Sparkle.tar.xz && -f $legacy/Sparkle.tar.xz ]]; then mv "$legacy/Sparkle.tar.xz" "$root/"; fi
    # Its staged and previous apps carry com.befeast.okilum: unregister before deleting.
    unregister "$legacy/Okilum Sprint.app" "$legacy/previous-Okilum-Sprint.app"
    rm -rf "$legacy"
    printf 'Removed old Sprint clone %s; warm cache moved to %s\n' "$legacy" "$root"
done
mkdir -p "$root"
acquire_sprint_lock "$root/build.lock" || exit $?
lock_owned=1
mkdir -p "$app_work_dir"
acquire_sprint_lock "$app_work_dir/target.lock" || exit $?
target_lock_owned=1
remember_sparkle_installer
rec_rc=0; recover_interrupted_swap || rec_rc=$?
if ((rec_rc == SPRINT_DEFERRED)); then exit "$SPRINT_DEFERRED"; fi
((rec_rc == 0)) || exit "$rec_rc"
log="$root/build.log"
# Process-substitution tee may not have created the bootstrap log yet.
# Missing diagnostics must not replace the actual fetch/build failure status.
if [[ -f $run_log ]]; then
    cp "$run_log" "$root/stages.log"
else
    : > "$root/stages.log"
fi
run_log="$root/stages.log"
exec > >(tee -a "$run_log") 2>&1
set_stage fetch
[[ -e $checkout/.git ]] || {
    echo "Okilum checkout not found: $checkout. Clone it once over SSH (git clone ssh://git@10.10.0.27:2222/BeFeast/okilum.git $checkout) or set OKILUM_CHECKOUT." >&2; exit 1; }
origin=$(git -C "$checkout" remote get-url origin)
[[ $origin =~ $origin_pattern ]] || { echo "Unexpected origin in $checkout: $origin" >&2; exit 1; }
# main too: the "Test build" mark names the main commit this build is made of (#4182).
git -C "$checkout" fetch origin "+refs/heads/$branch:refs/remotes/origin/$branch" \
    "+refs/heads/main:refs/remotes/origin/main"
if [[ ! -e $root/src ]]; then
    git -C "$checkout" worktree prune
    git -C "$checkout" worktree add --detach "$root/src" "refs/remotes/origin/$branch"
fi
cd "$root/src"
[[ $(git rev-parse --show-toplevel) == "$root/src" ]] || { echo 'Not the Sprint worktree.' >&2; exit 1; }
common=$(git rev-parse --path-format=absolute --git-common-dir)
[[ $common == "$(git -C "$checkout" rev-parse --path-format=absolute --git-common-dir)" ]] || {
    echo "$root/src is not a worktree of $checkout; remove it and rerun." >&2; exit 1; }
if [[ -n $(git status --porcelain --untracked-files=normal) ]]; then
    echo "Sprint worktree has local changes; preserve them before rebuilding: $root/src" >&2; exit 1
fi
git checkout --detach "refs/remotes/origin/$branch"
sha=$(git rev-parse HEAD)
# The delivery tools come from main, even when Sprint builds an older branch.
git archive refs/remotes/origin/main scripts/dev/mac-heavy-build.py scripts/m4-smoke/lib.py \
    scripts/m4-smoke/sprint_start.py scripts/m4-smoke/sprint_visual.py \
    scripts/m4-smoke/vision_ocr.swift | tar -x -C "$bootstrap"
heavy_build="$bootstrap/scripts/dev/mac-heavy-build.py"
start_probe="$bootstrap/scripts/m4-smoke/sprint_start.py"
visual_probe="$bootstrap/scripts/m4-smoke/sprint_visual.py"
previous_plist="$app/Contents/Info.plist"
if [[ ! -f $previous_plist ]]; then previous_plist="$legacy_app/Contents/Info.plist"; fi
installed_build=$(/usr/libexec/PlistBuddy -c 'Print :CFBundleVersion' "$previous_plist" 2>/dev/null) || installed_build=0
[[ $installed_build =~ ^[1-9][0-9]*$ ]] || installed_build=0
last_file="$root/last-sprint-build"
last_build=0
if [[ -f $last_file ]]; then
    read -r last_build < "$last_file"
    [[ $last_build =~ ^[1-9][0-9]*$ ]] || { echo 'Invalid Sprint build counter.' >&2; exit 1; }
fi
reserve_build_number() {
    minimum=$((1 + (installed_build > last_build ? installed_build : last_build)))
    # A stale appcast can assign the same number to consecutive local builds.
    # Reserve under the build lock so retries and consecutive branches increase.
    if [[ -n ${OKILUM_SPRINT_BUILD:-} ]]; then
        [[ $OKILUM_SPRINT_BUILD =~ ^[1-9][0-9]*$ ]] || { echo 'OKILUM_SPRINT_BUILD must be a number.' >&2; exit 1; }
        build=$OKILUM_SPRINT_BUILD
        if ((build < minimum)); then
            printf 'OKILUM_SPRINT_BUILD must be at least %s (installed %s, last reserved %s).\n' "$minimum" "$installed_build" "$last_build" >&2
            exit 1
        fi
        printf 'Build %s (OKILUM_SPRINT_BUILD)\n' "$build"
    else
        appcast=$(curl -fsSL -A curl --max-time 30 https://updates.befeast.com/okilum/appcast.xml) || {
            echo 'Cannot read the Mac update feed; set OKILUM_SPRINT_BUILD to a number above the newest beta and rerun.' >&2; exit 1; }
        versions=$(printf '%s' "$appcast" | python3 "$reporter" --next-build --minimum-build "$minimum")
        read -r build newest newest_beta <<< "$versions"
        printf 'Build %s (newest published %s, newest beta %s, installed %s, last reserved %s).\n' "$build" "$newest" "$newest_beta" "$installed_build" "$last_build"
    fi
    printf '%s\n' "$build" > "$last_file.new"
    mv -f "$last_file.new" "$last_file"
}

build_sprint_bundle() {
export CC=/usr/bin/clang CXX=/usr/bin/clang++
SDKROOT=$(xcrun --sdk macosx --show-sdk-path)
export SDKROOT
export CARGO_TARGET_DIR="$root/target" CARGO_INCREMENTAL="${CARGO_INCREMENTAL-1}"
export OKILUM_SOURCE_COMMIT="$sha" OKILUM_BUILD_VERSION="$build"
export OKILUM_RELEASE_VERSION="0.1.$build"
export OKILUM_LOCAL_NOTES=1
if previous_source=$(/usr/libexec/PlistBuddy -c 'Print :OkilumSourceCommit' "$previous_plist" 2>/dev/null) &&
    [[ $previous_source =~ ^[0-9a-f]{40}$ ]] && git cat-file -e "$previous_source^{commit}" 2>/dev/null; then
    export OKILUM_NOTES_PREVIOUS_SOURCE="$previous_source"
fi
# Sync needs the Developer ID-signed helper and the bundled Syncthing runtime;
# the app compiles this team and bundle into its helper policy (#2589).
SPRINT_IDENTITY="${OKILUM_SIGNING_IDENTITY:-Developer ID Application: Oleg Kossoy (LA9V2K2376)}"
source scripts/ci/supervisor-bundle.sh
SPRINT_TEAM_ID=$(supervisor_team_id "$SPRINT_IDENTITY")
export OKILUM_SIGNING_TEAM_ID="$SPRINT_TEAM_ID" OKILUM_BUNDLE_ID="$SPRINT_BUNDLE_ID"
set_stage wait-heavy-build
activity_dir="$HOME/Library/Application Support/oklabs"
mkdir -p "$activity_dir"
exec 9>>"$activity_dir/mac-heavy-build.lock"
build_label="Okilum Sprint $build"
python3 "$heavy_build" --project okilum --label "$build_label" acquire 9
heavy_build_active=1
set_stage vendor
python3 "$reporter" --repair-cache "$root"
bash scripts/vendor-setup.sh
bash scripts/vendor-setup.sh --verify
# The binary links Sparkle, which also updates this build from the beta feed.
# Reuse the release lane's pinned framework loader, not a new download URL.
archive="$root/Sparkle.tar.xz"
if [[ ! -f $archive ]]; then python3 scripts/updater/sparkle.py fetch "$archive"; fi
python3 scripts/updater/sparkle.py prepare --archive "$archive" --destination vendor/sparkle
set_stage build
python3 "$reporter" --trim-target "$root" --build-lock-owner "$build_lock_owner"
if ! cargo build --locked --profile sprint --target aarch64-apple-darwin -p okilum-shell 2>&1 | tee "$log"; then
    echo "Sprint compile failed; first compiler error (full log: $log):" >&2
    awk '/^error/ {print; n=8} n>0 {if ($0 !~ /^error/) print; n--}' "$log" | head -25 >&2 || true
    exit 1
fi
# Same warm incremental sprint profile as the app: no release rebuilds.
cargo build --locked --profile sprint --target aarch64-apple-darwin -p okilum-sync-supervisor
# A branch from before the New draft shortcut helper has neither crate nor script.
draft_shortcut=0
if [[ -f crates/okilum-draft-shortcut/Cargo.toml ]]; then
    draft_shortcut=1
    source scripts/ci/draft-shortcut-bundle.sh
    cargo build --locked --profile sprint --target aarch64-apple-darwin -p okilum-draft-shortcut
fi
set_stage assemble-sign
# Copies from before 05.11 sat outside a .noindex directory and stayed registered.
for legacy_copy in "$root/Okilum Sprint.app" "$root/previous-Okilum-Sprint.app"; do
    if [[ -e $legacy_copy ]]; then unregister "$legacy_copy"; rm -rf "$legacy_copy"; fi
done
bundle_stage="$root/$STAGE_DIR/Okilum.app"
record_sprint_bundle "$bundle_stage"
rm -rf "$bundle_stage"
mkdir -p "$bundle_stage/Contents/MacOS" "$bundle_stage/Contents/Resources" "$bundle_stage/Contents/Frameworks"
cp "$CARGO_TARGET_DIR/aarch64-apple-darwin/sprint/okilum" "$bundle_stage/Contents/MacOS/okilum"
install -m 755 "$CARGO_TARGET_DIR/aarch64-apple-darwin/sprint/$SUPERVISOR_NAME" "$bundle_stage/$SUPERVISOR_RELATIVE"
mkdir -p "$bundle_stage/Contents/Library/LaunchAgents"
tool_command=(); while IFS= read -r word; do tool_command+=("$word"); done < <(sprint_bundle_tool okilum-launch-agent-plist)
"${tool_command[@]}" "$SUPERVISOR_RELATIVE" "$bundle_stage/Contents/Library/LaunchAgents"
if ((draft_shortcut)); then
    draft_shortcut_stage "$bundle_stage" "$CARGO_TARGET_DIR/aarch64-apple-darwin/sprint/okilum-draft-shortcut"
fi
# The Mac has no gpg (#2589): the pinned archive SHA256 still gates the bytes;
# only the upstream signature check is skipped on a host without gpg.
python3 - "$bundle_stage" <<'PY'
import importlib.util, shutil, sys
from pathlib import Path
spec = importlib.util.spec_from_file_location("bundle", "scripts/syncthing/bundle.py")
bundle = importlib.util.module_from_spec(spec)
spec.loader.exec_module(bundle)
if shutil.which("gpg") is None:
    bundle.verify_upstream = lambda: {"skipped": "gpg unavailable; archive SHA256 pin enforced"}
bundle.stage(Path(sys.argv[1]), "arm64", None)
PY
ditto vendor/sparkle/Sparkle.framework "$bundle_stage/Contents/Frameworks/Sparkle.framework"
python3 scripts/third-party-notices.py --stage "$bundle_stage/Contents/Resources/Licenses"
python3 scripts/pdfium-setup.py mac-arm64 "$bundle_stage/Contents/Frameworks" "$bundle_stage/Contents/Resources/Licenses/PDFium"
codesign --force --options runtime --sign "$SPRINT_IDENTITY" "$bundle_stage/Contents/Frameworks/libpdfium.dylib"
# Reuse the canonical bundle/Info.plist template from build-macos-ci.sh.
ancestors=$(python3 "$reporter" --source-ancestors "$sha")
OKILUM_SOURCE_ANCESTORS="$ancestors" python3 - "$bundle_stage" "$sha" "$build" <<'PY'
import os, pathlib, plistlib, sys
stage, sha, build = pathlib.Path(sys.argv[1]), sys.argv[2], sys.argv[3]
ancestors = os.environ.get('OKILUM_SOURCE_ANCESTORS', '').split()
source = pathlib.Path('scripts/build-macos-ci.sh').read_text()
template = source.split('cat >"$APP/Contents/Info.plist" <<PLIST\n', 1)[1].split('\nPLIST\n', 1)[0]
for key, value in {'BUNDLE_ID':'com.befeast.okilum', 'DISPLAY_VERSION':'0.1.' + build,
                   'OKILUM_BUILD_VERSION':build, 'SOURCE_SHA':sha, 'SOURCE_TREE':'',
                   'SPARKLE_PUBLIC_ED_KEY':'TH/Jc6vRfSSFtR3R2rLqBGBnFylMUWdKJ6dr18Ys8CY='}.items():
    template = template.replace('$' + key, value)
info = plistlib.loads(template.encode())
# The updater refuses a newer-numbered beta of these older commits (#3769).
info['OkilumSourceAncestors'] = ancestors
# Without the feed or its key the app starts no updater and Settings offers no
# updates at all (#4179). The template comes from the built branch, so check it.
for key, expected in {'SUFeedURL': 'https://updates.befeast.com/okilum/appcast.xml',
                      'SUPublicEDKey': 'TH/Jc6vRfSSFtR3R2rLqBGBnFylMUWdKJ6dr18Ys8CY='}.items():
    if info.get(key) != expected:
        sys.exit(f'Sprint build has no working updates: {key} is {info.get(key)!r}, expected {expected!r}')
(stage / 'Contents/Info.plist').write_bytes(plistlib.dumps(info))
PY
# No LaunchServices environment injection; the launcher sets process env.
# All bundle metadata/resources are finalized BEFORE signing.
cp "$reporter" "$bundle_stage/Contents/Resources/sprint-report.py"
write_context
cp "$context" "$bundle_stage/Contents/Resources/sprint-context.json"
plutil -lint "$bundle_stage/Contents/Info.plist"
# Reuse the approved icon rasterizer; add a bright amber sprint badge.
tool_command=(); while IFS= read -r word; do tool_command+=("$word"); done < <(sprint_bundle_tool okilum-app-icon-rasters)
"${tool_command[@]}" "$root/icon-rasters"
python3 scripts/macos-icon.py "$root/icon-rasters" "$bundle_stage/Contents/Resources/Okilum.icns"
# Inside-out Developer ID signing, as in scripts/updater/sign-bundle.sh, without
# notarization: Sync only trusts a helper and runtime signed by this team.
framework="$bundle_stage/Contents/Frameworks/Sparkle.framework"
for component in \
    "$framework/Versions/B/XPCServices/Downloader.xpc" \
    "$framework/Versions/B/XPCServices/Installer.xpc" \
    "$framework/Versions/B/Updater.app" \
    "$framework/Versions/B/Autoupdate" \
    "$framework"; do
    codesign --force --preserve-metadata=identifier,entitlements --options runtime --sign "$SPRINT_IDENTITY" "$component"
done
supervisor_sign "$bundle_stage" "$SPRINT_IDENTITY" "$SPRINT_BUNDLE_ID"
if ((draft_shortcut)); then
    draft_shortcut_sign "$bundle_stage/Contents/MacOS/okilum-draft-shortcut" "$SPRINT_IDENTITY" "$SPRINT_BUNDLE_ID"
fi
codesign --force --options runtime --sign "$SPRINT_IDENTITY" "$bundle_stage"
codesign --verify --deep --strict "$bundle_stage"
# Cargo is finished and every executable is staged. Keep the completed build
# under the same cap too, without deleting a binary still needed for assembly.
python3 "$reporter" --trim-target "$root" --build-lock-owner "$build_lock_owner"
finish_heavy_build
unregister "$bundle_stage"
write_context
}

bundle_stage="$root/$STAGE_DIR/Okilum.app"
check_target_writable "$app" || exit 1
# An update can be installed while a finished build waits for the next run.
# Reusing that build would then lower the installed build number (#4297).
if bundle_is_valid "$staged_next" &&
        ((last_build > installed_build)) &&
        [[ ${OKILUM_SPRINT_BUILD:-$last_build} == "$last_build" ]] &&
        python3 "$reporter" --verify-staged-build "$staged_next" "$last_build" "$sha" &&
        draft_shortcut_is_staged "$staged_next" &&
        codesign --verify --deep --strict "$staged_next"; then
    build=$last_build
    printf 'Reusing verified staged Sprint build %s (source %s).\n' "$build" "$sha"
else
    if [[ -e $staged_next || -L $staged_next ]]; then
        if staged_next_holds_previous_bundle; then
            echo 'Sprint deferred: staged path still holds a rollback bundle.'
            exit "$SPRINT_DEFERRED"
        fi
        if ((last_build != 0 && last_build <= installed_build)); then
            printf 'Staged Sprint build %s is not above the installed %s; building again.\n' "$last_build" "$installed_build"
        fi
        rm -rf "$staged_next"
    fi
    if ! command -v cargo >/dev/null; then
        echo "Install Rust, then rerun: curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh" >&2
        exit 1
    fi
    reserve_build_number
    run_sprint_build
    install_ready=1
    check_target_writable "$app" || exit 1
    stage_next_bundle
fi
install_ready=1
emit_sprint_event ready
# Everything between the finished build and the swap. Returns SPRINT_DEFERRED
# when Okilum cannot be replaced now. Called with ||, so set -e is off inside:
# every step checks its own status.
prepare_replacement() {
    local other_rc closed remaining
    snapshot_bundle_helpers
    # Recheck for any other running Okilum instance (including a relocated copy started during the build).
    other_rc=0; check_no_other_running_instances || other_rc=$?
    if ((other_rc == SPRINT_DEFERRED)); then return "$SPRINT_DEFERRED"; fi
    ((other_rc == 0)) || return "$other_rc"
    # Target only the Sprint bundle ID. Quit must finish before replacing its bundle.
    if [[ -d $app ]]; then
        closed=0; close_for_replacement || closed=$?
        if ((closed == SPRINT_DEFERRED)); then return "$SPRINT_DEFERRED"; fi
        ((closed == 0)) || { echo 'Okilum could not be closed; app was not replaced.' >&2; return 1; }
    fi
    # A prepared Sparkle update installs on quit. Let it finish before exchanging
    # the bundle, even if it installs a beta with a higher build number.
    if ! python3 "$reporter" --wait-for-sparkle "$app" "$sparkle_seen"; then
        echo 'Sprint deferred: Sparkle installer is active or the installed signature is unavailable after 120s.'
        remember_sparkle_installer || true
        return "$SPRINT_DEFERRED"
    fi
    if ((CLOSED_BY_SPRINT)) && ! app_is_idle; then
        defer_for_user "$APP_IDLE" replacement || true
        return "$SPRINT_DEFERRED"
    fi
    if ! remaining=$(bundle_processes okilum) || [[ -n $remaining ]]; then
        echo 'Sprint deferred: Okilum started or process state changed during the installer wait.'
        return "$SPRINT_DEFERRED"
    fi
    # Recheck ambiguity right after quit wait and before replacement.
    other_rc=0; check_no_other_running_instances || other_rc=$?
    if ((other_rc == SPRINT_DEFERRED)); then return "$SPRINT_DEFERRED"; fi
    ((other_rc == 0)) || return "$other_rc"
    # Renew the snapshots of the running helpers before publishing the atomic swap.
    snapshot_bundle_helpers
    if ! python3 "$reporter" --sparkle-quiet "$app"; then
        echo 'Sprint deferred: Sparkle installer appeared before the swap or process list is unavailable.'
        return "$SPRINT_DEFERRED"
    fi
}
# Other Sprints read the marker in both locks and defer instead of failing.
mark_waiting() {
    local lock
    for lock in "$root/build.lock" "$app_work_dir/target.lock"; do
        if (($1)); then printf 'build %s (%s)\n' "$build" "$sha" > "$lock/waiting"; else rm -f "$lock/waiting"; fi
    done
    waiting_for_close=$1
}
# Precompile the Swift helper before waiting for Okilum to close (up to 90s cold).
prepare_pre_swap_visual_helper
set_stage wait-for-install
if ((WAIT_FOR_CLOSE)); then
    mark_waiting 1
    if ! running=$(bundle_processes okilum) || [[ -n $running ]]; then
        printf 'Sprint waiting: build %s source %s is ready and installs once Okilum is closed.\n' "$build" "$sha"
    fi
fi
while :; do
    ready=0; prepare_replacement || ready=$?
    ((ready == SPRINT_DEFERRED && WAIT_FOR_CLOSE)) || break
    # Do not close Okilum over and over when something else blocks the swap.
    if ((CLOSED_BY_SPRINT)); then quit_not_before=$((SECONDS + QUIT_RETRY)); fi
    if running=$(bundle_processes okilum) && [[ -n $running ]]; then
        CLOSED_BY_SPRINT=0    # it never quit; a later quit is the user's
    elif python3 "$reporter" --sparkle-quiet "$app"; then
        # Never while a Sparkle installer replaces the bundle.
        reopen_closed_app
    fi
    sleep 5
done
((ready == 0)) || exit "$ready"
if ((WAIT_FOR_CLOSE)); then mark_waiting 0; fi
visual_rc=0; run_pre_swap_visual_check || visual_rc=$?
((visual_rc == 0)) || exit "$visual_rc"
if [[ ${OKILUM_SPRINT_VISUAL_CHECK:-0} == 1 ]]; then
    recheck_rc=0; recheck_before_swap || recheck_rc=$?
    ((recheck_rc == 0)) || exit "$recheck_rc"
fi
swap_sprint_bundle
printf 'Installed Sprint app: %s (source %s)\n' "$app" "$sha"
if [[ $legacy_app != "$app" && -e $legacy_app/Contents/MacOS/$SYNC_HELPER ]]; then
    printf 'WARNING: another Okilum copy exists at %s (left untouched); Sync may stay with it until removed.\n' "$legacy_app"
fi
keep_one_registration
if sprint_no_launch; then
    start_result="start skipped · NO_LAUNCH"
    echo 'Sprint startup: skipped (OKILUM_SPRINT_NO_LAUNCH=1); windowless install complete.'
    finalize_sprint_launch deferred
else
    confirm_sprint_launch
    set_stage startup-check
    threshold=${OKILUM_SPRINT_MAX_START_MS:-300}
    python3 "$start_probe" assess "$app" || true
    python3 "$start_probe" warm "$app" "$build" || true
    start_result="start NA/NA ms · START BLOCKED"
    launch_outcome=deferred
    if ! python3 "$start_probe" idle "$app"; then
        echo 'Sprint startup: HID idle below 600 s or unknown; isolated launches skipped.'
    elif ! command -v machine-lease >/dev/null; then
        echo 'Sprint startup: machine-lease is unavailable; isolated launches skipped.'
    else
        if machine-lease run --machine m4 --project okilum --what 'Sprint startup measurements' \
                --minutes 3 --need focus -- python3 "$reporter" --record-startup-probe \
                "$bootstrap/start-result" "$start_probe" "$app" "$build" "$threshold" &&
                [[ -f $bootstrap/start-result ]]; then
            {
                read -r probe_outcome
                read -r start_result
            } < "$bootstrap/start-result"
            if [[ $probe_outcome == failed ]]; then
                launch_outcome=failed
            elif startup_measurement_is_confirmed "$start_result"; then
                launch_outcome=confirmed
            fi
        else
            echo 'Sprint startup: screen lease or probe ended without a result; check deferred.'
        fi
    fi
    finalize_sprint_launch "$launch_outcome"
fi
install_ready=0
# Only now: rollback is disarmed. || also keeps set -e out of it, so nothing in
# here can fail a Sprint that is already installed.
restart_old_sync_helper "$old_sync_helper" ||
    echo 'WARNING: Sync helper: the restart did not finish; Okilum stays installed.'
restart_old_draft_helper ||
    echo 'WARNING: New draft shortcut helper: the restart did not finish; Okilum stays installed.'
write_context
cp "$context" "$root/sprint-context.json"
if ! sprint_no_launch; then emit_sprint_event installed; fi
printf 'Sprint ready: %s %s · Okilum 0.1.%s (build %s) · %ss · %s · %s\n' \
    "$branch" "$sha" "$build" "$build" "$(($(date +%s) - started))" "$start_result" "$app"
