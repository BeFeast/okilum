#!/usr/bin/env python3
"""Require native runtime failures for both #2684 and #2698 old parser paths."""
from pathlib import Path
import subprocess

ROOT = Path(__file__).resolve().parents[2]
# The Read control lives in okilum-shell-text, the Live Preview control in the
# Reader harness (#4178). Each runs alone, so one failure cannot hide the other.
TARGETS = [
    ['-p', 'okilum-shell-text', '--lib'],
    ['-p', 'okilum-shell', '--features', 'okilum-shell/reader-test-support', '--test', 'reader'],
]


def run(target, *args):
    result = subprocess.run(['cargo', 'test', '--locked', *target, 'math_2684_', '--', *args],
                            cwd=ROOT, capture_output=True, text=True, timeout=1200)
    print(result.stdout, end='', flush=True)
    print(result.stderr, end='', flush=True)
    return result


def main():
    path = ROOT / 'crates/okilum-core/src/tex.rs'
    original = path.read_bytes()
    controls = [
        ('ENVIRONMENT', b'"begin" => self.environment()?,',
         b'"begin" if false => self.environment()?, '),
        ('CONTROL_SPACE', rb'" " | "\n" | "\r" | "\t" => 6,', b'" " => 6,'),
    ]
    for name, before, old in controls:
        assert original.count(before) == 1
        try:
            path.write_bytes(original.replace(before, old, 1))
            for target in TARGETS:
                inventory = run(target, '--list')
                assert inventory.returncode == 0, 'negative controls must compile'
                assert inventory.stdout.count(': test\n') == 1, 'each native control must be discovered'
                result = run(target, '--nocapture', '--test-threads=1')
                assert result.returncode != 0
                assert 'test result: FAILED. 0 passed; 1 failed;' in result.stdout, (
                    'require actual runtime failures, never compile/infra failures')
            print(f'MATH_{name}_NEGATIVE_PASS', flush=True)
        finally:
            path.write_bytes(original)
        for target in TARGETS:
            assert run(target, '--nocapture', '--test-threads=1').returncode == 0
        print(f'MATH_{name}_RESTORED_PASS', flush=True)


if __name__ == '__main__':
    main()
