#!/usr/bin/env python3
"""Hosted T3 semantic contract check and actual native runtime round trips."""
import argparse
import difflib
import hashlib
import json
import os
from pathlib import Path
import re
import signal
import socket
import subprocess
import sys
import tarfile
import tempfile
import time
import tomllib
import urllib.error
import urllib.parse
import urllib.request
import uuid

from compatibility import compare, load_baseline

UPSTREAM = 'pingdotgg/t3code'
MARKER = '<!-- okilum-t3-nightly-contract -->'
ROOT = Path(__file__).resolve().parents[2]
RUNTIME_PROOFS = ('pair', 'environment_capabilities', 'subscribe_thread', 'resume_thread',
                  'subscribe_shell', 'dispatch_command', 'attachment_transfer')
# Descriptor flags the native client reads (crates/okilum-t3 stream/capabilities.rs).
CONSUMED_CAPABILITIES = frozenset({'questionAttachments', 'attachmentUploads',
                                   'fileAttachments.maxUploadBytes'})
# Only fixed labels emitted by examples/nightly_contract.rs may enter reports.
NATIVE_STAGES = frozenset({
    'preflight', 'descriptor', 'native_pair', 'environment_profile', 'scratch_identity', 'initial_subscribe',
    'initial_snapshot_decode_and_completion', 'resume_subscribe',
    'resume_decode_and_completion', 'shell_subscribe_and_completion',
    'scratch_dispatch', 'dispatch_snapshot_verification', 'scratch_attachment_transfer',
    'http_shell',
})


GITHUB_API = 'https://api.github.com/'


def request(url, *, data=None, token=None, method=None):
    headers = {'User-Agent': 'okilum-t3-contract', 'Accept': 'application/vnd.github+json'}
    if token:
        # The Actions token never goes to downloads, redirects or the disposable T3 server.
        if not url.startswith(GITHUB_API):
            raise ValueError('GitHub token is sent only to the GitHub REST API')
        headers['Authorization'] = 'Bearer ' + token
    if data is not None:
        headers['Content-Type'] = 'application/json'
        data = json.dumps(data).encode()
    with urllib.request.urlopen(urllib.request.Request(
            url, data=data, headers=headers, method=method), timeout=60) as response:
        return response.read()


def upstream_releases(token):
    # Anonymous REST reads share the hosted runner IP's 60/hour budget and failed on
    # 2026-11-15 with 403 before any contract check ran. run() requires the read-only
    # Actions token, which has its own per-repository budget for public releases.
    try:
        return json.loads(request(f'{GITHUB_API}repos/{UPSTREAM}/releases?per_page=30', token=token))
    except urllib.error.HTTPError as error:
        if error.code in (403, 429) and (error.headers.get('x-ratelimit-remaining') == '0'
                                         or error.headers.get('retry-after')):
            raise RuntimeError('GitHub releases API rate limit exhausted ('
                               + ('authenticated' if token else 'anonymous') + '); no contract check ran') from None
        raise


def latest(releases):
    candidates = [r for r in releases if not r['draft'] and re.fullmatch(
        r'v\d+\.\d+\.\d+-nightly\.[0-9.]+', r['tag_name'])]
    if not candidates:
        raise ValueError('No official nightly release in response')
    return max(candidates, key=lambda r: r['published_at'])


def extract(data, destination):
    archive = destination.parent / (destination.name + '.tar.gz')
    archive.write_bytes(data)
    destination.mkdir()
    with tarfile.open(archive) as packed:
        # data filter rejects traversal and links outside destination.
        packed.extractall(destination, filter='data')


def command(args, *, cwd=None, env=None, timeout=180):
    return subprocess.check_output(args, cwd=cwd, env=env, timeout=timeout,
                                   stderr=subprocess.STDOUT, text=True)


def snapshot(upstream, output):
    workspace = (upstream / 'pnpm-workspace.yaml').read_text()
    matches = re.findall(r'^  effect: ([0-9A-Za-z.+-]+)$', workspace, re.M)
    if len(matches) != 1:
        raise ValueError('Cannot identify exact upstream Effect version')
    # Only the contracts runtime dependency; no upstream lifecycle/build scripts.
    dependencies = upstream.parent / 'schema-dependencies'
    dependencies.mkdir()
    (dependencies / 'package.json').write_text('{"private":true}')
    command(['npm', 'install', '--prefix', str(dependencies), '--ignore-scripts',
             '--no-audit', '--no-fund', '--workspaces=false', '--package-lock=false',
             '--no-save', 'effect@' + matches[0]], timeout=300)
    (upstream / 'node_modules').symlink_to(dependencies / 'node_modules', target_is_directory=True)
    command(['node', str(ROOT / 'scripts/t3-contract/schema.mjs'), str(upstream), str(output)])
    return matches[0]


def fixture_thread(binary, base, env, origin, *, expected_title=None):
    """Official MCP creates an idle scratch fixture, not a native-operation assertion."""
    if expected_title is not None and (not isinstance(expected_title, str) or not expected_title.strip()):
        raise ValueError('Fixture title must be nonempty')
    token = command([str(binary), 'auth', 'session', 'issue', '--base-dir', str(base),
                     '--subject', 'mcp-client', '--scope', 'orchestration:read',
                     '--scope', 'orchestration:operate', '--token-only'], env=env).strip()
    session = None
    def rpc(method, params, identifier=None):
        nonlocal session
        body = {'jsonrpc': '2.0', 'method': method, 'params': params}
        if identifier is not None:
            body['id'] = identifier
        headers = {'Authorization': 'Bearer ' + token, 'Content-Type': 'application/json',
                   'Accept': 'application/json, text/event-stream'}
        if session:
            headers['mcp-session-id'] = session
        req = urllib.request.Request(origin + '/mcp', data=json.dumps(body).encode(), headers=headers)
        with urllib.request.urlopen(req, timeout=30) as response:
            session = response.headers.get('mcp-session-id', session)
            data = response.read()
            if identifier is None:
                return None
            if response.headers.get('Content-Type', '').startswith('text/event-stream'):
                replies = [json.loads(line[6:]) for line in data.decode().splitlines()
                           if line.startswith('data: ')]
                reply = next(x for x in replies if x.get('id') == identifier)
            else:
                reply = json.loads(data)
        if 'error' in reply or reply.get('id') != identifier:
            raise ValueError('Idle fixture MCP setup failed')
        return reply['result']
    rpc('initialize', {'protocolVersion': '2024-11-05', 'capabilities': {},
                      'clientInfo': {'name': 'okilum-nightly-fixture', 'version': '1'}}, 1)
    rpc('notifications/initialized', {})
    result = rpc('tools/call', {'name': 't3_thread_launch', 'arguments': {
        'title': expected_title or 'Disposable nightly subscription fixture', 'scratch': True,
        'modelSelection': {'instanceId': 'codex', 'model': 'gpt-5-codex'}}}, 2)
    if result.get('isError'):
        raise ValueError('Idle fixture launch rejected')
    launched = result.get('structuredContent')
    if not isinstance(launched, dict):
        texts = [x['text'] for x in result.get('content', []) if x.get('type') == 'text']
        if len(texts) != 1:
            raise ValueError('Idle fixture result has no single structured payload')
        launched = json.loads(texts[0])
    if not launched.get('threadId') or launched.get('runId') is not None:
        raise ValueError('Fixture must be an idle thread, never an agent run')
    return launched['threadId']


def native_roundtrip(binary, base, env, origin, probe):
    expected_title = 'Okilum contract scratch ' + str(uuid.uuid4())
    thread_id = fixture_thread(binary, base, env, origin, expected_title=expected_title)
    pairing = json.loads(command([str(binary), 'auth', 'pairing', 'create',
                                  '--base-dir', str(base), '--json'], env=env))
    # Pairing is performed by NativeToken::pair in the real Rust client. No Python
    # token exchange or raw WebSocket operation substitutes for tested methods.
    child_env = {**env, 'GITHUB_ACTIONS': 'true', 'RUNNER_ENVIRONMENT': 'github-hosted'}
    completed = subprocess.run([str(probe)], env=child_env, input=json.dumps({
        'origin': origin, 'credential': pairing['credential'], 'thread_id': thread_id,
        'expected_title': expected_title}),
        text=True, capture_output=True, timeout=150, check=False)
    if completed.returncode != 0:
        # No subprocess output: a future panic must not echo the stdin credential.
        try:
            failure = json.loads(completed.stdout)
        except ValueError:
            failure = {}
        stage = failure.get('stage') if isinstance(failure, dict) else None
        if not isinstance(stage, str) or stage not in NATIVE_STAGES:
            stage = 'unclassified_client_exit'
        raise ValueError('Real okilum-t3 pair/snapshot/resume probe failed at '
                         + stage + ' (exit ' + str(completed.returncode) + ')')
    result = json.loads(completed.stdout)
    # A capability flag the server stopped advertising leaves environment_capabilities
    # false and names the flag; that receipt is kept so the report shows which one.
    # Every other proof must hold, or the receipt is incomplete.
    if (not isinstance(result, dict)
            or not all(result.get(key) is True for key in RUNTIME_PROOFS
                       if key != 'environment_capabilities')
            or capability_unknown(result) is None
            or (result.get('environment_capabilities') is True) != (capability_unknown(result) == [])):
        raise ValueError('Incomplete real-client round-trip receipt')
    return result


def capability_unknown(native):
    """Names of consumed flags the native client could not read, or None if malformed."""
    unknown = native.get('capability_unknown') if isinstance(native, dict) else None
    if (not isinstance(unknown, list)
            or not all(isinstance(name, str) and name in CONSUMED_CAPABILITIES for name in unknown)):
        return None
    return unknown


def bootstrap(binary, version, directory, probe):
    home = directory / 'home'
    home.mkdir(mode=0o700)
    base = home / 't3'
    # Explicit allowlist: no provider credentials, agents, proxy auth or inherited T3 config.
    env = {'PATH': os.environ.get('PATH', os.defpath), 'LANG': 'C.UTF-8', 'TZ': 'UTC',
           'HOME': str(home), 'T3CODE_HOME': str(base),
           'XDG_CONFIG_HOME': str(home / '.config'), 'XDG_CACHE_HOME': str(home / '.cache')}
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        port = sock.getsockname()[1]
    origin = f'http://127.0.0.1:{port}'
    # Logs can contain pairing credentials, so keep them private and never upload them.
    log = directory / 'private-server.log'
    descriptor = None
    with log.open('w') as stream:
        process = subprocess.Popen([str(binary), 'serve', '--base-dir', str(base),
                                    '--host', '127.0.0.1', '--port', str(port)],
                                   cwd=home, env=env, stdout=stream, stderr=stream,
                                   start_new_session=True)
        try:
            deadline = time.monotonic() + 60
            while time.monotonic() < deadline:
                if process.poll() is not None:
                    raise RuntimeError('Disposable server exited before descriptor readiness')
                try:
                    descriptor = json.loads(request(origin + '/.well-known/t3/environment'))
                    break
                except (OSError, ValueError):
                    time.sleep(0.25)
            if descriptor is None:
                raise TimeoutError('Disposable server readiness exceeded 60s')
            if descriptor['serverVersion'] != version.removeprefix('v'):
                raise ValueError('Downloaded server descriptor version mismatch')
            native = native_roundtrip(binary, base, env, origin, probe)
            return {'serverVersion': descriptor['serverVersion'],
                    'native_client': native,
                    'deferred_operations': []}
        finally:
            primary = sys.exception()
            try:
                if process.poll() is None:
                    os.killpg(process.pid, signal.SIGTERM)
                try:
                    process.wait(timeout=15)
                except subprocess.TimeoutExpired:
                    os.killpg(process.pid, signal.SIGKILL)
                    process.wait(timeout=5)
            except Exception as cleanup:
                if primary is not None:
                    raise RuntimeError(
                        f'Bootstrap failed ({type(primary).__name__}: {primary}); '
                        f'cleanup failed ({type(cleanup).__name__}: {cleanup})') from primary
                raise


def build_client():
    with (ROOT / 'rust-toolchain.toml').open('rb') as source:
        toolchain = tomllib.load(source)['toolchain']['channel']
    command(['rustup', 'toolchain', 'install', toolchain, '--profile', 'minimal'],
            cwd=ROOT, timeout=300)
    command(['bash', 'scripts/vendor-setup.sh'], cwd=ROOT, timeout=300)
    command(['bash', 'scripts/vendor-setup.sh', '--verify'], cwd=ROOT, timeout=120)
    command(['cargo', 'build', '--locked', '-p', 'okilum-t3', '--example', 'nightly_contract'],
            cwd=ROOT, timeout=600)
    target = Path(os.environ.get('CARGO_TARGET_DIR', ROOT / 'target'))
    probe = (target / 'debug/examples/nightly_contract').resolve()
    return probe


def safe_error(error):
    return type(error).__name__ + ': ' + (
        'subprocess failed' if isinstance(error, subprocess.SubprocessError) else str(error))


def observe_schema(release, root, output, receipt):
    source = request(f"https://codeload.github.com/{UPSTREAM}/tar.gz/refs/tags/{release['tag_name']}")
    receipt['source_archive_sha256'] = hashlib.sha256(source).hexdigest()
    extract(source, root / 'source')
    sources = list((root / 'source').iterdir())
    if len(sources) != 1 or not sources[0].is_dir():
        raise ValueError('Unexpected upstream source archive layout')
    receipt['effect_version'] = snapshot(sources[0], output / 'actual-schema.json')
    baseline = load_baseline()
    expected = json.dumps(baseline, indent=2, sort_keys=True) + '\n'
    actual = (output / 'actual-schema.json').read_text()
    delta = ''.join(difflib.unified_diff(expected.splitlines(True), actual.splitlines(True),
                                       fromfile='committed', tofile=release['tag_name']))
    (output / 'schema.diff').write_text(delta)
    receipt['schema_drift'] = bool(delta)
    receipt['schema_compatibility'] = compare(json.loads(actual), baseline)
    receipt['schema_breaking'] = receipt['schema_compatibility']['status'] != 'PASS'
    receipt['schema_consumer_baseline'] = json.loads(
        (ROOT / 'scripts/t3-contract/consumer-baseline.json').read_text())


def contract_status(receipt):
    native = receipt.get('bootstrap', {}).get('native_client', {})
    return 'PASS' if (not receipt.get('schema_error') and not receipt.get('bootstrap_error')
                      and receipt.get('schema_compatibility', {}).get('status') == 'PASS'
                      and isinstance(native, dict)
                      and all(native.get(key) is True for key in RUNTIME_PROOFS)) else 'FAIL'


def run(output):
    # Read the token once and drop it from the environment, so unit tests, rustup,
    # vendor setup, cargo and every T3 child process inherit no credential.
    token = os.environ.pop('GITHUB_TOKEN', None) or None
    if os.environ.get('GITHUB_ACTIONS') != 'true' or os.environ.get('RUNNER_ENVIRONMENT') != 'github-hosted':
        raise RuntimeError('Server contract probe runs only on GitHub-hosted Actions')
    receipt = {'enabled_operations': ['NativeToken::pair', 'server.getConfig capability flags',
                                      'subscribeThread snapshot', 'subscribeThread resume',
                                      'subscribeShell snapshot/completion', 'dispatchCommand title update',
                                      'scratch attachment upload/download/delete'],
               'deferred_operations': []}
    output.mkdir(parents=True, exist_ok=True)
    try:
        if not token:
            # The workflow always passes github.token; without it the inventory read
            # would silently fall back to the shared anonymous budget.
            raise RuntimeError('GITHUB_TOKEN is missing or empty; refusing an anonymous '
                               'GitHub releases read')
        command(['python3', '-m', 'unittest', 'discover', '-s',
                 str(ROOT / 'scripts/t3-contract'), '-p', 'test_*.py', '-v'])
        receipt['harness_regressions'] = 'PASS'
        release = latest(upstream_releases(token))
        receipt['version'] = release['tag_name']
        receipt['release_url'] = release['html_url']
        with tempfile.TemporaryDirectory(prefix='okilum-t3-contract-') as temporary:
            root = Path(temporary)
            # Schema and client failures are independent observations. Never lose the
            # upstream version/diff just because Rust/vendor installation is unavailable.
            try:
                observe_schema(release, root, output, receipt)
            except Exception as error:
                receipt['schema_error'] = safe_error(error)
            try:
                probe = build_client()
                receipt['client_source'] = command(['git', 'rev-parse', 'HEAD'], cwd=ROOT).strip()
                receipt['client_binary_sha256'] = hashlib.sha256(probe.read_bytes()).hexdigest()
                asset = next(a for a in release['assets'] if a['name'] ==
                             f"t3-{release['tag_name'][1:]}-linux-x64.tar.gz")
                data = request(asset['browser_download_url'])
                digest = 'sha256:' + hashlib.sha256(data).hexdigest()
                if asset.get('digest') != digest:
                    raise ValueError('Release asset SHA256 missing or mismatched')
                receipt['asset_digest'] = digest
                extract(data, root / 'binary')
                binaries = [p for p in (root / 'binary').rglob('t3')
                            if p.is_file() and os.access(p, os.X_OK)]
                if len(binaries) != 1:
                    raise ValueError('Expected one official T3 executable')
                receipt['bootstrap'] = bootstrap(binaries[0], release['tag_name'], root, probe)
                unknown = capability_unknown(receipt['bootstrap']['native_client'])
                if unknown:
                    receipt['capability_error'] = ('Server no longer advertises capability flags the '
                                                   'native client reads (feature degraded): '
                                                   + ', '.join(sorted(unknown)))
            except Exception as error:
                receipt['bootstrap_error'] = safe_error(error)
        receipt['status'] = contract_status(receipt)
    except Exception as error:
        # Do not include subprocess output: CLI diagnostics may contain one-time credentials.
        receipt['status'] = 'ERROR'
        receipt['error'] = safe_error(error)
    (output / 'result.json').write_text(json.dumps(receipt, indent=2) + '\n')
    return receipt


def report(output):
    result = json.loads((output / 'result.json').read_text())
    if result['status'] == 'PASS':
        return
    repository = os.environ['GITHUB_REPOSITORY']
    token = os.environ['GITHUB_TOKEN']
    base = f'https://api.github.com/repos/{repository}'
    # One normal Actions issue inventory read, not workflow/run polling.
    issues = json.loads(request(base + '/issues?state=all&labels=t3-contract&per_page=100', token=token))
    if len(issues) >= 100:
        raise ValueError('Incident inventory may be truncated; refusing another issue')
    matches = [i for i in issues if MARKER in (i.get('body') or '') and 'pull_request' not in i]
    if len(matches) > 1:
        raise ValueError('Multiple T3 contract incident issues; refusing another')
    delta = (output / 'schema.diff').read_text() if (output / 'schema.diff').exists() else '(schema generation unavailable)'
    run_url = f"https://github.com/{repository}/actions/runs/{os.environ['GITHUB_RUN_ID']}"
    body = (MARKER + '\nNightly T3 protocol contract observation (#1789). Real-client pair, descriptor capability flags the client reads, thread snapshot/resume, shell snapshot/completion and harmless scratch-thread title dispatch are required. Schema additions are informational; breaking or unknown changes fail.\n\n'
            + '```json\n' + json.dumps(result, indent=2) + '\n```\n\n' + run_url
            + '\n\n```diff\n' + delta[:45000] + '\n```\nFull diff and actual schema: workflow artifact.\n')
    if matches:
        request(base + f"/issues/{matches[0]['number']}", token=token,
                method='PATCH', data={'body': body, 'state': 'open'})
    else:
        # The label must exist; GitHub ignores nonexistent labels on issue creation.
        try:
            request(base + '/labels/t3-contract', token=token)
        except urllib.error.HTTPError as error:
            if error.code != 404:
                raise
            request(base + '/labels', token=token, data={'name': 't3-contract', 'color': 'd876e3'})
        request(base + '/issues', token=token, data={
            'title': 'T3 nightly protocol contract drift or bootstrap failure',
            'body': body, 'labels': ['t3-contract']})


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('command', choices=['run', 'report'])
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    if args.command == 'report':
        report(args.output)
    else:
        result = run(args.output.resolve())
        print(json.dumps(result, indent=2))
        raise SystemExit(0 if result['status'] == 'PASS' else 1)
