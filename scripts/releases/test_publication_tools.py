"""The publication jobs' tool installation survives a stalled mirror (24.12), offline."""
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

import yaml

ROOT = Path(__file__).resolve().parents[2]
JOBS = (('releases.yml', 'github-mirror'), ('release-publish.yml', 'publish'))
TOOLS = ['nodejs', 'git', 'python', 'ca-certificates', 'openssl']
# Records its arguments; the first $FAIL downloads fail as a stalled mirror does.
PACMAN = '''#!/bin/bash
echo "$*" >> "$CALLS"
case "$1" in
  -Syuw) [ "$(grep -c -- '^-Syuw' "$CALLS")" -gt "$FAIL" ] || { echo 'error: failed to retrieve some files' >&2; exit 1; } ;;
  -Su) exit "$INSTALL" ;;
  *) exit 64 ;;
esac
'''


def step(name, job):
    workflow = yaml.safe_load((ROOT / '.forgejo/workflows' / name).read_text())
    found = [s for s in workflow['jobs'][job]['steps'] if 'pacman' in s.get('run', '') and s['name'].startswith('Install')]
    assert len(found) == 1
    return workflow['jobs'][job], found[0]


class PublicationTools(unittest.TestCase):
    def install(self, script, fail=0, install=0, elapsed=None):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for name, text in (('pacman', PACMAN), ('sleep', '#!/bin/bash\n')):
                (root / name).write_text(text)
                (root / name).chmod(0o755)
            calls = root / 'calls'
            calls.touch()
            if elapsed is not None:  # bash keeps counting from an assigned SECONDS
                script = f'SECONDS={elapsed}\n' + script
            result = subprocess.run(
                ['bash', '--noprofile', '--norc', '-e', '-o', 'pipefail', '-c', script],
                env=dict(os.environ, PATH=f'{root}:{os.environ["PATH"]}', CALLS=str(calls),
                         FAIL=str(fail), INSTALL=str(install)),
                capture_output=True, text=True, timeout=30)
            return result, [line.split() for line in calls.read_text().splitlines()]

    def test_every_publication_job(self):
        download = ['-Syuw', '--noconfirm', '--needed', *TOOLS]
        upgrade = ['-Su', '--noconfirm', '--needed', *TOOLS]
        for name, job in JOBS:
            script = step(name, job)[1]['run']
            with self.subTest(workflow=name):
                for failures in (0, 1, 2):
                    result, calls = self.install(script, fail=failures)
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertEqual(calls, [download] * (failures + 1) + [upgrade])
                # A mirror that stays down still fails, before anything is installed.
                result, calls = self.install(script, fail=9)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(calls, [download] * 3)
                # A slow failure must not use up the time the publication needs.
                result, calls = self.install(script, fail=9, elapsed=420)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(calls, [download])
                # A failed installation is never retried or hidden.
                result, calls = self.install(script, install=1)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(calls, [download, upgrade])

    def test_installation_stays_first_identical_and_signature_checked(self):
        steps = [step(name, job) for name, job in JOBS]
        self.assertEqual(steps[0][1]['run'], steps[1][1]['run'])
        for (name, _), (job, install) in zip(JOBS, steps):
            with self.subTest(workflow=name):
                self.assertIs(job['steps'][0], install)
                self.assertNotIn('env', install)  # no credential reaches this step
                self.assertRegex(job['container']['image'], r'^archlinux:base-devel@sha256:[0-9a-f]{64}$')
                for weaker in ('SigLevel', '--config', '--overwrite', '--dbonly', 'pacman.conf', 'mirrorlist'):
                    self.assertNotIn(weaker, install['run'])


if __name__ == '__main__':
    unittest.main()
