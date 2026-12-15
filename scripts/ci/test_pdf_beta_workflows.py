"""okilum-pdf unsigned beta wiring (#3913): exact-source producer, ordered publication."""
from pathlib import Path
import os
import subprocess
import tempfile
import unittest
import yaml

ROOT = Path(__file__).resolve().parents[2]


def load(path):
    return yaml.load((ROOT / path).read_text(), Loader=yaml.BaseLoader)


FORGEJO = load('.forgejo/workflows/okilum-pdf-beta.yml')
CALLER = load('.github/workflows/okilum-pdf-beta.yml')
MATRIX = load('.github/workflows/okilum-pdf.yml')


def run_lines(workflow, job):
    return [step.get('run', '') for step in workflow['jobs'][job]['steps']]


class PdfBetaWorkflows(unittest.TestCase):
    def test_forgejo_beta_covers_every_packaging_path(self):
        # A change that rebuilds the hosted PDF matrix must also ship a beta.
        self.assertLessEqual(set(MATRIX['on']['push']['paths']), set(FORGEJO['on']['push']['paths']))
        for own in ('.forgejo/workflows/okilum-pdf-beta.yml', '.github/workflows/okilum-pdf-beta.yml'):
            self.assertIn(own, FORGEJO['on']['push']['paths'])
            self.assertIn(own, MATRIX['on']['push']['paths'])

    def test_betas_are_serialized_and_never_cancelled(self):
        self.assertEqual(FORGEJO['concurrency'], {'group': 'okilum-pdf-beta', 'cancel-in-progress': 'false'})
        self.assertEqual(CALLER['concurrency']['cancel-in-progress'], 'false')
        self.assertIn('github.ref', CALLER['concurrency']['group'])

    def test_stage_requires_main_then_dispatches_and_receives_exact_source(self):
        lines = run_lines(FORGEJO, 'stage')
        first_parent = next(i for i, line in enumerate(lines) if '--first-parent origin/main' in line)
        dispatch = next(i for i, line in enumerate(lines) if 'dispatch-beta --source "$GITHUB_SHA"' in line)
        stage = next(i for i, line in enumerate(lines) if 'stage-beta --source "$GITHUB_SHA"' in line)
        self.assertLess(first_parent, dispatch)
        self.assertLess(dispatch, stage)

    def test_first_parent_check_runs_under_pipefail_on_long_history(self):
        # Forgejo runs steps with `bash -e -o pipefail`. With `grep -q`, the first match
        # closes the pipe while rev-list is still writing: SIGPIPE, exit 141 (#3913 first
        # live beta). The history here is longer than a pipe buffer, like real main.
        step = next(line for line in run_lines(FORGEJO, 'stage') if '--first-parent origin/main' in line)
        with tempfile.TemporaryDirectory() as tmp:
            env = dict(os.environ, GIT_AUTHOR_NAME='t', GIT_AUTHOR_EMAIL='t@example.org',
                       GIT_COMMITTER_NAME='t', GIT_COMMITTER_EMAIL='t@example.org',
                       GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM='1')
            origin, work = Path(tmp, 'origin.git'), Path(tmp, 'work')

            def git(*args, cwd=origin, **kwargs):
                return subprocess.run(['git', *args], cwd=cwd, env=env, check=True,
                                      capture_output=True, text=True, **kwargs).stdout.strip()
            subprocess.run(['git', 'init', '-q', '--bare', '-b', 'main', str(origin)], env=env, check=True)
            stream = []
            for n in range(1, 3001):
                stream.append(f'commit refs/heads/main\nmark :{n}\ncommitter t <t@example.org> {n} +0000\n'
                              f'data 2\nc\n' + (f'from :{n - 1}\n' if n > 1 else '') + '\n')
            stream.append('commit refs/heads/side\nmark :9999\ncommitter t <t@example.org> 1 +0000\n'
                          'data 2\ns\nfrom :10\n\n')
            git('fast-import', '--quiet', input=''.join(stream))
            subprocess.run(['git', 'clone', '-q', str(origin), str(work)], env=env, check=True)
            tip, side = git('rev-parse', 'main'), git('rev-parse', 'side')

            def check(sha):
                return subprocess.run(['bash', '-e', '-o', 'pipefail', '-c', step], cwd=work,
                                      env=dict(env, GITHUB_SHA=sha), capture_output=True).returncode
            self.assertEqual(check(tip), 0)
            self.assertEqual(check(git('rev-parse', 'main~2000')), 0)
            self.assertNotEqual(check(side), 0)
            self.assertNotEqual(check('f' * 40), 0)

    def test_publish_writes_only_the_beta(self):
        self.assertEqual(FORGEJO['jobs']['publish']['needs'], 'stage')
        text = '\n'.join(run_lines(FORGEJO, 'publish'))
        self.assertIn('pdf-release.py publish-beta --source "$GITHUB_SHA"', text)
        self.assertNotRegex(text, r'pdf-release\.py publish(?!-beta)')
        whole = (ROOT / '.forgejo/workflows/okilum-pdf-beta.yml').read_text()
        for signing in ('SPARKLE', 'windows-signer', 'SIGN', 'NOTARY'):
            self.assertNotIn(signing, whole)

    def test_publish_then_refreshes_rolling_beta_notes(self):
        steps = FORGEJO['jobs']['publish']['steps']
        publish = next(i for i, step in enumerate(steps) if 'publish-beta' in step.get('run', ''))
        refresh = next(i for i, step in enumerate(steps)
                       if "/actions/workflows/releases.yml/dispatches" in step.get('run', ''))
        self.assertLess(publish, refresh)
        self.assertIn("{'ref': 'main', 'inputs': {}}", steps[refresh]['run'])
        self.assertEqual(FORGEJO['jobs']['publish']['permissions'], {'actions': 'write'})

    def test_hosted_producer_runs_only_from_write_once_beta_refs(self):
        self.assertEqual(CALLER['on'], {'push': {'branches': ['okilum-pdf-beta/**']}})
        self.assertEqual(CALLER['permissions'], {'contents': 'read'})
        self.assertEqual(CALLER['jobs'], {'packages': {'uses': './.github/workflows/okilum-pdf.yml'}})
        self.assertIn('workflow_call', MATRIX['on'])
        # The matrix still signs only from release tags; a beta ref never reaches it.
        self.assertIn("startsWith(github.ref, 'refs/tags/okilum-pdf-v')", MATRIX['jobs']['macos-sign']['if'])

    def test_unsigned_beta_artifacts_are_uploaded_off_tags(self):
        windows = [step for step in MATRIX['jobs']['windows']['steps']
                   if step.get('with', {}).get('name', '').startswith('okilum-pdf-windows-unsigned-')]
        self.assertEqual(len(windows), 1)
        self.assertEqual(windows[0]['if'], "github.ref_type != 'tag'")
        names = {step.get('with', {}).get('name') for job in MATRIX['jobs'].values() for step in job['steps']}
        for kind in ('appimage', 'arch', 'macos-unsigned', 'windows-unsigned'):
            self.assertIn(f'okilum-pdf-{kind}-${{{{ github.sha }}}}', names)


if __name__ == '__main__':
    unittest.main()
