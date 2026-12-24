#!/usr/bin/env python3
"""Is the way from a signing code to Windows Stable free right now? Read-only.

    python3 scripts/releases/release_lane.py [--wait MINUTES] [--json]

A SimplySign code is spent at once, but the signed build then passes two shared
places. An active windows-diagnostic run stops okilum-sign-code before it reads
the code, and every Mac, Windows and Stable publication takes the
`okilum-macos-release` lock in order of arrival. On 24.12 the publication of a
re-signed build (run 44407) stood 19 minutes in that queue. Run this before
asking for a code.

Exit status: 0 free, 1 busy. It needs no token, starts nothing and cancels
nothing. It does not replace okilum-sign-code's own guard.
"""
import argparse
import json
import sys
import time

import hourly_beta
import publication

ACTIVE = ('waiting', 'running', 'blocked')
POLL_SECONDS = 30
STABLE, PUBLISH = 'releases.yml', 'release-publish.yml'
SIGNING = hourly_beta.WORKFLOWS['windows']
MAC = hourly_beta.WORKFLOWS['macos']


def active(api, workflow):
    query = ''.join('&status=' + status for status in ACTIVE)
    data = api(f'/actions/runs?workflow_id={workflow}{query}&limit=50&page=1')
    if data['total_count'] != len(data['workflow_runs']):
        raise ValueError(f'Incomplete {workflow} run inventory')
    return data['workflow_runs']


def holds_lock(workflow, inputs):
    """Whether a run belongs to the lock Stable promotion uses (releases.yml, release-publish.yml)."""
    if workflow == STABLE:
        return bool(inputs.get('build')) or str(inputs.get('sync_stable', '')).lower() == 'true'
    return publication.publication_group(inputs['platform']) == publication.SHARED_PUBLICATION_GROUP


def blockers(api):
    """Active runs that a signed build would meet, oldest first."""
    found = []
    for workflow in (SIGNING, STABLE, PUBLISH, MAC):
        for run in active(api, workflow):
            if workflow in (STABLE, PUBLISH) and not holds_lock(workflow, publication.preview_inputs(run) or {}):
                continue
            reason = ('stops okilum-sign-code' if workflow == SIGNING
                      else 'will publish under the lock' if workflow == MAC else 'publication lock')
            found.append({'run': run['index_in_repo'], 'workflow': workflow, 'status': run['status'],
                          'created': run['created'], 'reason': reason, 'url': run['html_url']})
    return sorted(found, key=lambda item: item['run'])


def report(found):
    if not found:
        return 'Free: no Windows build, Mac build or publication is active.'
    return '\n'.join([f'Busy: {len(found)} active run(s) ahead of a signed build'] + [
        f"  {item['run']} {item['workflow']} {item['status']}: {item['reason']} {item['url']}"
        for item in found])


def main(argv=None, clock=time.monotonic, sleep=time.sleep):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--wait', type=float, default=0, metavar='MINUTES',
                        help='keep checking until the lane is free, at most this long')
    parser.add_argument('--json', action='store_true')
    args = parser.parse_args(argv)
    deadline = clock() + args.wait * 60
    while True:
        found = blockers(hourly_beta.api)
        if not found or clock() + POLL_SECONDS > deadline:
            break
        print(f'{len(found)} active, waiting', file=sys.stderr, flush=True)
        sleep(POLL_SECONDS)
    print(json.dumps(found, indent=2) if args.json else report(found))
    return 1 if found else 0


if __name__ == '__main__':
    raise SystemExit(main())
