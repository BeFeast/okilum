#!/usr/bin/env python3
"""Mirror current platform Betas, or promote one accepted source without rebuilding."""
import argparse
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import urllib.error
import urllib.parse
import urllib.request
import xml.etree.ElementTree as ET

import catalog
import release_notes

SCRIPTS = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(SCRIPTS / 'updater'))
from release import R2, Forgejo, promote as promote_macos, update_forgejo_notes
import appcast


def module(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    result = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(result)
    return result


windows = module('windows_publish', SCRIPTS / 'windows/publish.py')
arch = module('arch_publish', SCRIPTS / 'arch/publish.py')
github_auth = module('github_release_auth', SCRIPTS / 'ci/github_auth.py')


class GitHub:
    def __init__(self):
        self.credentials = github_auth.Credentials()

    def call(self, method, path, body=None, binary=False):
        base = 'https://uploads.github.com' if binary else 'https://api.github.com'
        data = body if binary else (catalog.encode(body) if body is not None else None)
        req = urllib.request.Request(base + '/repos/BeFeast/okilum' + path, data=data, method=method,
            headers={'Authorization': 'Bearer ' + self.credentials.token,
                     'Accept': 'application/vnd.github+json',
                     'Content-Type': 'application/octet-stream' if binary else 'application/json',
                     'X-GitHub-Api-Version': '2022-11-28'})
        try:
            with urllib.request.urlopen(req, timeout=300) as response:
                self.credentials.note_quota(getattr(response, 'headers', {}))
                raw = response.read()
                return json.loads(raw) if raw else None
        except urllib.error.HTTPError as error:
            if method == 'GET' and error.code == 404:
                return None
            raise github_auth.http_error(error, f'GitHub release {method} {path.split("?")[0]}') from None


def choose(store, build=None):
    raw = store.call('GET', 'okilum/appcast.xml')
    if raw is None:
        return None
    items = ET.fromstring(raw).findall('./channel/item')
    for item in sorted(items, key=lambda i: int(i.findtext(appcast.s('version'))), reverse=True):
        number = int(item.findtext(appcast.s('version')))
        if build is not None and number != build:
            continue
        value = catalog.bundle(store, item.findtext(appcast.t('source')), number)
        if value:
            return value
        if build is not None:
            raise ValueError('Selected build lacks completed artifacts for all three platforms')
    return None


def choose_beta(store):
    """Resolve public channel heads, never unpublished or merely built artifacts."""
    raw = store.call('GET', 'okilum/appcast.xml')
    win = store.call('GET', 'okilum/windows/beta/releases.beta.json')
    linux = store.call('GET', 'okilum/arch/beta/x86_64/latest.json')
    if raw is None or win is None or linux is None:
        return None
    items = ET.fromstring(raw).findall('./channel/item')
    if not items:
        return None
    mac = max(items, key=lambda i: int(i.findtext(appcast.s('version'))))
    full = [a for a in json.loads(win)['Assets'] if a['Type'] == 'Full']
    if not full:
        raise ValueError('Windows beta has no full package')
    win_build = max(windows.version_key(a['Version'])[2] for a in full)
    win_raw = store.call('GET', f'okilum/windows/builds/{win_build}/release.json')
    if win_raw is None:
        return None
    win_meta = json.loads(win_raw)
    if win_meta['build'] != win_build:
        raise ValueError('Windows channel/archive mismatch')
    arch_meta = json.loads(linux)
    heads = {'macos': (int(mac.findtext(appcast.s('version'))), mac.findtext(appcast.t('source'))),
             'windows': (win_build, win_meta['source']),
             'linux': (arch_meta['build'], arch_meta['source'])}
    platforms = {}
    for platform, (build, source) in heads.items():
        raw = store.call('GET', f'{catalog.PREFIX}/{source}/{platform}.json')
        if raw is None:
            return None
        descriptor = json.loads(raw)
        if (descriptor['platform'], descriptor['build'], descriptor['source']) != (platform, build, source):
            raise ValueError(f'{platform} channel/catalog mismatch')
        platforms[platform] = descriptor
    # The tag is an anchor; per-platform sources in the notes are authoritative.
    return {'build': heads['macos'][0], 'source': heads['macos'][1], 'platforms': platforms}


PDF_BETA = 'okilum-pdf/beta/beta.json'
PDF_BUILDS = 'https://updates.befeast.com/okilum-pdf/beta/builds'
PDF_INSTALL = 'https://github.com/BeFeast/okilum/blob/main/docs/pdf-tool.md#install-the-unsigned-beta'


def pdf_beta_section(store):
    """Markdown for the newest unsigned okilum-pdf beta, or '' when absent or not trustworthy.

    The PDF beta is optional here: a missing, unreadable or malformed manifest never
    blocks the Okilum Beta refresh, it only leaves the section out.
    """
    try:
        raw = store.call('GET', PDF_BETA)
    except (Exception, SystemExit) as error:  # the R2 client exits on HTTP errors
        print(f'PDF beta manifest unreadable ({error}); Beta notes omit it', file=sys.stderr)
        return ''
    if raw is None:
        return ''
    try:
        beta = json.loads(raw)
        build = beta['build']
        base = f'{PDF_BUILDS}/{build}/'
        assets = beta['assets']
        if (beta['channel'] != 'beta' or beta['signed'] is not False
                or type(build) is not int or build < 1 or beta['version'] != f'0.0.{build}'
                or not re.fullmatch('[0-9a-f]{40}', beta['source'])
                or beta['notes'] != base + 'NOTES.md' or beta['sha256sums'] != base + 'SHA256SUMS'
                or not isinstance(assets, list) or not assets):
            raise ValueError('unexpected PDF beta manifest')
        for asset in assets:
            if (not re.fullmatch(r'[A-Za-z0-9][A-Za-z0-9._-]*', asset['name'])
                    or asset['url'] != base + asset['name']
                    or not re.fullmatch('[0-9a-f]{64}', asset['sha256'])
                    or type(asset['size']) is not int or asset['size'] < 1):
                raise ValueError('unexpected PDF beta asset')
    except (ValueError, KeyError, TypeError) as error:
        print(f'PDF beta manifest rejected ({error}); Beta notes omit it', file=sys.stderr)
        return ''
    lines = ['## Okilum PDF (unsigned beta)', '',
             f'Standalone PDF tool, build {build} (`{beta["version"]}`) from source `{beta["source"]}`. '
             'These packages are unsigned test builds, separate from Okilum, with no in-app updates. '
             f'[Install steps]({PDF_INSTALL}).', '',
             '| Download | Bytes | SHA-256 |', '|---|---|---|']
    lines += [f'| [{a["name"]}]({a["url"]}) | {a["size"]} | `{a["sha256"]}` |' for a in assets]
    lines += ['', f'[SHA256SUMS]({beta["sha256sums"]}) · [Release notes]({beta["notes"]})']
    return '\n'.join(lines)


def beta_notes(release, pdf=''):
    lines = ['Experimental Beta. Latest published build for each platform.',
             'These builds may use different main commits; stable promotion requires one accepted source.', '']
    for platform, item in release['platforms'].items():
        lines.append(f'- {platform}: 0.1.{item["build"]}, source `{item["source"]}`')
    lines += ['', 'The beta tag anchors the macOS source; use the platform SHA above for exact provenance.']
    if pdf:
        lines += ['', pdf]
    return '\n'.join(lines)


def checked_git(*args):
    return subprocess.check_output(['git', *args], text=True).strip()


def notes(forgejo, release, previous):
    # First-parent ancestry bounds the release even when branch commits predate it.
    source = release['source']
    revision = f'{previous["source"]}..{source}' if previous else source
    commits = set(checked_git('rev-list', '--first-parent', revision).splitlines())
    lines = []
    page = 1
    while True:
        prs = forgejo.call('GET', f'/pulls?state=closed&sort=recentupdate&limit=50&page={page}')
        for pr in prs:
            if pr.get('merged') and pr.get('merge_commit_sha') in commits:
                title = ' '.join(pr['title'].split())
                lines.append(f'- {title} ([#{pr["number"]}]({pr["html_url"]}))')
        if len(prs) < 50:
            break
        page += 1
    builds = ', '.join(f'{p}: {v["build"]}' for p, v in release['platforms'].items())
    return '\n'.join([f'Same-source builds — {builds}.', '', *lines])


def mirror_tag(release, stable):
    tag = f'v0.1.{release["build"]}' if stable else 'beta'
    checked_git('fetch', '--no-tags', 'origin', 'main')
    checked_git('merge-base', '--is-ancestor', release['source'], 'origin/main')
    # A credential helper sends credentials through stdin, never a logged URL.
    helper = '!f() { echo username=oleg; echo "password=$FORGEJO_TOKEN"; }; f'
    remote = checked_git('ls-remote', 'origin', f'refs/tags/{tag}')
    if stable and remote and remote.split()[0] != release['source']:
        raise ValueError('Stable release tag already names another commit')
    checked_git('tag', '-f', tag, release['source'])
    refspec = ('+' if not stable else '') + f'refs/tags/{tag}:refs/tags/{tag}'
    checked_git('-c', 'credential.helper=', '-c', f'credential.helper={helper}', 'push', 'origin', refspec)
    subprocess.run(['bash', str(SCRIPTS / 'releases/mirror.sh')], check=True,
                   env={**os.environ, 'RELEASE_TAG': tag})
    return tag


def github_release(github, tag, release, files, body, stable):
    # List includes authenticated drafts, including an interrupted replacement.
    current = None
    matches = []
    page = 1
    while True:
        candidates = github.call('GET', f'/releases?per_page=100&page={page}')
        matching = [r for r in candidates if r['tag_name'] == tag or (
            not stable and r.get('name') == 'Beta' and r.get('prerelease')
            and r['tag_name'].startswith('untagged-'))]
        matches.extend(matching)
        if len(candidates) < 100:
            break
        page += 1
    exact = [r for r in matches if r['tag_name'] == tag]
    if len(exact) > 1:
        raise ValueError('Duplicate releases for exact tag; reconcile before retrying')
    # Earlier publications could produce more than one temporary Beta. Keep the
    # exact tagged release, or the oldest Beta identity, and clean up only after
    # its replacement has been published and verified successfully.
    if matches:
        current = exact[0] if exact else min(matches, key=lambda r: r['id'])
    if current is None:
        current = github.call('POST', '/releases', {'tag_name': tag, 'target_commitish': release['source'], 'draft': True,
                              'name': 'Beta' if not stable else release.get('name', f'Okilum 0.1.{release["build"]}'),
                              'prerelease': not stable})
    rid = current['id']
    # Hide an existing rolling release while replacing its matching asset set.
    github.call('PATCH', f'/releases/{rid}', {'draft': True})
    for old in current.get('assets', []):
        github.call('DELETE', f'/releases/assets/{old["id"]}')
    for name, data in files.items():
        github.call('POST', f'/releases/{rid}/assets?name={urllib.parse.quote(name)}', data, binary=True)
    github.call('PATCH', f'/releases/{rid}', {
        'name': release.get('name', f'Okilum 0.1.{release["build"]}') if stable else 'Beta',
        'tag_name': tag, 'target_commitish': release['source'],
        'body': body, 'draft': False, 'prerelease': not stable})
    published = github.call('GET', f'/releases/tags/{tag}')
    if (published is None or published['id'] != rid or published['draft']
            or published['tag_name'] != tag or published['prerelease'] != (not stable)
            or {a['name'] for a in published['assets']} != set(files)):
        raise ValueError('Published GitHub release does not match the requested tag/assets')
    for duplicate in matches:
        if duplicate['id'] != rid:
            github.call('DELETE', f'/releases/{duplicate["id"]}')
    if stable:
        github.call('PATCH', f'/releases/{rid}', {'make_latest': 'true'})


def preflight_stable(store, release):
    """Check all channel rollback guards and archived metadata before mutating any."""
    preflight_windows(store, release)
    preflight_linux_macos(store, release)


def preflight_windows(store, release):
    win_build = release['platforms']['windows']['build']
    meta = json.loads(store.call('GET', f'okilum/windows/builds/{win_build}/release.json'))
    if meta['source'] != release['source'] or meta['build'] != win_build:
        raise ValueError('Windows archived source mismatch')
    class ValidateOnly:
        def call(self, method, key):
            return store.call(method, key)

        def put(self, *_):
            pass

    # Run the real Windows preparation/validation, discarding its planned writes.
    windows.promote(win_build, ValidateOnly())


def preflight_linux_macos(store, release):
    linux = release['platforms']['linux']['build']
    meta = json.loads(store.call('GET', f'okilum/arch/builds/{linux}/manifest.json'))
    if meta['source'] != release['source'] or meta['build'] != linux:
        raise ValueError('Arch archived source mismatch')
    package = release['platforms']['linux']['assets'][0]
    if meta['sha256'] != package['sha256'] or meta['filename'] != package['name']:
        raise ValueError('Arch manifest differs from release catalog')
    old = store.call('GET', 'okilum/arch/stable/x86_64/latest.json')
    if old and json.loads(old)['build'] > linux:
        raise ValueError('Arch stable would roll back')
    preflight_macos(store, release)


def preflight_macos(store, release, tree=None):
    if tree is None:
        tree = ET.ElementTree(ET.fromstring(store.call('GET', 'okilum/appcast.xml')))
    found = False
    for item in tree.findall('./channel/item'):
        if int(item.findtext(appcast.s('version'))) == release['build']:
            mac = release['platforms']['macos']['assets'][0]
            enclosure = item.find('enclosure')
            if (item.findtext(appcast.t('source')) != release['source'] or enclosure is None
                    or enclosure.get('url') != 'https://updates.befeast.com/' + mac['key']
                    or enclosure.get('length') != str(mac['size'])
                    or not enclosure.get(appcast.s('edSignature'))):
                raise ValueError('macOS appcast differs from release catalog')
            found = True
        if item.findtext(appcast.s('channel')) == 'stable' and int(item.findtext(appcast.s('version'))) > release['build']:
            raise ValueError('macOS stable would roll back')
    if not found:
        raise ValueError('Selected macOS build is absent from appcast')


def promote_mac_only(store, build, supersede_pending=False, forgejo=None):
    """Promote only verified Mac payloads; never mutate cross-platform releases."""
    if build is None or build < 1:
        raise ValueError('mac_only requires a positive explicit build')
    key = f'{catalog.PREFIX}/macos-stable.json'
    pending_key = f'{catalog.PREFIX}/macos-promoting.json'
    previous_raw = store.call('GET', key)
    previous = json.loads(previous_raw) if previous_raw else None
    # An interrupted all-platform transaction must not be silently abandoned.
    global_pending = store.call('GET', f'{catalog.PREFIX}/promoting.json')
    global_done = store.call('GET', f'{catalog.PREFIX}/stable.json')
    if global_pending:
        pending = json.loads(global_pending)
        done = json.loads(global_done) if global_done else None
        if done is None or done['build'] != pending['build']:
            if not supersede_pending or build <= pending['build']:
                raise ValueError('Finish the interrupted promotion or explicitly supersede it with a newer build')
    pending_raw = store.call('GET', pending_key)
    pending = json.loads(pending_raw) if pending_raw else None
    if pending and pending != previous and pending['build'] != build:
        if not supersede_pending or build <= pending['build']:
            raise ValueError('Finish the interrupted Mac promotion or explicitly supersede it with a newer build')
    raw = store.call('GET', 'okilum/appcast.xml')
    tree = ET.ElementTree(ET.fromstring(raw)) if raw else None
    item = appcast.find(tree, build) if tree is not None else None
    if item is None:
        raise ValueError('Selected macOS build is absent from appcast')
    source = item.findtext(appcast.t('source'))
    descriptor_raw = store.call('GET', f'{catalog.PREFIX}/{source}/macos.json')
    if descriptor_raw is None:
        raise ValueError('Selected Mac build lacks completed catalog')
    descriptor = json.loads(descriptor_raw)
    if (descriptor.get('platform'), descriptor.get('source'), descriptor.get('build')) != ('macos', source, build):
        raise ValueError('Mac catalog source/build mismatch')
    release = {'build': build, 'source': source, 'platforms': {'macos': descriptor}}
    if pending and pending['build'] == build and pending != release:
        raise ValueError('Mac catalog changed during interrupted promotion')
    if previous and previous['build'] > build:
        raise ValueError('Refusing Mac release rollback')
    preflight_macos(store, release, tree)
    files = {}
    for asset in descriptor['assets']:
        name = asset['name']
        if name in files or (name != 'Okilum-macos.zip' and name != f'Okilum-0.1.{build}.dmg'):
            raise ValueError('Unexpected Mac asset')
        data = store.call('GET', asset['key'])
        if data is None or len(data) != asset['size'] or hashlib.sha256(data).hexdigest() != asset['sha256']:
            raise ValueError(f'Artifact verification failed: {name}')
        files[name] = data
    if 'Okilum-macos.zip' not in files or f'Okilum-0.1.{build}.dmg' not in files:
        raise ValueError('Mac-only promotion requires verified zip and DMG')
    store.put(pending_key, catalog.encode(release), 'application/json', 'no-cache')
    # Notes and preflight must use the same exact appcast snapshot.
    notes_store = SimpleNamespace(call=lambda method, key: raw if key == 'okilum/appcast.xml' else store.call(method, key))
    forgejo = forgejo or Forgejo()
    stable_notes = release_notes.prepare_stable(notes_store, forgejo, 'macos', build, source)
    release_notes.record(store, stable_notes)
    # Stable uses the same canonical notes as the in-app build history.
    appcast.promote(tree, SimpleNamespace(build=build, notes_json=json.dumps(stable_notes)))
    ET.indent(tree, '  ')
    store.put('okilum/appcast.xml', ET.tostring(tree.getroot(), encoding='utf-8', xml_declaration=True),
              'application/xml', 'no-cache')
    store.put('okilum/macos/latest.zip', files['Okilum-macos.zip'], 'application/zip', 'no-cache')
    store.put('okilum/macos/stable/Okilum.dmg', files[f'Okilum-0.1.{build}.dmg'],
              'application/x-apple-diskimage', 'no-cache')
    update_forgejo_notes(forgejo, build, stable_notes)
    store.put(key, catalog.encode(release), 'application/json', 'no-cache')
    print(f'Published Mac Stable only: {build}')


def complete_windows(store, github, build, forgejo=None):
    """Put the re-signed Windows build of the current stable commit on stable (#1104).

    Stable already carries `build` with an unsigned Windows build; after the owner's
    SimplySign login the same bytes are re-signed into a new Windows build of the same
    commit. Only Windows changes: its feed, its catalog entry and its files on the
    existing GitHub release. Mac, Linux, the tag and the release notes stay as published.
    """
    key = f'{catalog.PREFIX}/stable.json'
    previous = json.loads(store.call('GET', key) or 'null')
    if previous is None or previous['build'] != build:
        raise ValueError(f'Stable is not build {build}; promote it normally')
    release = choose(store, build)  # the catalog now, not the earlier promotion snapshot
    if release is None or release['source'] != previous['source']:
        raise ValueError('The catalog for this build names another commit than stable')
    for platform in ('macos', 'linux'):
        if release['platforms'][platform] != previous['platforms'][platform]:
            raise ValueError(f'{platform} changed since the stable promotion; promote normally')
    if release['platforms']['windows'] == previous['platforms']['windows']:
        print('Stable Windows is already this build')
        return
    preflight_windows(store, release)
    files = catalog.download(store, release)
    tag = f'v0.1.{build}'
    published = github.call('GET', f'/releases/tags/{tag}')
    if published is None:
        raise ValueError(f'GitHub release {tag} is missing')
    stable_notes = release_notes.prepare_stable(store, forgejo, 'windows',
                        release['platforms']['windows']['build'], release['source'])
    release_notes.record(store, stable_notes)
    windows.promote(release['platforms']['windows']['build'], store)
    github_release(github, tag, release, files, published.get('body') or '', True)
    store.put(f'{catalog.PREFIX}/promoting.json', catalog.encode(release), 'application/json', 'no-cache')
    store.put(key, catalog.encode(release), 'application/json', 'no-cache')
    print(f"Stable Windows is now {release['platforms']['windows']['build']} for {build}")


def execute(store, github, forgejo, build=None, supersede_pending=False, skip_windows=False):
    stable = build is not None
    if skip_windows and not stable:
        raise ValueError('skip_windows needs an explicit stable build')
    channel = 'stable' if stable else 'beta'
    key = f'{catalog.PREFIX}/{channel}.json'
    old = store.call('GET', key)
    previous = json.loads(old) if old else None
    # Snapshot an in-progress stable transaction so retries cannot select new
    # platform reruns for the same source. Feeds across OSes are not atomic.
    pending_key = f'{catalog.PREFIX}/promoting.json'
    pending = store.call('GET', pending_key) if stable else None
    if pending:
        candidate = json.loads(pending)
        if candidate['build'] != build and (previous is None or previous['build'] != candidate['build']):
            if not supersede_pending or build <= candidate['build']:
                raise ValueError('Finish the interrupted promotion or explicitly supersede it with a newer build')
        release = candidate if candidate['build'] == build else choose(store, build)
    else:
        release = choose(store, build) if stable else choose_beta(store)
    if release is None:
        if stable:
            raise ValueError('Unknown selected build')
        print('No complete catalogs for current platform beta heads yet')
        return
    if skip_windows:
        # #1378: Mac and Linux go first; Windows keeps the signed build of the previous
        # stable, with its own source, until --windows-only after the re-sign.
        if previous is None:
            raise ValueError('skip_windows needs a previous stable Windows build to keep')
        release = {**release, 'platforms': {**release['platforms'],
                                            'windows': previous['platforms']['windows']}}
    if previous and previous['build'] > release['build']:
        raise ValueError('Refusing release rollback')
    if previous and not stable:
        for platform, item in release['platforms'].items():
            if previous['platforms'][platform]['build'] > item['build']:
                raise ValueError(f'Refusing {platform} beta rollback')
    pdf = '' if stable else pdf_beta_section(store)
    if previous == release:
        if stable:
            print(f'{channel} already published')
            return
        current = github.call('GET', '/releases/tags/beta')
        if current is not None:
            # Same Okilum heads: only the PDF beta section can have changed. Update the
            # body in place; assets, tag and feeds stay as published.
            body = beta_notes(release, pdf)
            if (current.get('body') or '') != body:
                github.call('PATCH', f'/releases/{current["id"]}', {'body': body})
                print('beta notes refreshed')
            else:
                print(f'{channel} already published')
            return
    files = catalog.download(store, release)
    prior_stable = store.call('GET', f'{catalog.PREFIX}/stable.json')
    body = (notes(forgejo, release, json.loads(prior_stable) if prior_stable else None)
            if stable else beta_notes(release, pdf))
    if stable:
        if skip_windows:
            preflight_linux_macos(store, release)
        else:
            preflight_stable(store, release)
        # Validate Arch signature and metadata before touching Windows/macOS.
        with arch.SigningKey() as signing, tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp)
            name = arch.package_name(release['platforms']['linux']['build'])
            path = directory / name
            path.write_bytes(files[name])
            Path(str(path) + '.sig').write_bytes(files[name + '.sig'])
            signing.verify(path)
            arch.validate_package(path, release['platforms']['linux']['build'])
            # All existing promotion/signature checks above run before notes or
            # feeds change. Capture each platform's actual Stable predecessor.
            promoted = ['macos', 'linux'] + ([] if skip_windows else ['windows'])
            stable_notes = {platform: release_notes.prepare_stable(
                                store, forgejo, platform,
                                release['platforms'][platform]['build'], release['source'])
                            for platform in promoted}
            store.put(pending_key, catalog.encode(release), 'application/json', 'no-cache')
            # Pin ranges before changing feeds; retries must retain predecessors.
            for payload in stable_notes.values():
                release_notes.record(store, payload)
            # Mirror/tag first: an unavailable GitHub cannot leave promoted feeds.
            tag = mirror_tag(release, True)
            arch.execute(SimpleNamespace(command='promote', build=release['platforms']['linux']['build']),
                         store, signing, directory)
            if not skip_windows:
                windows.promote(release['platforms']['windows']['build'], store)
            promote_macos(SimpleNamespace(app='okilum', build=release['build'],
                                          release_notes=stable_notes['macos']))
        store.put('okilum/macos/latest.zip', files['Okilum-macos.zip'], 'application/zip', 'no-cache')
        # Builds before #993 have no DMG; the stable DMG then keeps its previous build.
        for item in release['platforms']['macos']['assets'][1:]:
            if item['name'].endswith('.dmg'):
                store.put('okilum/macos/stable/Okilum.dmg', files[item['name']],
                          'application/x-apple-diskimage', 'no-cache')
    else:
        tag = mirror_tag(release, False)
    github_release(github, tag, release, files, body, stable)
    store.put(key, catalog.encode(release), 'application/json', 'no-cache')
    print(f'Published {channel}: {release["build"]}')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--build', type=int, help='Explicit stable promotion: accepted macOS build')
    parser.add_argument('--supersede-pending', action='store_true',
                        help='Owner-approved recovery: replace an interrupted promotion with a newer build')
    parser.add_argument('--windows-only', action='store_true',
                        help='Stable only: put the re-signed Windows build of this stable build on stable (#1104)')
    parser.add_argument('--mac-only', action='store_true',
                        help='With --build: only Mac appcast/zip/DMG; no other feeds, tag or notes')
    parser.add_argument('--skip-windows', action='store_true',
                        help='With --build: promote Mac and Linux; stable keeps its signed Windows build (#1378)')
    args = parser.parse_args()
    if args.mac_only:
        if args.build is None or args.windows_only or args.skip_windows:
            parser.error('--mac-only requires --build and excludes other platform modes')
        promote_mac_only(R2(), args.build, args.supersede_pending)
        raise SystemExit(0)
    if args.skip_windows and (args.build is None or args.windows_only):
        parser.error('--skip-windows requires --build and excludes --windows-only')
    if args.windows_only:
        if args.build is None:
            parser.error('--windows-only requires --build')
        complete_windows(R2(), GitHub(), args.build, Forgejo())
        raise SystemExit(0)
    if args.supersede_pending and args.build is None:
        parser.error('--supersede-pending requires --build')
    if args.build is not None and args.build < 1:
        parser.error('Build must be positive')
    execute(R2(), GitHub(), Forgejo(), args.build, args.supersede_pending, args.skip_windows)
