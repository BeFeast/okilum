#!/usr/bin/env python3
"""Publish macOS builds to the shared BeFeast update feed and Forgejo releases.

  release.py --app okilum publish ARCHIVE --build N --short-version V
             --source SHA --tree SHA --signature EDSIG --channel beta
  release.py --app okilum promote --build N
  release.py --app okilum prune [--dry-run]

The feed is the Cloudflare R2 bucket `befeast-updates` behind
https://updates.befeast.com, one folder per app: `<app>/appcast.xml` and
`<app>/<build>/<zip>`. Each build is also kept as Forgejo release
`macos-stable-<build>` in the calling repository for rollback. If that repository
has a `macos-stable` release (Okilum's feed up to build 5873), the appcast is
mirrored there too.

`prune` deletes old Forgejo beta prereleases. It runs only in its own scheduled
workflow, forgejo-prune.yml, with no link to any publication or promotion
workflow and no shared lock. The newest 30 `macos-stable-<build>` prereleases stay, as do the
feed head, the current Stable build and every build newer than it, every
non-prerelease and every other tag. R2 keeps every build; git tags are never
deleted. It is best effort within a 120-second budget (20 s per request).
`--dry-run` or OKILUM_FORGEJO_PRUNE_DRY_RUN=1 only lists the releases.

Environment: FORGEJO_TOKEN, GITHUB_REPOSITORY (owner/repo, set by Actions),
FORGEJO_URL (defaults to the LAN address the macOS runner already uses),
R2_ENDPOINT, R2_ACCESS_KEY_ID, R2_SECRET_ACCESS_KEY.
"""
import argparse
import datetime
import hashlib
import hmac
import json
import os
import pathlib
import re
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid
import xml.etree.ElementTree as ET

REPO = os.environ.get('GITHUB_REPOSITORY', 'BeFeast/okilum')
FEED_TAG = 'macos-stable'
BUCKET = 'befeast-updates'
PUBLIC = 'https://updates.befeast.com'
HERE = pathlib.Path(__file__).parent
KEEP_BETAS = 30
BUILD_TAG = re.compile(r'macos-stable-([0-9]+)')
PRUNE_DRY_RUN_ENV = 'OKILUM_FORGEJO_PRUNE_DRY_RUN'
PRUNE_BUDGET = 120
PRUNE_REQUEST_TIMEOUT = 20
sys.path.insert(0, str(HERE.parent / 'releases'))
import catalog
import release_notes


class Forgejo:
    def __init__(self):
        self.base = os.environ.get('FORGEJO_URL', 'https://git.oklabs.uk').rstrip('/')
        self.token = os.environ['FORGEJO_TOKEN']

    def call(self, method, path, body=None, content_type='application/json', raw=False, *, timeout=300):
        url = path if path.startswith('http') else f'{self.base}/api/v1/repos/{REPO}{path}'
        data = json.dumps(body).encode() if content_type == 'application/json' and body is not None else body
        request = urllib.request.Request(url, data=data, method=method, headers={
            'Authorization': f'token {self.token}', 'Content-Type': content_type})
        try:
            with urllib.request.urlopen(request, timeout=timeout) as response:
                payload = response.read()
        except urllib.error.HTTPError as error:
            sys.exit(f'{method} {url}: {error.code} {error.read()[:500]!r}')
        return payload if raw else (json.loads(payload) if payload else None)

    def release(self, tag):
        request = urllib.request.Request(f'{self.base}/api/v1/repos/{REPO}/releases/tags/{tag}',
                                         headers={'Authorization': f'token {self.token}'})
        try:
            with urllib.request.urlopen(request, timeout=60) as response:
                return json.loads(response.read())
        except urllib.error.HTTPError as error:
            if error.code == 404:
                return None
            raise

    def upload(self, release, name, data):
        boundary = uuid.uuid4().hex
        body = (f'--{boundary}\r\nContent-Disposition: form-data; name="attachment"; '
                f'filename="{name}"\r\nContent-Type: application/octet-stream\r\n\r\n').encode()
        body += data + f'\r\n--{boundary}--\r\n'.encode()
        return self.call('POST', f'/releases/{release["id"]}/assets?name={name}', body,
                         f'multipart/form-data; boundary={boundary}')

    def download(self, tag, name):
        return self.call('GET', f'{self.base}/{REPO}/releases/download/{tag}/{name}', raw=True)


class R2:
    """Minimal S3 (SigV4) client for one R2 bucket; stdlib only."""

    def __init__(self):
        self.endpoint = os.environ['R2_ENDPOINT'].rstrip('/')
        self.key = os.environ['R2_ACCESS_KEY_ID']
        self.secret = os.environ['R2_SECRET_ACCESS_KEY']

    def call(self, method, key, data=b'', content_type=None, cache=None, *, create_only=False, timeout=300):
        url = f'{self.endpoint}/{BUCKET}/{urllib.parse.quote(key)}'
        host = urllib.parse.urlparse(url).netloc
        now = datetime.datetime.now(datetime.timezone.utc)
        stamp, day = now.strftime('%Y%m%dT%H%M%SZ'), now.strftime('%Y%m%d')
        headers = {'host': host, 'x-amz-content-sha256': hashlib.sha256(data).hexdigest(),
                   'x-amz-date': stamp}
        if content_type:
            headers['content-type'] = content_type
        if cache:
            headers['cache-control'] = cache
        if create_only:
            headers['if-none-match'] = '*'
        names = ';'.join(sorted(headers))
        canonical = '\n'.join([method, urllib.parse.urlparse(url).path, '',
                               *(f'{k}:{headers[k]}' for k in sorted(headers)), '', names,
                               headers['x-amz-content-sha256']])
        scope = f'{day}/auto/s3/aws4_request'
        to_sign = '\n'.join(['AWS4-HMAC-SHA256', stamp, scope,
                             hashlib.sha256(canonical.encode()).hexdigest()])
        signing = f'AWS4{self.secret}'.encode()
        for part in (day, 'auto', 's3', 'aws4_request'):
            signing = hmac.new(signing, part.encode(), hashlib.sha256).digest()
        signature = hmac.new(signing, to_sign.encode(), hashlib.sha256).hexdigest()
        headers['authorization'] = (f'AWS4-HMAC-SHA256 Credential={self.key}/{scope}, '
                                    f'SignedHeaders={names}, Signature={signature}')
        del headers['host']
        request = urllib.request.Request(url, data=data or None, method=method, headers=headers)
        try:
            with urllib.request.urlopen(request, timeout=timeout) as response:
                return response.read()
        except urllib.error.HTTPError as error:
            if method == 'GET' and error.code == 404:
                return None
            if create_only and error.code == 412:
                return None
            sys.exit(f'R2 {method} {key}: {error.code} {error.read()[:500]!r}')

    def put(self, key, data, content_type, cache=None):
        self.call('PUT', key, data, content_type, cache)


def update_appcast(app, r2, forgejo, appcast_args):
    current = r2.call('GET', f'{app}/appcast.xml')
    with tempfile.TemporaryDirectory() as tmp:
        old, new = pathlib.Path(tmp, 'old.xml'), pathlib.Path(tmp, 'appcast.xml')
        prefix = []
        if current is not None:
            old.write_bytes(current)
            prefix = ['--appcast', str(old)]
        subprocess.run([sys.executable, HERE / 'appcast.py', *prefix, '--output', new, *appcast_args],
                       check=True)
        data = new.read_bytes()
    # Clients re-check every hour; keep edge caches from serving a stale feed.
    r2.put(f'{app}/appcast.xml', data, 'application/xml', 'no-cache')
    mirror_feed(forgejo, data)
    print(data.decode())


def mirror_feed(forgejo, data, *, only_if_changed=False):
    """Mirror to the old feed, so builds that still point there move to this one."""
    feed = forgejo.release(FEED_TAG)
    if feed is None:
        return
    current = [asset for asset in feed['assets'] if asset['name'] == 'appcast.xml']
    if only_if_changed and len(current) == 1 and forgejo.download(FEED_TAG, 'appcast.xml') == data:
        return
    # Forgejo cannot replace an asset in place; the old feed is briefly absent.
    for asset in current:
        forgejo.call('DELETE', f'/releases/{feed["id"]}/assets/{asset["id"]}')
    forgejo.upload(feed, 'appcast.xml', data)


# A retried publication of the same build (#1559) resumes where an earlier
# attempt stopped instead of failing on its own release tag: a crash between
# the release POST and the appcast write must not leave the beta stuck. Only
# the exact build and source resume; every byte already published is verified
# and a newer feed head is never replaced.
def resumable_release(forgejo, tag, a):
    release = forgejo.release(tag)
    if release is None:
        return None
    if (release.get('tag_name') != tag or release.get('target_commitish') != a.source
            or f'build {a.build} from {a.source}.' not in (release.get('body') or '')):
        sys.exit(f'Release {tag} already exists')
    return release


def put_asset(forgejo, release, name, data):
    """Upload once; a resumed publication verifies the copy an earlier attempt left."""
    present = [asset for asset in release.get('assets') or [] if asset['name'] == name]
    if not present:
        forgejo.upload(release, name, data)
        return
    if len(present) != 1 or forgejo.download(release['tag_name'], name) != data:
        sys.exit(f'Release {release["tag_name"]} already has a different {name}')


def resume_appcast(app, r2, forgejo, a, url, length):
    """True when this exact build already is in the feed (then only the mirror is synced)."""
    current = r2.call('GET', f'{app}/appcast.xml')
    if current is None:
        return False
    sparkle, okilum = release_notes.SPARKLE, release_notes.OKILUM
    items = ET.fromstring(current).findall('./channel/item')
    newest = max((int(i.findtext(sparkle + 'version')) for i in items), default=0)
    if newest > a.build:
        sys.exit(f'Newer build {newest} already published; not resuming {a.build}')
    item = next((i for i in items if i.findtext(sparkle + 'version') == str(a.build)), None)
    if item is None:
        return False
    enclosure = item.find('enclosure')
    if (item.findtext(okilum + 'source') != a.source or enclosure is None
            or enclosure.get('url') != url or enclosure.get('length') != str(length)
            or enclosure.get(sparkle + 'edSignature') != a.signature):
        sys.exit(f'Build {a.build} is already in the appcast with different contents')
    mirror_feed(forgejo, current, only_if_changed=True)
    return True


def publish(a):
    forgejo, r2 = Forgejo(), R2()
    tag = f'macos-stable-{a.build}'
    archive = pathlib.Path(a.archive)
    release = resumable_release(forgejo, tag, a)
    resumed = release is not None
    if resumed:
        print(f'Resuming publication of existing release {tag}')
    else:
        body = (f'Signed and notarized macOS arm64 build {a.build} from {a.source}.\n'
                f'Channel at publication: {a.channel}.')
        if a.app == 'okilum':
            notes_path = os.environ.get('OKILUM_RELEASE_NOTES')
            notes = (json.loads(pathlib.Path(notes_path).read_text()) if notes_path else
                     release_notes.prepare(r2, forgejo, 'macos', a.build, a.source, a.channel))
            if (notes['build'], notes['source'], notes['platform'], notes['channel']) != (
                    a.build, a.source, 'macos', a.channel):
                raise ValueError('Release notes do not belong to this Forgejo release')
            body = release_notes.forgejo_body(notes, body)
        release = forgejo.call('POST', '/releases', {
            'tag_name': tag, 'target_commitish': a.source, 'name': f'Okilum {a.short_version} ({a.build})',
            'body': body,
            'draft': False, 'prerelease': a.channel != 'stable'})
    data = archive.read_bytes()
    put_asset(forgejo, release, archive.name, data)
    key = f'{a.app}/{a.build}/{archive.name}'
    r2.put(key, data, 'application/zip')
    if not (resumed and resume_appcast(a.app, r2, forgejo, a, f'{PUBLIC}/{key}', archive.stat().st_size)):
        update_appcast(a.app, r2, forgejo, ['add', '--build', str(a.build), '--short-version', a.short_version,
                                 '--channel', a.channel, '--url', f'{PUBLIC}/{key}',
                                 '--length', str(archive.stat().st_size), '--signature', a.signature,
                                 '--source', a.source, '--tree', a.tree])
    if a.app == 'okilum':
        # The zip stays first: it is the appcast enclosure that stable promotion checks.
        assets = [catalog.asset(key, 'Okilum-macos.zip', data)]
        dmg = pathlib.Path(a.dmg) if getattr(a, 'dmg', None) else None
        if dmg is not None:
            image = dmg.read_bytes()
            put_asset(forgejo, release, dmg.name, image)
            dmg_key = f'{a.app}/{a.build}/{dmg.name}'
            r2.put(dmg_key, image, 'application/x-apple-diskimage')
            assets.append(catalog.asset(dmg_key, dmg.name, image))
        catalog.record(r2, 'macos', a.build, a.source, assets)
        r2.put('okilum/macos/beta/latest.zip', data, 'application/zip', 'no-cache')
        if dmg is not None:
            r2.put('okilum/macos/beta/Okilum.dmg', image, 'application/x-apple-diskimage', 'no-cache')


def warn(message):
    print(f'warning: {message}', file=sys.stderr)


class Budget:
    """Wall-clock limit for pruning: every request gets at most what is left.

    urllib's timeout bounds only socket inactivity, so a slowly streamed body
    (or error body) could outlast it. Each request therefore runs in a daemon
    worker thread that is abandoned when its time is up; prune stops there.
    """

    def __init__(self, seconds, per_request):
        self.deadline = time.monotonic() + seconds
        self.per_request = per_request

    def timeout(self):
        left = self.deadline - time.monotonic()
        if left <= 0:
            raise TimeoutError('time budget used up; the next run continues')
        return min(self.per_request, left)

    def run(self, call, *args, **kwargs):
        timeout = self.timeout()
        outcome = {}

        def request():
            try:
                outcome['value'] = call(*args, timeout=timeout, **kwargs)
            except BaseException as error:  # sys.exit() in Forgejo.call/R2.call included
                outcome['error'] = error

        worker = threading.Thread(target=request, daemon=True)
        worker.start()
        worker.join(timeout)
        if worker.is_alive():
            raise TimeoutError(f'request still running after {timeout:.1f} s; the next run continues')
        if 'error' in outcome:
            raise outcome['error']
        return outcome['value']


def list_releases(forgejo, limit=50, budget=None):
    """Every release of the repository, page by page until an empty page."""
    budget = budget or Budget(PRUNE_BUDGET, PRUNE_REQUEST_TIMEOUT)
    releases = []
    for page in range(1, 10_000):
        batch = budget.run(forgejo.call, 'GET', f'/releases?page={page}&limit={limit}')
        if not batch:
            return releases
        releases.extend(batch)
    raise RuntimeError('Forgejo release pagination did not end')


def newest_build(appcast, channel=None):
    """The newest build in the appcast (on `channel` when given), or None."""
    sparkle = release_notes.SPARKLE
    builds = [int(item.findtext(sparkle + 'version'))
              for item in ET.fromstring(appcast).findall('./channel/item')
              if channel is None or item.findtext(sparkle + 'channel') == channel]
    return max(builds, default=None)


def newest_stable(appcast):
    return newest_build(appcast, 'stable')


def plan_prune(releases, current, stable, keep=KEEP_BETAS):
    """Split published `macos-stable-<build>` prereleases into (delete, kept builds).

    Anything else (the `macos-stable` feed, promoted releases, drafts, other
    tags) is never a candidate. Among the prereleases the newest `keep` by
    numeric build stay, plus the feed head (`current`) and every build at or
    above the current Stable: promotion may still fall back to any of them.
    """
    betas = []
    seen = set()
    for release in releases:
        # Pages can shift while a publication runs, so the same release may be
        # listed twice; count and delete each release once.
        if release.get('id') in seen:
            continue
        seen.add(release.get('id'))
        match = BUILD_TAG.fullmatch(release.get('tag_name') or '')
        if match and release.get('prerelease') is True and not release.get('draft'):
            betas.append((int(match.group(1)), release))
    builds = sorted({build for build, _ in betas}, reverse=True)
    kept = set(builds[:keep])
    kept |= {build for build in builds if build == current or build >= stable}
    return [release for build, release in betas if build not in kept], kept


def prune_releases(forgejo, r2, app, *, dry_run=False, keep=KEEP_BETAS,
                   budget=PRUNE_BUDGET, request_timeout=PRUNE_REQUEST_TIMEOUT):
    """Delete old Forgejo beta prereleases; never raises, never touches git tags.

    Stops with a warning at the first error or when `budget` seconds are used;
    the next run continues. Returns the releases that were (or, in a dry run,
    would be) deleted.
    """
    deleted = []
    try:
        clock = Budget(budget, request_timeout)
        appcast = clock.run(r2.call, 'GET', f'{app}/appcast.xml')
        stable = newest_stable(appcast) if appcast is not None else None
        if stable is None:
            warn('no Stable build in the appcast; Forgejo releases are not pruned')
            return deleted
        current = newest_build(appcast)
        doomed, kept = plan_prune(list_releases(forgejo, budget=clock), current, stable, keep)
        if len(kept) > keep:
            warn(f'keeping {len(kept)} Forgejo beta prereleases (more than {keep}): '
                 f'build {current} and builds from Stable {stable} up are never pruned')
        for release in doomed:
            if dry_run:
                print(f'Would delete Forgejo release {release["tag_name"]} (id {release["id"]})')
                deleted.append(release)
                continue
            # The release DELETE keeps the git tag (Forgejo delTag=false); the tag API is never called.
            clock.run(forgejo.call, 'DELETE', f'/releases/{release["id"]}')
            print(f'Deleted Forgejo release {release["tag_name"]} (id {release["id"]})')
            deleted.append(release)
    except (Exception, SystemExit) as error:
        warn(f'pruning Forgejo releases stopped after {len(deleted)} deletions: {error}')
    return deleted


def prune(a):
    dry_run = getattr(a, 'dry_run', False) or os.environ.get(PRUNE_DRY_RUN_ENV) == '1'
    try:
        forgejo, r2 = Forgejo(), R2()
    except KeyError as missing:
        warn(f'pruning Forgejo releases skipped: {missing} is not set')
        return
    prune_releases(forgejo, r2, a.app, dry_run=dry_run)


def update_forgejo_notes(forgejo, build, notes, *, promoted=False):
    """Update only an existing release; never create or re-upload on promotion."""
    release = forgejo.release(f'macos-stable-{build}')
    if release is None:
        # Old beta prereleases are pruned after each publication; the build
        # itself is in R2, so promotion goes on without the Forgejo notes.
        warn(f'Forgejo release macos-stable-{build} is absent (pruned or never created); '
             'Stable promotion continues without Forgejo notes')
        return
    changes = {'prerelease': False} if promoted else {}
    if notes is not None:
        if notes['build'] != build or notes['platform'] != 'macos' or notes['channel'] != 'stable':
            raise ValueError('Stable notes do not belong to this Forgejo release')
        changes['body'] = release_notes.forgejo_body(notes, release.get('body') or '')
    if changes:
        forgejo.call('PATCH', f'/releases/{release["id"]}', changes)


def promote(a):
    forgejo = Forgejo()
    arguments = ['promote', '--build', str(a.build)]
    if getattr(a, 'release_notes', None) is not None:
        arguments += ['--notes-json', json.dumps(a.release_notes)]
    update_appcast(a.app, R2(), forgejo, arguments)
    update_forgejo_notes(forgejo, a.build, getattr(a, 'release_notes', None), promoted=True)


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('--app', required=True, help='feed folder, e.g. okilum')
    sub = p.add_subparsers(dest='command', required=True)
    a = sub.add_parser('publish')
    a.add_argument('archive')
    a.add_argument('--dmg', help='first-install DMG built from the same app (#993)')
    for name in ('--short-version', '--source', '--tree', '--signature'):
        a.add_argument(name, required=True)
    a.add_argument('--build', type=int, required=True)
    a.add_argument('--channel', choices=('beta', 'stable'), required=True)
    a = sub.add_parser('promote')
    a.add_argument('--build', type=int, required=True)
    a = sub.add_parser('prune', help='delete old Forgejo beta prereleases (best effort, never fails)')
    a.add_argument('--dry-run', action='store_true',
                   help=f'only list what would be deleted (or {PRUNE_DRY_RUN_ENV}=1)')
    args = p.parse_args()
    {'publish': publish, 'promote': promote, 'prune': prune}[args.command](args)


if __name__ == '__main__':
    main()
