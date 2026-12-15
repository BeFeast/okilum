"""okilum-pdf unsigned beta wiring (#3913): exact-source producer, ordered publication."""
from pathlib import Path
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
        self.assertIn('grep -qx "$GITHUB_SHA"', lines[first_parent])

    def test_publish_writes_only_the_beta(self):
        self.assertEqual(FORGEJO['jobs']['publish']['needs'], 'stage')
        text = '\n'.join(run_lines(FORGEJO, 'publish'))
        self.assertIn('pdf-release.py publish-beta --source "$GITHUB_SHA"', text)
        self.assertNotRegex(text, r'pdf-release\.py publish(?!-beta)')
        whole = (ROOT / '.forgejo/workflows/okilum-pdf-beta.yml').read_text()
        for signing in ('SPARKLE', 'windows-signer', 'SIGN', 'NOTARY'):
            self.assertNotIn(signing, whole)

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
