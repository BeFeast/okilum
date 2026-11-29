"""Regression witnesses for the Manager's blocking candidate check."""
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import unittest

from compatibility import compare, load_baseline
from probe import FLAGS


class ManagerGateTest(unittest.TestCase):
    def test_matching_contract_passes(self):
        baseline = load_baseline()
        self.assertEqual(compare(baseline, baseline)['status'], 'PASS')

    def run_broken_candidate(self, candidate, mismatch):
        script = Path(__file__).resolve().with_name('probe.py')
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            schema, receipt = root / 'schema.json', root / 'receipt.json'
            schema.write_text(json.dumps(candidate))
            completed = subprocess.run([
                sys.executable, '-B', str(script), '--url', 'http://127.0.0.1:1',
                '--server-binary', sys.executable, '--server-base-dir', scratch,
                '--candidate-schema', str(schema), '--client-probe', sys.executable,
                '--receipt', str(receipt),
            ], capture_output=True, text=True, timeout=20)
            self.assertEqual(completed.returncode, 1, completed.stderr)
            result = json.loads(receipt.read_text())
            self.assertEqual(result['stage'], 'schema')
            self.assertEqual(result['schema_mismatch']['path'], mismatch)
            self.assertEqual(json.loads(completed.stdout), result)
            self.assertTrue(all(result[flag] is False for flag in FLAGS))

    def test_renamed_dispatch_method_names_the_missing_method(self):
        candidate = load_baseline()
        candidate['orchestration.dispatchRenamed.registered'] = candidate.pop(
            'orchestration.dispatchCommand.registered')
        self.run_broken_candidate(candidate, 'orchestration.dispatchCommand.registered')

    def test_missing_dispatch_acknowledgement_names_the_field(self):
        candidate = load_baseline()
        output = candidate['dispatchCommand.output']
        output['schema']['properties'].pop('sequence')
        output['schema']['required'].remove('sequence')
        self.run_broken_candidate(candidate, 'dispatchCommand.output.sequence')

    def test_attachment_type_change_names_the_field(self):
        candidate = load_baseline()
        fields = candidate['attachments.createUploadUrl.output']['schema']['properties']
        fields['attachmentId'] = {'type': 'integer'}
        self.run_broken_candidate(candidate, 'attachments.createUploadUrl.output.attachmentId')

    def test_exporter_checks_every_native_manager_rpc_tag(self):
        scripts = Path(__file__).resolve().parent
        stream = scripts.parent.parent / 'crates/okilum-t3/src/stream'
        pattern = r"""['"]((?:orchestration|attachments|assets|server)\.[a-zA-Z]+)['"]"""
        methods = set()
        for path in [stream.with_suffix('.rs'), *stream.glob('*.rs')]:
            if path.name != 'tests.rs':
                methods.update(re.findall(pattern, path.read_text()))
        self.assertEqual(set(re.findall(pattern, (scripts / 'schema.mjs').read_text())), methods)
        self.assertEqual({root for root in load_baseline() if root.endswith('.registered') and not root.startswith('GET ')},
                         {method + '.registered' for method in methods})

    def test_renamed_shell_route_names_the_missing_route(self):
        candidate = load_baseline()
        route = 'GET /api/orchestration/shell'
        for key in [key for key in candidate if key.startswith(route + '.')]:
            candidate[key.replace('/shell.', '/shell-renamed.')] = candidate.pop(key)
        self.run_broken_candidate(candidate, route + '.registered')

    def test_missing_history_field_names_the_route_and_field(self):
        candidate = load_baseline()
        output = 'GET /api/orchestration/threads/{id}/history.output.decoded'
        fields = candidate[output]['schema']
        fields['properties'].pop('hasMoreHistory')
        fields['required'].remove('hasMoreHistory')
        self.run_broken_candidate(candidate, output + '.hasMoreHistory')

    def test_exporter_checks_every_native_manager_orchestration_http_route(self):
        scripts = Path(__file__).resolve().parent
        src = scripts.parent.parent / 'crates/okilum-t3/src'
        pattern = r"""["'](/api/orchestration/[a-zA-Z0-9_/{}/.-]+)["']"""
        routes = set()
        for path in src.rglob('*.rs'):
            if path.name == 'tests.rs':
                continue
            source = path.read_text().split('#[cfg(test)]', 1)[0]
            for match in re.finditer(pattern, source):
                route = match[1]
                # History assembles URL segments to preserve opaque thread IDs.
                suffix = None
                if path == src / 'stream/auth.rs' and route.endswith('/'):
                    suffix = re.match(
                        r'[^;]*;\s*endpoint\s*\.path_segments_mut\(\)[^;]*?'
                        r'\.push\(thread_id\)\s*\.push\("([^"]+)"\)',
                        source[match.end():])
                    if suffix:
                        route += '{id}/' + suffix[1]
                routes.add(route)
                # A method change also requires updating the exporter contract.
                if suffix:
                    self.assertRegex(source[match.end() + suffix.end():], r'^;\s*let response = http\s*\.get\(endpoint\)')
                else:
                    self.assertRegex(source[:match.start()], r'\.get\([^;]*endpoint\(\s*$')
        self.assertEqual(set(re.findall(pattern, (scripts / 'schema.mjs').read_text())), routes)
        self.assertEqual({root for root in load_baseline() if root.startswith('GET /api/orchestration/')},
                         {f'GET {route}.{kind}' for route in routes
                          for kind in ('registered', 'output.decoded')})
