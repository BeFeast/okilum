#!/usr/bin/env python3
"""Prove the real Ready-verification click regression against pre-fix bridge."""
import os
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[3]
BASELINE = '2ad69383345eee330569070b935d242cad7b6b52'  # main before #2586
OLDER_SOURCE_BASELINE = 'd59488c880be75ec9e5fe44605c6d76433aba3c0'  # main before #3769


def baseline_bridge(commit):
    if subprocess.run(['git', 'cat-file', '-e', commit], cwd=ROOT, stderr=subprocess.DEVNULL).returncode:
        subprocess.run(['git', 'fetch', '--depth=1', 'origin', commit], cwd=ROOT, check=True)
    return subprocess.check_output(['git', 'show', f'{commit}:crates/okilum-shell/src/updater/bridge.m'], cwd=ROOT)


def older_source_control(bridge, evidence):
    """#3769: before the ancestry guard, a newer Sprint build took an older-source beta."""
    bridge.write_bytes(baseline_bridge(OLDER_SOURCE_BASELINE))
    result = subprocess.run([sys.executable, str(Path(__file__).with_name('run.py')), sys.argv[1]],
                            env={**os.environ, 'SPARKLE_SCENARIOS': 'older-source'}, cwd=ROOT,
                            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    (evidence / 'older-source-baseline-runner.log').write_text(result.stdout)
    assert result.returncode != 0, 'Pre-fix bridge unexpectedly refused the older-source beta'
    trace = (evidence / 'older-source.trace').read_text()
    # A setup failure is not a reproduction: require the real offer and download.
    for marker in ('proceed 2 YES error=none/0', 'offer 2', 'downloaded 2'):
        assert marker in trace, trace
    for path in list(evidence.iterdir()):
        if not path.name.startswith('negative-control-'):
            path.rename(path.with_name('negative-control-3769-' + path.name))
    print('PASS negative control: pre-#3769 bridge downloaded a beta of an older source over a newer Sprint build', flush=True)


def warm_run_control(bridge, original, evidence):
    """#3797: without the run before install, the first launch after an update waits for macOS."""
    call = b'        TSWarmStagedUpdate(driver.item.versionString);\n'
    assert original.count(call) == 1, 'The reviewed run before install changed'
    bridge.write_bytes(original.replace(call, b'        (void)TSWarmStagedUpdate;\n'))
    result = subprocess.run([sys.executable, str(Path(__file__).with_name('run.py')), sys.argv[1]],
                            env={**os.environ, 'SPARKLE_SCENARIOS': 'warm-run'}, cwd=ROOT,
                            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    (evidence / 'warm-run-baseline-runner.log').write_text(result.stdout)
    assert result.returncode != 0, 'An update that never ran before install was accepted'
    trace = (evidence / 'warm-run.trace').read_text()
    for marker in ('verified-ready 2', 'update did not run before restart'):
        assert marker in trace, trace
    for path in list(evidence.iterdir()):
        if not path.name.startswith('negative-control-'):
            path.rename(path.with_name('negative-control-3797-' + path.name))
    print('PASS negative control: without its run before install the update reached Restart unrun', flush=True)


def main():
    bridge = ROOT / 'crates/okilum-shell/src/updater/bridge.m'
    original = bridge.read_bytes()
    baseline = baseline_bridge(BASELINE)
    evidence = Path(os.environ['RUNNER_TEMP']) / 'sparkle-freshness-evidence'
    try:
        bridge.write_bytes(baseline)
        result = subprocess.run([sys.executable, str(Path(__file__).with_name('run.py')), sys.argv[1]],
                                env={**os.environ, 'SPARKLE_SCENARIOS': 'restart-verifying'}, cwd=ROOT,
                                stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        (evidence / 'baseline-runner.log').write_text(result.stdout)
        assert result.returncode != 0, 'Pre-fix bridge unexpectedly accepted the early Restart click'
        assert 'AssertionError: Timeout:' in result.stdout, result.stdout
        trace = (evidence / 'restart-verifying.trace').read_text()
        # Compilation/setup failure is not a reproduced regression. Require the
        # actual archive, Ready verification and click, followed by ignored intent.
        for marker in ('downloaded 2', 'prepared 2', 'restart clicked during real Ready verification', 'verified-ready 2'):
            assert marker in trace, trace
        assert 'final editor guard boundary' not in trace and 'report 13 ' not in trace, trace
        assert 'termination requested' not in trace and 'report 2 ' not in trace, trace
        for path in list(evidence.iterdir()):
            path.rename(path.with_name('negative-control-' + path.name))
        print('PASS negative control: real Sparkle Ready-verification click was silently discarded before #2586', flush=True)
        older_source_control(bridge, evidence)
        warm_run_control(bridge, original, evidence)
    finally:
        bridge.write_bytes(original)


if __name__ == '__main__':
    main()
