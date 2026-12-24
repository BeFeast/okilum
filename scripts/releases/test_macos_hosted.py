import hashlib
import importlib.util
import os
import json
import plistlib
import re
from pathlib import Path
import stat
import subprocess
import tempfile
import unittest
from unittest.mock import patch
import zipfile

spec = importlib.util.spec_from_file_location('macos_shipping_policy', Path(__file__).with_name('macos-hosted.py'))
m = importlib.util.module_from_spec(spec)
spec.loader.exec_module(m)
SOURCE = 'a' * 40
WORKFLOW = 'b' * 40


class ShippingPolicy(unittest.TestCase):
    def env(self):
        return {'GITHUB_SHA': WORKFLOW, 'PRODUCT_SOURCE': SOURCE, 'GITHUB_REF': 'refs/heads/main',
                'GITHUB_EVENT_NAME': 'workflow_dispatch', 'GITHUB_RUN_ATTEMPT': '1',
                'GITHUB_RUN_ID': '700', 'SHIPPING_BUILD': '5600', 'PRODUCER': '500',
                'PRODUCER_NUMBER': '600', 'PRODUCER_ATTEMPT': '1',
                'OKILUM_SIGNING_IDENTITY': 'Developer ID Application: Test (ABCDEFGHIJ)',
                'OKILUM_NOTARY_PROFILE': 'already-approved-profile', 'MACOS_LANE': 'hosted'}

    @patch.object(m.subprocess, 'run')
    def test_route_pins_older_product_source_not_workflow_sha(self, run):
        with tempfile.TemporaryDirectory() as tmp:
            env = self.env() | {'GITHUB_OUTPUT': str(Path(tmp) / 'out')}
            m.route(env)
            self.assertEqual(Path(env['GITHUB_OUTPUT']).read_text(), f'lane=hosted\nsource={SOURCE}\n')
            self.assertEqual(run.call_args.args[0], ['git', 'merge-base', '--is-ancestor', SOURCE, WORKFLOW])

    @patch.object(m.subprocess, 'run')
    def test_invalid_source_and_nonancestor_never_route(self, run):
        for source in ['main', '../main', 'A' * 40, '', 'a' * 39]:
            if source == '':
                continue  # Empty explicit source intentionally selects workflow SHA.
            with self.assertRaises(ValueError):
                m.source_identity(source, WORKFLOW)
        run.assert_not_called()
        run.side_effect = subprocess.CalledProcessError(1, 'git')
        with self.assertRaises(subprocess.CalledProcessError):
            m.source_identity(SOURCE, WORKFLOW)

    @patch.object(m.subprocess, 'run')
    def test_stale_local_variable_cannot_reenable_corporate_runner(self, run):
        with tempfile.TemporaryDirectory() as tmp:
            env = self.env() | {'MACOS_LANE':'local', 'GITHUB_OUTPUT':str(Path(tmp)/'output')}
            m.route(env)
            self.assertIn('lane=hosted', Path(env['GITHUB_OUTPUT']).read_text())

    @patch.object(m.subprocess, 'run')
    def test_no_workday_local_fallback_or_old_source_local_route(self, run):
        for changes in [{'GITHUB_EVENT_NAME': 'schedule'}]:
            with self.assertRaises(ValueError):
                m.route(self.env() | changes)

    @patch.object(m.subprocess, 'run')
    def test_hourly_route_accepts_only_the_workflow_source_and_keeps_hosted_only(self, run):
        with tempfile.TemporaryDirectory() as directory:
            env = self.env() | {'GITHUB_EVENT_NAME': 'schedule', 'PRODUCT_SOURCE': WORKFLOW,
                'GITHUB_OUTPUT': str(Path(directory) / 'output')}
            m.route(env)
            self.assertEqual(Path(env['GITHUB_OUTPUT']).read_text(), f'lane=hosted\nsource={WORKFLOW}\n')

    @patch.object(m.subprocess, 'run')
    @patch.object(m.subprocess, 'check_output')
    def test_approved_existing_keychain_positive_and_missing_signer_negative(self, output, run):
        listing = '  1) ABCD "Developer ID Application: Test (ABCDEFGHIJ)"\n'
        output.side_effect = [WORKFLOW + '\n', 'Darwin arm64\n', listing]
        self.assertEqual(m.preflight(self.env()), (SOURCE, WORKFLOW))
        self.assertEqual(run.call_args.args[0], ['xcrun', 'notarytool', 'history', '--keychain-profile',
                                               'already-approved-profile', '--output-format', 'json'])
        self.assertEqual(run.call_args.kwargs['stdout'], subprocess.DEVNULL)
        output.side_effect = [WORKFLOW + '\n', 'Darwin arm64\n', '  0 valid identities found\n']
        run.reset_mock()
        with self.assertRaisesRegex(ValueError, 'no approved Developer ID'):
            m.preflight(self.env())
        self.assertEqual(len(run.call_args_list), 1)  # ancestry only; no Cargo/notary mutation

    @patch.object(m.subprocess, 'run')
    @patch.object(m.subprocess, 'check_output')
    def test_notary_failure_remains_failure_no_cargo(self, output, run):
        output.side_effect = [WORKFLOW, 'Darwin arm64', '1) X "Developer ID Application: Test (ABCDEFGHIJ)"']
        run.side_effect = [None, subprocess.CalledProcessError(1, 'notarytool')]
        with self.assertRaises(subprocess.CalledProcessError):
            m.preflight(self.env())
        self.assertFalse(any('cargo' in str(c) for c in run.call_args_list))

    @patch.object(m.subprocess, 'check_output', return_value=WORKFLOW)
    @patch.object(m.subprocess, 'run')
    def test_ref_attempt_build_platform_mismatch_rejected(self, run, output):
        for delta in [{'GITHUB_REF': 'refs/pull/1/head'}, {'GITHUB_RUN_ATTEMPT': '2'},
                      {'SHIPPING_BUILD': '9999'}, {'PRODUCER_ATTEMPT': '2'}, {'PRODUCER': '0'}]:
            with self.assertRaises(ValueError):
                m.preflight(self.env() | delta)
        output.side_effect = [WORKFLOW, 'Darwin x86_64']
        with self.assertRaisesRegex(ValueError, 'Darwin arm64'):
            m.preflight(self.env())

    def test_build_records_executed_source_not_workflow_and_rejects_bad_outputs(self):
        repo = Path(__file__).resolve().parents[2]
        names = ['scripts/build-macos-ci.sh', 'scripts/ci/supervisor-bundle.sh',
                 'scripts/ci/draft-shortcut-bundle.sh', 'scripts/updater/sign-bundle.sh',
                 'scripts/updater/make-dmg.sh', 'scripts/updater/stapler.sh']
        scripts = {name: (repo / name).read_bytes() for name in names}
        for wrong in [None, 'source', 'notary', 'plist']:
            with self.subTest(wrong=wrong), tempfile.TemporaryDirectory() as tmp:
                old = os.getcwd()
                os.chdir(tmp)
                for name, data in scripts.items():
                    dest = Path(name); dest.parent.mkdir(parents=True, exist_ok=True); dest.write_bytes(data)
                try:
                    def execute(argv, **kwargs):
                        if argv[0] == 'git':
                            self.assertEqual(argv, ['git', 'checkout', '--detach', SOURCE])
                            return
                        self.assertEqual(argv[0], 'bash')
                        self.assertTrue(argv[1].endswith('/scripts/build-macos-ci.sh'))
                        self.assertEqual(Path(argv[1]).read_bytes(), scripts['scripts/build-macos-ci.sh'])
                        self.assertEqual(kwargs['env']['OKILUM_DELIVERY_TOOLS'], str(Path(argv[1]).parents[1]))
                        self.assertEqual(kwargs['env']['OKILUM_BUILD_VERSION'], '5600')
                        out = Path(argv[2]);app = out / 'Okilum.app/Contents'
                        app.mkdir(parents=True)
                        (app / 'Info.plist').write_bytes(plistlib.dumps({
                            'OkilumSourceCommit': WORKFLOW if wrong == 'plist' else SOURCE,
                            'OkilumSourceTree': 'c' * 40, 'CFBundleVersion': '5600'}))
                        (out / 'app.zip').write_bytes(b'signed zip fixture')
                        (out / 'app.dmg').write_bytes(b'signed dmg fixture')
                        (out / 'release.env').write_text(
                            'SOURCE_SHA=' + (WORKFLOW if wrong == 'source' else SOURCE)
                            + '\nSOURCE_TREE=' + 'c' * 40 + '\nBUILD=5600\nDISPLAY_VERSION=0.1.5600\n'
                            + 'ARCHIVE=' + str(out / 'app.zip') + '\nDMG=' + str(out / 'app.dmg') + '\n')
                        for n in ['notarization.json', 'notarization-dmg.json']:
                            (out / n).write_text(json.dumps({'status': 'Invalid' if wrong == 'notary' else 'Accepted'}))
                    with patch.object(m, 'preflight', return_value=(SOURCE, WORKFLOW)), \
                            patch.object(m.subprocess, 'run', side_effect=execute), \
                            patch.object(m.subprocess, 'check_output', side_effect=[SOURCE, 'c' * 40]):
                        if wrong:
                            with self.assertRaises(ValueError):
                                m.build(self.env())
                            self.assertFalse(Path('dist/shipping-download').exists())
                        else:
                            m.build(self.env())
                            receipt = json.loads(Path('dist/shipping-download/provenance.json').read_text())
                            self.assertEqual(receipt['source'], SOURCE)
                            self.assertEqual(receipt['workflow_sha'], WORKFLOW)
                            self.assertEqual(receipt['build'], 5600)
                            # The executed helper signing script is the hashed snapshot.
                            self.assertEqual(receipt['delivery_script_sha256'],
                                             {n: hashlib.sha256(d).hexdigest() for n, d in scripts.items()})
                            self.assertEqual({x.name for x in Path('dist/shipping-download').iterdir()},
                                             {'app.zip', 'app.dmg', 'provenance.json', 'release.json'})
                finally:
                    os.chdir(old)

    def test_every_tool_the_build_sources_from_delivery_tools_is_snapshotted(self):
        repo = Path(__file__).resolve().parents[2]
        scripts = [repo / 'scripts/build-macos-ci.sh', repo / 'scripts/updater/sign-bundle.sh',
                   repo / 'scripts/updater/make-dmg.sh']
        sourced = set()
        for script in scripts:
            sourced |= set(re.findall(r'source "\$\{OKILUM_DELIVERY_TOOLS:-\$PWD\}/([^"]+)"', script.read_text()))
        self.assertIn('scripts/ci/draft-shortcut-bundle.sh', sourced)
        self.assertLessEqual(sourced | {'scripts/build-macos-ci.sh'}, set(m.DELIVERY_SCRIPTS))
        # Helper signing never comes from the selected product tree.
        build = (repo / 'scripts/build-macos-ci.sh').read_text()
        self.assertNotRegex(build, r'(?m)^\s*source scripts/ci/draft-shortcut-bundle\.sh')

    def test_workflow_retains_local_signing_boundary_and_hosted_has_no_secret_bindings(self):
        root = Path(__file__).resolve().parents[2]
        fj = (root / '.forgejo/workflows/macos-release.yml').read_text()
        gh = (root / '.github/workflows/forgejo-macos-shipping.yml').read_text()
        self.assertIn('if: false # Corporate M4 CI prohibited', fj)
        self.assertIn("needs.select.outputs.lane == 'hosted' && (github.event_name == 'push' || github.event_name == 'workflow_dispatch')", fj)
        self.assertIn('python3 scripts/releases/macos-hosted.py route', fj)
        self.assertIn('persist-credentials: false', gh)
        self.assertNotIn('secrets.MIRROR_TOKEN', gh)
        self.assertNotIn('secrets.SPARKLE_ED_PRIVATE_KEY', gh)
        self.assertIn('secrets.OKILUM_MAC_DEVELOPER_ID_P12', gh)
        self.assertIn('if: always()', gh)
        self.assertNotIn('security import', gh)
        self.assertNotIn('publication.py', gh)
        self.assertNotIn('release-publish', gh)
        self.assertIn("|| 'dist/shipping-download/*'", gh)
        self.assertIn("inputs.verify_only == 'true'", gh)
        self.assertIn("github.run_attempt == 1", gh)
        self.assertIn("name: macos-dsym-${{ inputs.source }}-${{ inputs.build }}", gh)
        self.assertIn("path: dist/macos-dsym/*", gh)
        self.assertLess(gh.index("path: dist/macos-dsym/*"),
                        gh.index("- name: Remove ephemeral signing material"))
        # hashFiles() over the dSYM archives timed out after 120 s on the hosted runner and failed
        # shipping (run 50797320459); the upload must be gated by a cheap existence check instead.
        self.assertNotIn("hashFiles('dist/macos-dsym", gh)
        self.assertIn("steps.dsym.outputs.present == 'true'", gh)

    def test_macos_release_strips_and_splits_dsym_before_signing_without_changing_other_platforms(self):
        root = Path(__file__).resolve().parents[2]
        build = (root / 'scripts/build-macos-ci.sh').read_text()
        cargo = (root / 'Cargo.toml').read_text()
        release_section = cargo.split('[profile.release]', 1)[1].split('\n[', 1)[0]
        self.assertIn('debug = false', release_section)
        self.assertNotIn('strip =', release_section)
        self.assertNotIn('split-debuginfo =', release_section)
        for line in (
            'export CARGO_PROFILE_RELEASE_DEBUG="line-tables-only"',
            'export CARGO_PROFILE_RELEASE_SPLIT_DEBUGINFO="packed"',
            'export CARGO_PROFILE_RELEASE_STRIP="symbols"',
        ):
            self.assertIn(line, build)
            self.assertLess(build.index(line), build.index('okilum_phase cargo-app'))
        self.assertLess(build.index('okilum_phase package-dsym'),
                        build.index('okilum_phase sign-notarize-staple-app'))
        self.assertLess(build.index('dwarfdump --uuid "$bin_path"'),
                        build.index('scripts/updater/sign-bundle.sh'))
        self.assertIn("find \"$APP\" -name '*.dSYM'", build)
        self.assertIn('DSYM_ARCHIVE=$DSYM_ARCHIVE', build)

    def test_build_stages_optional_dsym_separately_from_shipping_payload(self):
        repo = Path(__file__).resolve().parents[2]
        names = list(m.DELIVERY_SCRIPTS)
        scripts = {name: (repo / name).read_bytes() for name in names}
        for mode in ['valid', 'symlink', 'escape']:
            with self.subTest(mode=mode), tempfile.TemporaryDirectory() as tmp:
                old = os.getcwd()
                os.chdir(tmp)
                for name, data in scripts.items():
                    dest = Path(name); dest.parent.mkdir(parents=True, exist_ok=True); dest.write_bytes(data)
                try:
                    def execute(argv, **kwargs):
                        if argv[0] == 'git':
                            return
                        out = Path(argv[2]); app = out / 'Okilum.app/Contents'
                        app.mkdir(parents=True)
                        (app / 'Info.plist').write_bytes(plistlib.dumps({
                            'OkilumSourceCommit': SOURCE,
                            'OkilumSourceTree': 'c' * 40, 'CFBundleVersion': '5600'}))
                        (out / 'app.zip').write_bytes(b'signed zip fixture')
                        (out / 'app.dmg').write_bytes(b'signed dmg fixture')
                        if mode == 'valid':
                            dsym_target = out / 'app-dsym.zip'
                            dsym_target.write_bytes(b'dsym zip fixture')
                        elif mode == 'symlink':
                            real = out / 'real-dsym.zip'
                            real.write_bytes(b'dsym zip fixture')
                            dsym_target = out / 'app-dsym.zip'
                            dsym_target.symlink_to(real)
                        else:
                            dsym_target = out.parent / 'escaped-dsym.zip'
                            dsym_target.write_bytes(b'dsym zip fixture')
                        (out / 'release.env').write_text(
                            f'SOURCE_SHA={SOURCE}\nSOURCE_TREE={"c" * 40}\nBUILD=5600\n'
                            f'DISPLAY_VERSION=0.1.5600\nARCHIVE={out / "app.zip"}\n'
                            f'DMG={out / "app.dmg"}\nDSYM_ARCHIVE={dsym_target}\n')
                        for n in ['notarization.json', 'notarization-dmg.json']:
                            (out / n).write_text(json.dumps({'status': 'Accepted'}))
                    with patch.object(m, 'preflight', return_value=(SOURCE, WORKFLOW)), \
                            patch.object(m.subprocess, 'run', side_effect=execute), \
                            patch.object(m.subprocess, 'check_output', side_effect=[SOURCE, 'c' * 40]):
                        if mode == 'valid':
                            m.build(self.env())
                            self.assertEqual({x.name for x in Path('dist/shipping-download').iterdir()},
                                             {'app.zip', 'app.dmg', 'provenance.json', 'release.json'})
                            self.assertEqual({x.name for x in Path('dist/macos-dsym').iterdir()},
                                             {'app-dsym.zip'})
                            receipt = json.loads(Path('dist/shipping-download/provenance.json').read_text())
                            self.assertEqual(len(receipt['assets']), 2)
                            self.assertEqual(receipt['dsym'], {
                                'name': 'app-dsym.zip',
                                'sha256': hashlib.sha256(b'dsym zip fixture').hexdigest(),
                                'size': len(b'dsym zip fixture'),
                            })
                        else:
                            with self.assertRaisesRegex(ValueError, 'dSYM output outside'):
                                m.build(self.env())
                            self.assertFalse(Path('dist/macos-dsym').exists())
                finally:
                    os.chdir(old)

    def test_package_dsym_requires_and_uuid_checks_every_shipped_rust_binary(self):
        repo = Path(__file__).resolve().parents[2]
        build_script = (repo / 'scripts/build-macos-ci.sh').read_text()
        start = build_script.index('okilum_phase package-dsym\n') + len('okilum_phase package-dsym\n')
        end = build_script.index('\nokilum_phase sign-notarize-staple-app')
        package_block = build_script[start:end]

        dwarfdump_stub = (
            '#!/usr/bin/env python3\n'
            'import sys\n'
            'from pathlib import Path\n'
            'target = Path(sys.argv[-1])\n'
            'if target.is_dir():\n'
            '    dwarf_files = list((target / "Contents/Resources/DWARF").iterdir())\n'
            '    uuid = dwarf_files[0].read_text().strip()\n'
            'else:\n'
            '    uuid = target.read_text().strip()\n'
            'print(f"UUID: {uuid} (arm64) {target}")\n'
        )
        ditto_stub = (
            '#!/usr/bin/env python3\n'
            'import shutil, sys, zipfile\n'
            'from pathlib import Path\n'
            'if "-c" in sys.argv:\n'
            '    src, dst = Path(sys.argv[-2]), Path(sys.argv[-1])\n'
            '    with zipfile.ZipFile(dst, "w") as zf:\n'
            '        for p in sorted(src.rglob("*")):\n'
            '            if p.is_file():\n'
            '                zf.write(p, p.relative_to(src))\n'
            'else:\n'
            '    shutil.copytree(sys.argv[-2], sys.argv[-1], dirs_exist_ok=True)\n'
        )
        otool_stub = '#!/bin/sh\nprintf "segname __LINKEDIT\\n  filesize 4096\\n"\n'

        cases = [
            ('all_present', ['okilum', 'okilum-sync-supervisor', 'okilum-draft-shortcut', 'syncthing'],
             {'okilum': 'UUID-APP', 'okilum-sync-supervisor': 'UUID-SUP', 'okilum-draft-shortcut': 'UUID-DRAFT'},
             True),
            ('older_source_without_draft_shortcut', ['okilum', 'okilum-sync-supervisor', 'syncthing'],
             {'okilum': 'UUID-APP', 'okilum-sync-supervisor': 'UUID-SUP'},
             True),
            ('missing_supervisor_dsym', ['okilum', 'okilum-sync-supervisor', 'okilum-draft-shortcut', 'syncthing'],
             {'okilum': 'UUID-APP', 'okilum-draft-shortcut': 'UUID-DRAFT'},
             False),
            ('missing_draft_shortcut_dsym', ['okilum', 'okilum-sync-supervisor', 'okilum-draft-shortcut', 'syncthing'],
             {'okilum': 'UUID-APP', 'okilum-sync-supervisor': 'UUID-SUP'},
             False),
            ('supervisor_uuid_mismatch', ['okilum', 'okilum-sync-supervisor', 'okilum-draft-shortcut', 'syncthing'],
             {'okilum': 'UUID-APP', 'okilum-sync-supervisor': 'UUID-WRONG', 'okilum-draft-shortcut': 'UUID-DRAFT'},
             False),
            ('draft_shortcut_uuid_mismatch', ['okilum', 'okilum-sync-supervisor', 'okilum-draft-shortcut', 'syncthing'],
             {'okilum': 'UUID-APP', 'okilum-sync-supervisor': 'UUID-SUP', 'okilum-draft-shortcut': 'UUID-WRONG'},
             False),
        ]

        binary_uuids = {
            'okilum': 'UUID-APP',
            'okilum-sync-supervisor': 'UUID-SUP',
            'okilum-draft-shortcut': 'UUID-DRAFT',
            'syncthing': 'UUID-SYNCTHING',
        }

        for name, shipped_bins, dsym_uuids, should_succeed in cases:
            with self.subTest(case=name), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                fake_bin = root / 'bin'
                fake_bin.mkdir()
                for tool, body in [('dwarfdump', dwarfdump_stub), ('ditto', ditto_stub), ('otool', otool_stub)]:
                    p = fake_bin / tool
                    p.write_text(body)
                    p.chmod(p.stat().st_mode | stat.S_IXUSR)

                target_dir = root / 'target'
                rel_dir = target_dir / 'aarch64-apple-darwin/release'
                rel_dir.mkdir(parents=True)
                output_dir = root / 'output'
                app_macos = output_dir / 'Okilum.app/Contents/MacOS'
                app_macos.mkdir(parents=True)

                for b in shipped_bins:
                    (app_macos / b).write_text(binary_uuids[b])
                for b, uuid in dsym_uuids.items():
                    # Cargo uplifts <bin>.dSYM with hyphens, while rustc/dsymutil
                    # names the inner DWARF binary after the underscore crate name.
                    dwarf_name = b.replace('-', '_')
                    dwarf = rel_dir / f'{b}.dSYM/Contents/Resources/DWARF/{dwarf_name}'
                    dwarf.parent.mkdir(parents=True)
                    dwarf.write_text(uuid)

                env = os.environ.copy()
                env.update({
                    'PATH': f'{fake_bin}:{env.get("PATH", "")}',
                    'CARGO_TARGET_DIR': str(target_dir),
                    'APP': str(output_dir / 'Okilum.app'),
                    'OUTPUT': str(output_dir),
                    'SOURCE_SHA': SOURCE,
                })
                env.pop('GITHUB_STEP_SUMMARY', None)

                proc = subprocess.run(
                    ['bash', '-Eeuo', 'pipefail', '-c', package_block],
                    env=env,
                    capture_output=True,
                    text=True,
                )
                dsym_zip = output_dir / f'okilum-macos-arm64-{SOURCE}-dsym.zip'
                if should_succeed:
                    self.assertEqual(proc.returncode, 0, msg=proc.stderr)
                    self.assertTrue(dsym_zip.is_file())
                    with zipfile.ZipFile(dsym_zip) as zf:
                        entries = set(zf.namelist())
                    expected = {
                        f'{b}.dSYM/Contents/Resources/DWARF/{b.replace("-", "_")}'
                        for b in dsym_uuids
                    }
                    self.assertEqual(entries, expected)
                else:
                    self.assertNotEqual(proc.returncode, 0, msg=f'expected failure for {name}')
                    self.assertFalse(dsym_zip.exists())


if __name__ == '__main__':
    unittest.main()
