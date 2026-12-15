#!/usr/bin/env python3
"""Stage exact hosted PDF builds; publish signed release feeds or the unsigned beta."""
import argparse
from hashlib import sha256
import io
import json
import os
from pathlib import Path
import re
import sys
import time
import xml.etree.ElementTree as xml
import zipfile

SCRIPTS = Path(__file__).resolve().parents[1]
VERSION = r'(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)'
WORKFLOW = '.github/workflows/okilum-pdf.yml'
APPIMAGE = 'Okilum-PDF-x86_64.AppImage'
MAC_ZIP = 'Okilum-PDF-macos-arm64.zip'
WINDOWS_ID = 'BeFeast.OkilumPdf'
CHANNEL = 'okilum-pdf'
WIN_FEED = f'releases.{CHANNEL}.json'
WIN_SETUP = f'{WINDOWS_ID}-{CHANNEL}-Setup.exe'
APPCAST = 'okilum-pdf/appcast.xml'
WINDOWS_PREFIX = 'okilum-pdf/windows'
MANIFEST = 'okilum-pdf/release.json'
PUBLIC = 'https://updates.befeast.com'
BETA_PREFIX = 'okilum-pdf/beta'
BETA_MANIFEST = f'{BETA_PREFIX}/beta.json'
BETA_KINDS = ('appimage', 'arch', 'macos-unsigned', 'windows-unsigned')
IMMUTABLE = 'public, max-age=31536000, immutable'


def version(tag):
    match = re.fullmatch(rf'okilum-pdf-v({VERSION})', tag)
    if not match:
        raise ValueError(f'Invalid PDF release tag: {tag}')
    return match[1]


def version_key(value):
    if not re.fullmatch(VERSION, value):
        raise ValueError(f'Invalid PDF version: {value}')
    return tuple(map(int, value.split('.')))


def github():
    sys.path.insert(0, str(SCRIPTS / 'releases'))
    from appimage_artifact import download, transport
    return transport.GitHub(), download


def producer(api, source, branch, wait_seconds):
    """The one completed push run of the hosted workflow for exactly this source and ref."""
    if not re.fullmatch('[0-9a-f]{40}', source):
        raise ValueError('Expected full source commit SHA')
    deadline = time.monotonic() + wait_seconds
    while True:
        result = api.request(f'actions/runs?head_sha={source}&event=push&per_page=100')
        matches = [
            run for run in result['workflow_runs']
            if run['path'] == WORKFLOW and run['head_branch'] == branch
            and run['head_sha'] == source and run['event'] == 'push'
        ]
        if len(matches) > 1:
            raise ValueError('Ambiguous PDF release producer')
        if matches and matches[0]['status'] == 'completed':
            run = matches[0]
            break
        if time.monotonic() >= deadline:
            raise TimeoutError('Hosted PDF release did not finish')
        time.sleep(20)
    if run['conclusion'] != 'success' or run['run_attempt'] != 1:
        raise ValueError(f"PDF release producer {run['id']} did not pass on its original attempt")
    return run


def receive(api, fetch, run, source, kinds, directory):
    artifacts = api.request(f"actions/runs/{run['id']}/artifacts?per_page=100")['artifacts']
    for kind in kinds:
        expected_name = f'okilum-pdf-{kind}-{source}'
        matches = [a for a in artifacts if a['name'] == expected_name and not a['expired']]
        if len(matches) != 1:
            raise ValueError(f'Missing or ambiguous artifact {expected_name}')
        artifact = matches[0]
        data = fetch(api.token, artifact['id'])
        if artifact['digest'] != 'sha256:' + sha256(data).hexdigest():
            raise ValueError(f'Artifact digest mismatch: {expected_name}')
        with zipfile.ZipFile(io.BytesIO(data)) as archive:
            archive.extractall(directory / kind)
    (directory / 'build.txt').write_text(f"{run['run_number']}\n")


def stage(tag, source, directory, wait_seconds):
    version(tag)
    api, fetch = github()
    run = producer(api, source, tag, wait_seconds)
    receive(api, fetch, run, source, ('appimage', 'arch', 'macos-signed', 'windows-payload'), directory)
    print(f"Staged signed macOS and tested hosted packages from GitHub run {run['id']}")


def stage_beta(source, directory, wait_seconds, api=None, fetch=None):
    """Receive the unsigned packages of the hosted main push run for exactly this source."""
    if not re.fullmatch('[0-9a-f]{40}', source):
        raise ValueError('Expected full source commit SHA')
    if api is None:
        api, fetch = github()
    run = producer(api, source, 'main', wait_seconds)
    receive(api, fetch, run, source, BETA_KINDS, directory)
    print(f"Staged unsigned PDF beta build {run['run_number']} from GitHub run {run['id']}")


def windows_release(root, current_version):
    full_name = f'{WINDOWS_ID}-{current_version}-{CHANNEL}-full.nupkg'
    feed = (root / WIN_FEED).read_bytes()
    assets = json.loads(feed)['Assets']
    if len(assets) != 1:
        raise ValueError('Expected one full release in the independent Velopack feed')
    asset, = assets
    if (asset['PackageId'], asset['Version'], asset['FileName'], asset['Type']) != (
            WINDOWS_ID, current_version, full_name, 'Full'):
        raise ValueError('Velopack feed identity mismatch')
    full = root / full_name
    data = full.read_bytes()
    if len(data) != asset['Size'] or sha256(data).hexdigest().upper() != asset['SHA256'].upper():
        raise ValueError('Velopack feed digest mismatch')
    if (root / WIN_SETUP).open('rb').read(2) != b'MZ':
        raise ValueError('Invalid Windows installer')
    return full, feed


def appcast(archive, url, current_version, build, signature):
    namespace = 'http://www.andymatuschak.org/xml-namespaces/sparkle'
    xml.register_namespace('sparkle', namespace)
    rss = xml.Element('rss', version='2.0')
    channel = xml.SubElement(rss, 'channel')
    xml.SubElement(channel, 'title').text = 'Okilum PDF updates'
    item = xml.SubElement(channel, 'item')
    xml.SubElement(item, 'title').text = f'Okilum PDF {current_version}'
    xml.SubElement(item, f'{{{namespace}}}version').text = str(build)
    xml.SubElement(item, f'{{{namespace}}}shortVersionString').text = current_version
    xml.SubElement(item, f'{{{namespace}}}minimumSystemVersion').text = '11.0'
    xml.SubElement(item, 'enclosure', {
        'url': url, 'length': str(archive.stat().st_size), 'type': 'application/octet-stream',
        f'{{{namespace}}}edSignature': signature,
    })
    return xml.tostring(rss, encoding='utf-8', xml_declaration=True)


def publish(tag, source, root):
    if (os.environ.get('GITHUB_REF') != 'refs/tags/' + tag
            or os.environ.get('GITHUB_EVENT_NAME') != 'push'
            or os.environ.get('GITHUB_SHA') != source
            or not re.fullmatch('[0-9a-f]{40}', source)):
        raise ValueError('PDF publication requires the exact release tag')
    sys.path.insert(0, str(SCRIPTS / 'updater'))
    from release import R2
    sys.path.insert(0, str(SCRIPTS / 'releases'))
    from sparkle_sign import sign_archive

    current_version = version(tag)
    build = int((root / 'build.txt').read_text())
    if build < 1:
        raise ValueError('Missing hosted build number')
    store = R2()
    live_cast = store.call('GET', APPCAST)
    if live_cast is not None:
        ns = {'sparkle': 'http://www.andymatuschak.org/xml-namespaces/sparkle'}
        item = xml.fromstring(live_cast).find('./channel/item')
        live_version = version_key(item.findtext('sparkle:shortVersionString', namespaces=ns))
        live_build = int(item.findtext('sparkle:version', namespaces=ns))
        if live_version > version_key(current_version) or live_build > build:
            raise ValueError('Refusing to roll back the PDF appcast')
    live_windows = store.call('GET', f'{WINDOWS_PREFIX}/{WIN_FEED}')
    if live_windows is not None and any(
            version_key(asset['Version']) > version_key(current_version)
            for asset in json.loads(live_windows)['Assets']):
        raise ValueError('Refusing to roll back the PDF Velopack feed')
    previous = json.loads(store.call('GET', MANIFEST) or b'null')
    if previous:
        if previous['version'] == current_version and previous['source'] == source:
            print(f'{tag} already published')
            return
        if version_key(previous['version']) >= version_key(current_version) or previous['build'] >= build:
            raise ValueError('Refusing to roll back the PDF feeds')
    full, feed = windows_release(root / 'windows', current_version)
    appimage = root / 'appimage' / APPIMAGE
    arch = root / 'arch' / f'okilum-pdf-{current_version}-1-x86_64.pkg.tar.zst'
    mac = root / 'macos-signed' / MAC_ZIP
    signature = sign_archive(mac, os.environ['OKILUM_PDF_SPARKLE_ED_PRIVATE_KEY'],
                             os.environ['OKILUM_PDF_SPARKLE_ED_PUBLIC_KEY'])
    prefix = f'okilum-pdf/releases/{tag}'
    cast = appcast(mac, f'{PUBLIC}/{prefix}/{mac.name}', current_version, build, signature)
    deploy = [
        (f'{prefix}/{file.name}', file)
        for file in (appimage, arch, mac, root / 'windows' / WIN_SETUP)
    ] + [(f'{WINDOWS_PREFIX}/{full.name}', full)]
    records = []
    for key, file in deploy:
        data = file.read_bytes()
        put_once(store, key, data)
        records.append({'url': f'{PUBLIC}/{key}', 'sha256': sha256(data).hexdigest(), 'size': len(data)})
    store.put(APPCAST, cast, 'application/xml', 'no-cache')
    store.put(f'{WINDOWS_PREFIX}/{WIN_FEED}', feed, 'application/json', 'no-cache')
    record = {'version': current_version, 'source': source, 'build': build, 'assets': records}
    store.put(MANIFEST, json.dumps(record).encode(), 'application/json', 'no-cache')


def put_once(store, key, data, content_type='application/octet-stream'):
    """Write an immutable object once; a resumed run must find identical bytes."""
    existing = store.call('GET', key)
    if existing is None:
        store.put(key, data, content_type, IMMUTABLE)
    elif sha256(existing).hexdigest() != sha256(data).hexdigest():
        raise ValueError(f'Previously staged PDF artifact has different bytes: {key}')


def beta_release(root, source):
    """Files, checksums, notes and manifest of one unsigned beta build."""
    build = int((root / 'build.txt').read_text())
    if build < 1:
        raise ValueError('Missing hosted build number')
    current_version = f'0.0.{build}'
    files = [
        root / 'appimage' / APPIMAGE,
        root / 'arch' / f'okilum-pdf-{current_version}-1-x86_64.pkg.tar.zst',
        root / 'macos-unsigned' / MAC_ZIP,
        root / 'windows-unsigned' / WIN_SETUP,
    ]
    data = {file.name: file.read_bytes() for file in files}
    if not data[WIN_SETUP].startswith(b'MZ'):
        raise ValueError('Invalid Windows installer')
    base = f'{PUBLIC}/{BETA_PREFIX}/builds/{build}'
    assets = [{'name': name, 'url': f'{base}/{name}', 'sha256': sha256(body).hexdigest(),
               'size': len(body)} for name, body in data.items()]
    sums = ''.join(f"{a['sha256']}  {a['name']}\n" for a in assets)
    rows = '\n'.join(f"| `{a['name']}` | {a['size']} | `{a['sha256']}` |" for a in assets)
    notes = f"""# Okilum PDF beta {current_version}

Build {build} from source `{source}` on `main`.

These packages are **unsigned** test builds. They are not the signed release and
receive no in-app updates; install a newer beta over this one.

- Linux AppImage: `chmod +x {APPIMAGE}` and run it.
- Arch Linux: `sudo pacman -U okilum-pdf-{current_version}-1-x86_64.pkg.tar.zst`.
- macOS (Apple silicon): unzip, then Control-click Okilum PDF and choose Open;
  Gatekeeper warns because the app is not notarized.
- Windows x64: run `{WIN_SETUP}` and choose More info, then Run anyway, in SmartScreen.

Check downloads with `sha256sum -c SHA256SUMS`.

| File | Bytes | SHA-256 |
|---|---|---|
{rows}
"""
    manifest = {
        'channel': 'beta', 'signed': False, 'version': current_version, 'build': build,
        'source': source, 'notes': f'{base}/NOTES.md', 'sha256sums': f'{base}/SHA256SUMS',
        'assets': assets,
    }
    return {'build': build, 'files': data, 'sha256sums': sums.encode(),
            'notes': notes.encode(), 'manifest': manifest}


def beta_decision(previous, source, build):
    """'publish' for a newer build, 'done' for a replay; never roll the beta back."""
    if not previous:
        return 'publish'
    if previous['build'] == build:
        if previous['source'] != source:
            raise ValueError(f'Beta build {build} is already published from a different source')
        return 'done'
    if previous['build'] > build:
        raise ValueError(f"Refusing to roll back the PDF beta from build {previous['build']} to {build}")
    return 'publish'


def publish_beta(source, root, store=None, env=None):
    env = os.environ if env is None else env
    if (env.get('GITHUB_REF') != 'refs/heads/main'
            or env.get('GITHUB_EVENT_NAME') != 'push'
            or env.get('GITHUB_SHA') != source
            or not re.fullmatch('[0-9a-f]{40}', source)):
        raise ValueError('PDF beta publication requires the exact main push')
    release = beta_release(root, source)
    if store is None:
        sys.path.insert(0, str(SCRIPTS / 'updater'))
        from release import R2
        store = R2()
    build = release['build']
    previous = json.loads(store.call('GET', BETA_MANIFEST) or b'null')
    if beta_decision(previous, source, build) == 'done':
        print(f'PDF beta build {build} already published')
        return
    prefix = f'{BETA_PREFIX}/builds/{build}'
    for name, data in release['files'].items():
        put_once(store, f'{prefix}/{name}', data)
    put_once(store, f'{prefix}/SHA256SUMS', release['sha256sums'], 'text/plain; charset=utf-8')
    put_once(store, f'{prefix}/NOTES.md', release['notes'], 'text/markdown; charset=utf-8')
    store.put(BETA_MANIFEST, json.dumps(release['manifest'], indent=2).encode(),
              'application/json', 'no-cache')
    print(f'Published unsigned PDF beta build {build} ({source})')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest='command', required=True)
    for command in ('version', 'stage', 'publish', 'stage-beta', 'publish-beta'):
        command_parser = commands.add_parser(command)
        if not command.endswith('-beta'):
            command_parser.add_argument('--tag', required=True)
        if command != 'version':
            command_parser.add_argument('--source', required=True)
            command_parser.add_argument('--directory', type=Path, required=True)
        if command.startswith('stage'):
            command_parser.add_argument('--wait-seconds', type=int, default=4800)
    args = parser.parse_args()
    if args.command == 'version':
        print(version(args.tag))
    elif args.command == 'stage':
        stage(args.tag, args.source, args.directory, args.wait_seconds)
    elif args.command == 'stage-beta':
        stage_beta(args.source, args.directory, args.wait_seconds)
    elif args.command == 'publish-beta':
        publish_beta(args.source, args.directory)
    else:
        publish(args.tag, args.source, args.directory)


if __name__ == '__main__':
    main()
