#!/usr/bin/env python3
"""Which published betas are ready for Stable, and which still need certification.

Stable takes a platform's published beta only with a successful
`fast / shell-full (workflow_dispatch)` on its exact source. That run takes about
25 minutes, so it belongs in the night: `--certify` (the scheduled
stable-night-certification.yml) dispatches fast.yml for the sources that need it.
Without it the command only reads public data and needs no token:

    python3 scripts/releases/stable_candidates.py [--json]

It never promotes, signs or publishes anything. Certification itself, its
commands and its verdict are fast.yml's, unchanged.
"""
import argparse
import json
import sys

import hourly_beta
import release_notes

PLATFORMS = ('linux-appimage', 'macos', 'windows')
WORKFLOW = 'fast.yml'
CONTEXT = hourly_beta.CERTIFICATION_JOBS['shell-full']
CHECK = hourly_beta.CERTIFICATION_JOBS['check']
# How many published betas to look back through for a green one, newest first.
DEPTH = 10
UNFINISHED = ('waiting', 'running', 'blocked')


def betas(store, platform, depth=DEPTH):
    """Published betas newer than Stable, newest first, along the recorded notes chain."""
    head = release_notes.predecessor(store, platform, 'beta')
    stable = release_notes.predecessor(store, platform, 'stable')
    floor = stable['build'] if stable else 0
    found, sources = [], set()
    while head and head['build'] > floor and len(found) < depth:
        # A re-signed Windows build replaces the notes of its own source, so the
        # chain could turn back: builds must decrease and sources must not repeat.
        if head['source'] in sources or (found and head['build'] >= found[-1]['build']):
            break
        found.append({'build': head['build'], 'source': head['source']})
        sources.add(head['source'])
        raw = store.call('GET', release_notes.key(head['source'], platform, 'beta'))
        notes = json.loads(raw) if raw else {}
        if not notes.get('previous_source') or not notes.get('previous_build'):
            break
        head = {'build': notes['previous_build'], 'source': notes['previous_source']}
    return found, stable


def unfinished_certifications(api):
    """Sources whose certification is queued or running now."""
    query = ''.join('&status=' + status for status in UNFINISHED)
    data = api(f'/actions/runs?workflow_id={WORKFLOW}{query}&limit=50&page=1')
    if data['total_count'] != len(data['workflow_runs']):
        raise ValueError('Incomplete certification run inventory')
    sources = set()
    for run in data['workflow_runs']:
        payload = run.get('event_payload') or {}
        payload = json.loads(payload) if isinstance(payload, str) else payload
        source = (payload.get('inputs') or {}).get('certification_source')
        if run['trigger_event'] == 'workflow_dispatch' and source:
            sources.add(source)
    return sources


def certification(api, source, unfinished):
    """success, failure, running or missing; only an exact success counts as green."""
    if source in unfinished:
        return 'running'
    data = api(f'/commits/{source}/status?limit=100')
    if data.get('sha', source) != source:
        raise ValueError('Certification status belongs to another commit')
    states = {}
    for status in data.get('statuses') or []:
        states.setdefault(status['context'], []).append(status['status'])
    shell, check = states.get(CONTEXT), states.get(CHECK)
    if shell and all(state == 'success' for state in shell):
        return 'success'
    # A red check skips shell-full; either one is a finished, not green, result.
    if shell or (check and any(state != 'success' for state in check)):
        return 'failure'
    return 'missing'


def survey(store, api, depth=DEPTH):
    """Per platform: betas from the newest down to the first that is not red."""
    unfinished, known, result = unfinished_certifications(api), {}, {}
    for platform in PLATFORMS:
        found, stable = betas(store, platform, depth)
        rows = []
        for beta in found:
            source = beta['source']
            if source not in known:
                known[source] = certification(api, source, unfinished)
            rows.append(dict(beta, certification=known[source]))
            if known[source] != 'failure':
                break
        # The newest beta that is not red decides: promote it, wait for it or certify it.
        chosen = rows[-1] if rows and rows[-1]['certification'] != 'failure' else None
        result[platform] = {'stable': stable, 'betas': rows, 'candidate': chosen}
    return result


def to_certify(result):
    """Each source that no finished or running certification covers, once."""
    sources = []
    for row in result.values():
        candidate = row['candidate']
        if candidate and candidate['certification'] == 'missing' and candidate['source'] not in sources:
            sources.append(candidate['source'])
    return sources


def report(result):
    lines = []
    for platform, row in result.items():
        stable = row['stable']
        lines.append(f"{platform}: Stable {stable['build'] if stable else 'none'}")
        if not row['betas']:
            lines.append('  no newer beta')
        for beta in row['betas']:
            mark = '->' if beta is row['candidate'] else '  '
            lines.append(f"  {mark} {beta['build']} {beta['source']} shell-full {beta['certification']}")
        if row['betas'] and row['candidate'] is None:
            lines.append('  no candidate: every beta checked is red')
    return '\n'.join(lines)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--json', action='store_true', help='print the survey as JSON')
    parser.add_argument('--certify', action='store_true',
                        help='dispatch the missing certifications (needs FORGEJO_TOKEN)')
    args = parser.parse_args(argv)
    api = hourly_beta.api
    result = survey(hourly_beta.PublicFeeds(), api)
    print(json.dumps(result, indent=2) if args.json else report(result))
    if args.certify:
        sources = to_certify(result)
        for source in sources:
            api(f'/actions/workflows/{WORKFLOW}/dispatches', 'POST',
                {'ref': 'main', 'inputs': {'certification_source': source}})
            print(f'Dispatched certification of {source}', file=sys.stderr)
        if not sources:
            print('Nothing to certify', file=sys.stderr)


if __name__ == '__main__':
    main()
