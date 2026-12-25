#!/usr/bin/env python3
"""Is the way from a signing code to Windows Stable free right now? Read-only.

    python3 scripts/releases/release_lane.py [--wait MINUTES] [--json]

A SimplySign code is spent at once, but the signed build then passes two shared
places. An active windows-diagnostic run stops okilum-sign-code before it reads
the code, and every Mac, Windows and Stable publication takes the
`okilum-macos-release` lock in order of arrival. On 24.12 the publication of a
re-signed build (run 44407) stood 19 minutes in that queue. Run this before
asking for a code.

Exit status: 0 free, 1 busy; a run whose record is unclear counts as busy. It
needs no token, starts nothing and cancels nothing. It does not replace
okilum-sign-code's own guard.
"""
import argparse
import json
import sys
import time

import dispatch_inputs
import hourly_beta
import publication

ACTIVE = ('waiting', 'running', 'blocked')
POLL_SECONDS = 30
STABLE, PUBLISH = 'releases.yml', 'release-publish.yml'
SIGNING = hourly_beta.WORKFLOWS['windows']
MAC = hourly_beta.WORKFLOWS['macos']
# Producers before what they dispatch: a build that ends between two reads has
# already dispatched its publication, and a publication its promotion.
WORKFLOWS = (SIGNING, MAC, PUBLISH, STABLE)
UNKNOWN = 'unknown record, treated as busy'


def active(api, workflow):
    query = ''.join('&status=' + status for status in ACTIVE)
    data = api(f'/actions/runs?workflow_id={workflow}{query}&limit=50&page=1')
    if data['total_count'] != len(data['workflow_runs']):
        raise ValueError(f'Incomplete {workflow} run inventory')
    return data['workflow_runs']


def recorded_inputs(run):
    """The run's explicit inputs mapping, or None when the record does not show one."""
    payload = run.get('event_payload')
    if isinstance(payload, str):
        try:
            payload = json.loads(payload)
        except ValueError:
            return None
    inputs = payload.get('inputs') if isinstance(payload, dict) else None
    return inputs if isinstance(inputs, dict) and run.get('trigger_event') == 'workflow_dispatch' else None


def reason(workflow, run):
    """Why an active run is in the way; None only when its record proves that it is not."""
    if run.get('workflow_id') != workflow or run.get('status') not in ACTIVE:
        return UNKNOWN
    if workflow == SIGNING:
        return 'stops okilum-sign-code'
    if workflow == MAC:
        return 'will publish under the lock'
    inputs = recorded_inputs(run)
    if inputs is None or not dispatch_inputs.as_declared(workflow, inputs):
        return UNKNOWN
    if workflow == PUBLISH:
        platform = inputs.get('platform')
        if platform not in publication.PUBLISH_PLATFORMS:
            return UNKNOWN
        shared = publication.publication_group(platform) == publication.SHARED_PUBLICATION_GROUP
    else:
        # releases.yml: a rolling Beta mirror has neither a build nor any flag set.
        build = inputs.get('build', '')
        flags = {name: value for name, value in inputs.items() if name not in ('build', 'source')}
        if not isinstance(build, str) or not set(flags.values()) <= {'true', 'false'}:
            return UNKNOWN
        shared = build != '' or flags.pop('sync_stable') == 'true'
        if not shared and 'true' in flags.values():
            return UNKNOWN  # every other flag selects a promotion and needs a build
    return 'publication lock' if shared else None


def blockers(api):
    """Active runs that a signed build would meet, oldest first."""
    found = []
    for workflow in WORKFLOWS:
        for run in active(api, workflow):
            why = reason(workflow, run)
            if why:
                found.append({'run': run.get('index_in_repo', 0), 'workflow': workflow,
                              'status': run.get('status'), 'reason': why, 'url': run.get('html_url')})
    return sorted(found, key=lambda item: item['run'])


def check(api):
    """Free only when two passes find nothing: a source-only releases.yml request can
    dispatch a Windows build after its list was read and end before its own is."""
    return blockers(api) or blockers(api)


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
        found = check(hourly_beta.api)
        if not found or clock() + POLL_SECONDS > deadline:
            break
        print(f'{len(found)} active, waiting', file=sys.stderr, flush=True)
        sleep(POLL_SECONDS)
    print(json.dumps(found, indent=2) if args.json else report(found))
    return 1 if found else 0


if __name__ == '__main__':
    raise SystemExit(main())
