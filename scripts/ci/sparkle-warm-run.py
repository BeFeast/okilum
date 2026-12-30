"""The update's run before install (#3797), process by process, on hosted macOS.

Compiles the production bridge into a throwaway app. Macros around posix_spawn
and SecCodeCheckValidity record every process and stop at fixed points, so a
cancel or an exit lands inside the step under test. Each case asserts what
happened to the update's own process id. No updater, window or network is used.
"""
import json
import os
from pathlib import Path
import plistlib
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import uuid

ROOT = Path(__file__).resolve().parents[2]
BRIDGE = ROOT / 'crates/okilum-shell/src/updater/bridge.m'
GUARD = '"read _; kill -9 0"'

HOST = r'''
#include <spawn.h>
#include <stdio.h>
#include <string.h>
#include <sys/sysctl.h>
#import <Security/Security.h>
static int FixtureSpawn(pid_t *, const char *, const posix_spawn_file_actions_t *, const posix_spawnattr_t *,
                        char *const [], char *const []);
static OSStatus FixtureCheck(SecCodeRef, SecCSFlags, SecRequirementRef);
static int FixtureUsleep(useconds_t);
#define posix_spawn FixtureSpawn
#define SecCodeCheckValidity FixtureCheck
#define usleep FixtureUsleep
#import BRIDGE_PATH
#undef posix_spawn
#undef SecCodeCheckValidity
#undef usleep
static const char *Case;
static pid_t Update;
static int Verdict = -1;
static double EndMs = -1;
static dispatch_semaphore_t Ended;
static NSString *Staged;
static BOOL Is(const char *name) { return strcmp(Case, name) == 0; }
static void End(void) {
    double started = TSUptimeMs();
    TSEndWarmRun();
    EndMs = TSUptimeMs() - started;
    dispatch_semaphore_signal(Ended);
}
static void Record(const char *key, long value) { printf("%s=%ld\n", key, value); fflush(stdout); }
static int FixtureSpawn(pid_t *pid, const char *path, const posix_spawn_file_actions_t *files,
                        const posix_spawnattr_t *attributes, char *const arguments[], char *const variables[]) {
    BOOL update = strcmp(path, "/bin/sh") != 0;
    // Another build of the same team takes the selected one's place.
    if (update && Is("replaced")) {
        if (rename(Staged.fileSystemRepresentation, [Staged stringByAppendingString:@".old"].fileSystemRepresentation) != 0
            || rename(getenv("REPLACEMENT"), Staged.fileSystemRepresentation) != 0) _exit(93);
    }
    int result = posix_spawn(pid, path, files, attributes, arguments, variables);
    if (result == 0) {
        if (update) Update = *pid;
        Record(update ? "update" : "guard", *pid);
    }
    // Cancel while the bridge still waits for this spawn and knows no process id.
    if (update && Is("cancel-spawn")) End();
    return result;
}
static OSStatus FixtureCheck(SecCodeRef code, SecCSFlags flags, SecRequirementRef requirement) {
    OSStatus status = SecCodeCheckValidity(code, flags, requirement);
    Verdict = status == errSecSuccess;
    Record("trusted", Verdict);
    if (Is("cancel-check")) End();
    if (Is("exit-suspended")) _exit(0);
    return status;
}
static int FixtureUsleep(useconds_t usec) {
    if (Is("exit-before-cleanup")) return usleep(2000000);
    return usleep(usec);
}
int main(int argc, const char *argv[]) {
    @autoreleasepool {
        NSBundle *bundle = NSBundle.mainBundle;
        if (argc == 2 && strcmp(argv[1], "--build-info") == 0) {
            const char *state = getenv("OKILUM_STATE_DIR");
            NSString *line = [NSString stringWithFormat:@"%d %d %s\n", getpid(), getenv("OKILUM_FIXTURE_PARENT") != NULL, state ?: ""];
            [line writeToFile:[bundle objectForInfoDictionaryKey:@"Ran"] atomically:YES encoding:NSUTF8StringEncoding error:nil];
            if ([[bundle objectForInfoDictionaryKey:@"Stall"] boolValue]) for (;;) pause();
            return 0;
        }
        Case = argv[1];
        Ended = dispatch_semaphore_create(0);
        NSString *ran = [bundle objectForInfoDictionaryKey:@"Ran"];
        NSUInteger ticket = TSEndWarmRun();
        NSURL *staged = TSStagedBundle(bundle, @"2");
        Record("staged", staged != nil);
        if (!staged) return 0;
        Staged = staged.path;
        if (Is("cancel-stalled") || Is("exit-stalled") || Is("exit-before-cleanup"))
            dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INTERACTIVE, 0), ^{
                while (![NSFileManager.defaultManager fileExistsAtPath:ran]) usleep(10000);
                if (Is("exit-stalled")) _exit(0);
                if (Is("exit-before-cleanup")) {
                    End();
                    Record("end-us", (long)(EndMs * 1000));
                    _exit(0);
                }
                End();
            });
        if (Is("hold-live")) {
            // Keep this process and its warm-run folder alive until SIGTERM.
            dispatch_async(dispatch_get_global_queue(QOS_CLASS_UTILITY, 0), ^{
                TSRunOnce(ticket, staged, bundle.executableURL.lastPathComponent, @"2");
            });
            for (;;) pause();
        }
        BOOL finished = TSRunOnce(ticket, staged, bundle.executableURL.lastPathComponent, @"2");
        Record("finished", finished);
        if (strncmp(Case, "cancel-", 7) == 0
            && dispatch_semaphore_wait(Ended, dispatch_time(DISPATCH_TIME_NOW, 5 * NSEC_PER_SEC)) != 0) return 94;
        Record("end-us", (long)(EndMs * 1000));
        // Reaped here, so nothing is left even as a zombie.
        errno = 0;
        Record("reaped", waitpid(-1, NULL, WNOHANG) == -1 && errno == ECHILD);
    }
    return 0;
}
'''


def alive(pid):
    try:
        os.kill(pid, 0)
        return True
    except ProcessLookupError:
        return False


def gone(pid, seconds=10):
    deadline = time.monotonic() + seconds
    while alive(pid):
        if time.monotonic() > deadline:
            return False
        time.sleep(.05)
    return True


def main():
    assert sys.platform == 'darwin'
    assert os.environ.get('GITHUB_SERVER_URL') == 'https://github.com', 'hosted macOS only'
    source = BRIDGE.read_text()
    assert source.count(GUARD) == 1, 'The reviewed guard changed'
    framework = ROOT / 'vendor/sparkle'
    identifier = 'uk.oklabs.okilum.warm-run.' + uuid.uuid4().hex
    caches = Path.home() / 'Library/Caches' / identifier
    installation = caches / 'org.sparkle-project.Sparkle/Installation'
    with tempfile.TemporaryDirectory(prefix='okilum-warm-run-') as temporary:
        work = Path(temporary).resolve()
        ran = work / 'ran'
        parent_state = work / 'parent-state'
        parent_state.mkdir()

        def compile_host(name, bridge):
            copied = work / f'{name}-bridge.m'
            copied.write_text(bridge)
            host = work / f'{name}.m'
            host.write_text(HOST.replace('BRIDGE_PATH', json.dumps(str(copied))))
            binary = work / name
            subprocess.run(['xcrun', 'clang', '-fobjc-arc', '-fblocks', '-Wall', '-Werror', '-Wno-unused-parameter',
                            '-Wno-unused-function', '-F', str(framework), '-framework', 'Sparkle', '-framework', 'AppKit',
                            '-framework', 'Security', '-Wl,-rpath,@executable_path/../Frameworks',
                            str(host), '-o', str(binary)], check=True, timeout=120)
            return binary

        def bundle(app, binary, version='2', signed_as=identifier, stall=False, note=''):
            (app / 'Contents/MacOS').mkdir(parents=True)
            shutil.copy2(binary, app / 'Contents/MacOS/WarmRun')
            subprocess.run(['ditto', str(framework / 'Sparkle.framework'),
                            str(app / 'Contents/Frameworks/Sparkle.framework')], check=True)
            (app / 'Contents/Info.plist').write_bytes(plistlib.dumps({
                'CFBundleIdentifier': identifier, 'CFBundleExecutable': 'WarmRun', 'CFBundleName': 'WarmRun',
                'CFBundlePackageType': 'APPL', 'CFBundleVersion': version, 'Ran': str(ran), 'Stall': stall, 'Note': note}))
            subprocess.run(['codesign', '--force', '--sign', '-', '--identifier', signed_as, '--requirements',
                            f'=designated => identifier "{signed_as}"', str(app)], check=True, capture_output=True)

        def run(case, binary, updates, prepare=lambda: None):
            """The host's records, and what the update wrote if it ran."""
            shutil.rmtree(caches, ignore_errors=True)
            ran.unlink(missing_ok=True)
            app = work / 'host' / 'WarmRun.app'
            shutil.rmtree(app.parent, ignore_errors=True)
            bundle(app, binary, '1')
            for number, options in enumerate(updates):
                bundle(installation / f'a{number}/b/WarmRun.app', binary, **options)
            prepare()
            environment = {k: v for k, v in os.environ.items() if k != 'DYLD_FRAMEWORK_PATH'}
            environment |= {'OKILUM_STATE_DIR': str(parent_state), 'OKILUM_FIXTURE_PARENT': '1',
                            'REPLACEMENT': str(work / 'replacement/WarmRun.app')}
            started = time.monotonic()
            result = subprocess.run([str(app / 'Contents/MacOS/WarmRun'), case], env=environment,
                                    capture_output=True, text=True, timeout=60)
            assert result.returncode == 0, (case, result.returncode, result.stdout, result.stderr)
            # The bridge's own 30 s limit must not be what ended a stalled update.
            assert time.monotonic() - started < 20, (case, result.stdout)
            records = {k: int(v) for k, v in (line.split('=') for line in result.stdout.splitlines())}
            print(case, records, flush=True)
            return records, ran.read_text().split() if ran.exists() else None

        def check(case, updates, trusted, ran_first=False, finished=False):
            records, wrote = run(case, fixed, updates)
            assert records['staged'] == 1 and (trusted is None or records['trusted'] == trusted), records
            assert gone(records['update']) and gone(records['guard']), records
            assert (wrote is not None) == (ran_first or finished), (records, wrote)
            if wrote:
                assert int(wrote[0]) == records['update'], (records, wrote)
            if case.startswith('exit-'):
                assert 'finished' not in records, records
            else:
                assert records['finished'] == finished and records['reaped'] == 1, records
            if case.startswith('cancel-') or case == 'exit-before-cleanup':
                assert 0 <= records['end-us'] < 100_000, records
            return wrote

        try:
            fixed = compile_host('fixed', source)
            wrote = check('trusted', [{}], trusted=1, finished=True)
            state = Path(wrote[2])
            assert wrote[1] == '0' and state.name.startswith('okilum-update-warm-'), wrote
            assert state != parent_state and not state.exists() and not any(parent_state.iterdir()), wrote
            check('foreign', [{'signed_as': 'uk.oklabs.other'}], trusted=0)
            records, wrote = run('ambiguous', fixed, [{}, {'note': 'repacked'}])
            assert records == {'staged': 0} and wrote is None, (records, wrote)
            records, wrote = run('missing', fixed, [{'version': '3'}])
            assert records == {'staged': 0} and wrote is None, (records, wrote)
            for replacement in ({'note': 'repacked'}, {'version': '3'}):
                shutil.rmtree(work / 'replacement', ignore_errors=True)
                bundle(work / 'replacement/WarmRun.app', fixed, **replacement)
                check('replaced', [{}], trusted=1)
            # One match does not count when something beside it cannot be read.
            second = installation / 'a1/b'
            for case, spoil in (('broken-plist', lambda: (second / 'WarmRun.app/Contents/Info.plist').write_text('?')),
                                ('locked-directory', lambda: second.chmod(0))):
                try:
                    records, wrote = run(case, fixed, [{}, {}], prepare=spoil)
                finally:
                    second.chmod(0o755)
                assert records == {'staged': 0} and wrote is None, (case, records, wrote)
            check('cancel-check', [{}], trusted=1)
            check('cancel-spawn', [{}], trusted=None)  # it may be killed before or during the check
            check('cancel-stalled', [{'stall': True}], trusted=1, ran_first=True)
            check('exit-stalled', [{'stall': True}], trusted=1, ran_first=True)
            check('exit-suspended', [{}], trusted=1)
            # #4504: quitting while the background thread is delayed leaves its
            # warm-run folder behind; a later run sweeps ended leftovers without
            # slowing quit, touching a live run, or following symlinks.
            wrote = check('exit-before-cleanup', [{}], trusted=1, ran_first=True)
            leftover = Path(wrote[2])
            temp_root = leftover.parent
            assert leftover.exists(), ('expected delayed background thread to leave folder behind', leftover)
            outside = work / 'outside-target'
            outside.mkdir()
            sentinel = outside / 'keep'
            sentinel.write_text('keep')
            top_symlink = temp_root / f'okilum-update-warm-{str(uuid.uuid4()).upper()}'
            top_symlink.symlink_to(outside)
            nested_dir = temp_root / f'okilum-update-warm-{str(uuid.uuid4()).upper()}'
            nested_dir.mkdir()
            (nested_dir / 'lock').write_text('')
            (nested_dir / 'escape').symlink_to(outside)
            # Folders that are not ours: another name, a name that only begins like
            # ours, and one of our name without a lock that is not a day old yet.
            unrelated = [temp_root / f'okilum-other-{uuid.uuid4()}',
                         temp_root / 'okilum-update-warm-backup',
                         temp_root / f'okilum-update-warm-{str(uuid.uuid4()).upper()} copy']
            for folder in unrelated:
                folder.mkdir()
                (folder / 'lock').write_text('')
            young = temp_root / f'okilum-update-warm-{str(uuid.uuid4()).upper()}'
            old = temp_root / f'okilum-update-warm-{str(uuid.uuid4()).upper()}'
            for folder, age in ((young, 3600), (old, 25 * 3600)):
                (folder / 'inner').mkdir(parents=True)
                (folder / 'inner' / 'file').write_text('x')
                os.utime(folder, (time.time() - age,) * 2)
            live_proc = None
            live_dir = None
            try:
                # Start a live warm run whose folder must NOT be swept.
                shutil.rmtree(caches, ignore_errors=True)
                ran.unlink(missing_ok=True)
                app = work / 'host' / 'WarmRun.app'
                shutil.rmtree(app.parent, ignore_errors=True)
                bundle(app, fixed, '1')
                bundle(installation / 'a0/b/WarmRun.app', fixed, stall=True)
                env = {k: v for k, v in os.environ.items() if k != 'DYLD_FRAMEWORK_PATH'}
                env |= {'OKILUM_STATE_DIR': str(parent_state), 'OKILUM_FIXTURE_PARENT': '1'}
                live_proc = subprocess.Popen([str(app / 'Contents/MacOS/WarmRun'), 'hold-live'],
                                             env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
                deadline = time.monotonic() + 20
                while not ran.exists():
                    assert time.monotonic() < deadline and live_proc.poll() is None
                    time.sleep(0.05)
                live_dir = Path(ran.read_text().split()[2])
                assert live_dir.exists(), live_dir
                # A later trial run sweeps ended leftovers, keeps live & unrelated, never follows symlinks.
                check('trusted', [{}], trusted=1, finished=True)
                assert not leftover.exists(), ('ended leftover was not swept', leftover)
                assert not nested_dir.exists(), ('ended dir with inner symlink was not swept', nested_dir)
                assert sentinel.read_text() == 'keep', 'symlink target was damaged'
                assert top_symlink.is_symlink(), 'top-level symlink must not be followed or deleted'
                for folder in (*unrelated, young):
                    assert folder.exists(), ('a folder that is not an ended run must stay', folder)
                assert not old.exists(), ('a day old leftover without a lock was not swept', old)
                assert live_dir.exists(), ('live warm-run folder was deleted', live_dir)
                # Once the live run ends, a later run removes its folder too.
                live_proc.kill()
                live_proc.wait(timeout=10)
                live_proc = None
                check('trusted', [{}], trusted=1, finished=True)
                assert not live_dir.exists(), ('ended live folder was not swept', live_dir)
            finally:
                if live_proc is not None and live_proc.poll() is None:
                    live_proc.kill()
                    live_proc.wait(timeout=10)
                top_symlink.unlink(missing_ok=True)
                shutil.rmtree(leftover, ignore_errors=True)
                shutil.rmtree(nested_dir, ignore_errors=True)
                for folder in (*unrelated, young, old):
                    shutil.rmtree(folder, ignore_errors=True)
                if live_dir is not None:
                    shutil.rmtree(live_dir, ignore_errors=True)
            # Control: without the guard's kill a stalled update stays behind. A
            # suspended one does not even then: macOS hangs up a stopped process
            # whose group has lost its last tie to a parent.
            unguarded = compile_host('unguarded', source.replace(GUARD, '"read _"'))
            records, _ = run('exit-stalled', unguarded, [{'stall': True}])
            left = not gone(records['update'], seconds=3)
            if left:
                os.kill(records['update'], signal.SIGKILL)
            assert left, ('the control did not leave a process', records)
            print('PASS the update runs once before install and never outlives or escapes its owner', flush=True)
        finally:
            shutil.rmtree(caches, ignore_errors=True)


if __name__ == '__main__':
    main()
