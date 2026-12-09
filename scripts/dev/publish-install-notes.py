#!/usr/bin/env python3
"""Publish notes for a confirmed local install from the release host."""
import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import sys

SCRIPTS = Path(__file__).resolve().parents[1]
sys.path[:0] = [str(SCRIPTS / 'updater'), str(SCRIPTS / 'releases')]
from release import R2
import release_notes

MERGED_PR = re.compile(r"Merge pull request '(.*)' \(#([1-9][0-9]*)\) from .+")
SQUASHED_PR = re.compile(r"(.*) \(#([1-9][0-9]*)\)")
SHA = re.compile('[0-9a-f]{40}')


def store_for_install():
    for name in ('R2_ENDPOINT', 'R2_ACCESS_KEY_ID', 'R2_SECRET_ACCESS_KEY'):
        if not os.environ.get(name):
            value = subprocess.run(['secret', 'get', 'services', '/okilum', name],
                                   capture_output=True, text=True, timeout=8, check=True).stdout.strip()
            if not value or value == 'null':
                raise ValueError('Missing release-store configuration')
            os.environ[name] = value
    return R2()


def items(source, previous):
    revision = f"{previous['source']}..{source}" if previous else source
    args = ['log', '--first-parent', '--format=%s', '-n', '100' if previous else '1']
    subjects = release_notes.git(*args, revision, '--')
    result = []
    for subject in subjects.splitlines():
        if subject.startswith(('Revert "', 'Reapply "')):
            continue
        match = MERGED_PR.fullmatch(subject) or SQUASHED_PR.fullmatch(subject)
        if match:
            item = release_notes.pr_item({'title': match[1], 'number': int(match[2])},
                                         include_hidden=True)
            if item['text']:
                result.append(item)
    return result


def publish(store, platform, build, source, previous=None):
    channel = 'beta'
    canonical = release_notes.key(source, platform, channel)
    exact = f'{canonical.removesuffix("notes.json")}builds/{build}/notes.json'

    def matches(raw):
        if raw is None:
            return False
        notes = json.loads(raw)
        return (notes['build'], notes['source'], notes['platform'], notes['channel']) == (
            build, source, platform, channel
        )

    # Hosted notes and manual backfills carry authored summaries. Reuse them
    # verbatim when they already describe this exact build.
    pinned = store.call('GET', exact)
    if not matches(pinned):
        published = store.call('GET', canonical)
        if matches(published):
            pinned = published
        else:
            if previous is None:
                previous = release_notes.predecessor(store, platform, channel)
            if previous and (previous['source'] == source or previous['build'] > build):
                previous = None
            notes = {
                'platform': platform, 'channel': channel, 'build': build, 'source': source,
                'previous_build': previous['build'] if previous else None,
                'previous_source': previous['source'] if previous else None,
                'items': items(source, previous),
            }
            pinned = json.dumps(notes, sort_keys=True).encode()
        # A retry keeps the first published range. The hosted publisher may
        # later move the canonical key to a different build of the same source.
        if store.call('PUT', exact, pinned, 'application/json', 'no-cache', create_only=True) is None:
            pinned = store.call('GET', exact)
            if not matches(pinned):
                raise ValueError('Conflicting build-specific release notes')
    store.call('PUT', canonical, pinned, 'application/json', 'no-cache', create_only=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('platform', choices=('macos', 'linux-appimage'))
    parser.add_argument('--build', type=int, required=True)
    parser.add_argument('--source', required=True)
    parser.add_argument('--previous-build', type=int)
    parser.add_argument('--previous-source')
    args = parser.parse_args()
    if args.build <= 0 or not SHA.fullmatch(args.source):
        parser.error('expected a positive build number and full source SHA')
    previous = None
    if args.previous_build is not None or args.previous_source is not None:
        if (not args.previous_build or args.previous_build < 0
                or not SHA.fullmatch(args.previous_source or '')):
            parser.error('previous build and full source must be supplied together')
        previous = {'build': args.previous_build, 'source': args.previous_source}
    try:
        publish(store_for_install(), args.platform, args.build, args.source, previous)
    except (SystemExit, OSError, ValueError, KeyError, subprocess.SubprocessError) as error:
        raise SystemExit(f'Could not publish install notes ({type(error).__name__})') from None
    print(f'Published {args.platform} beta notes for build {args.build}, source {args.source}')


if __name__ == '__main__':
    main()
