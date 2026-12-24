#!/usr/bin/env python3
"""Published betas newer than Stable, and the certification of their sources.

Stable takes a platform's published beta only with a successful
`fast / shell-full (workflow_dispatch)` on its exact source. That run takes about
25 minutes, so it belongs in the night: `--certify` (the scheduled
stable-night-certification.yml) dispatches fast.yml once for each platform's
current beta. Without it the command only reads public data, without a token:

    python3 scripts/releases/stable_candidates.py [--json]

A source is dispatched only when the run history has no certification of it at
all, whatever the result was. After a red or unclear one a person decides.
The command never promotes, signs or publishes anything, and Stable keeps its own
check of the commit status.
"""
import argparse
import json
import sys
import time

import dispatch_inputs
import hourly_beta
import release_notes

PLATFORMS = ('linux-appimage', 'macos', 'windows')
WORKFLOW = 'fast.yml'
# How many published betas the list looks back through for a certified one.
DEPTH = 10
# A complete history or an error: 172 dispatches on 24.12, two or three a day.
PAGE, MAX_PAGES = 50, 60
ACTIVE = ('waiting', 'running', 'blocked')
# The certification validator walks the same history and is stopped after 90 s.
HISTORY_SECONDS = 60


def betas(store, platform):
    """Published betas newer than Stable, newest first, along the recorded notes chain."""
    head = release_notes.predecessor(store, platform, 'beta')
    stable = release_notes.predecessor(store, platform, 'stable')
    found = []
    while head and head['build'] > (stable['build'] if stable else 0) and len(found) < DEPTH:
        # A re-signed Windows build replaces the notes of its own source, so the
        # chain could turn back: builds must decrease and sources must not repeat.
        if found and (head['build'] >= found[-1]['build'] or head['source'] in [b['source'] for b in found]):
            break
        found.append(head)
        raw = store.call('GET', release_notes.key(head['source'], platform, 'beta'))
        notes = json.loads(raw) if raw else {}
        if not notes.get('previous_source') or not notes.get('previous_build'):
            break
        head = {'build': notes['previous_build'], 'source': notes['previous_source']}
    return found, stable


def certifications(api):
    """Latest certification run per source, from the complete dispatch history of fast.yml.

    Any gap or unreadable record is an error: "never certified" must be proven.
    """
    runs, total = {}, None
    for page in range(1, MAX_PAGES + 1):
        data = api(f'/actions/runs?workflow_id={WORKFLOW}&event=workflow_dispatch&limit={PAGE}&page={page}')
        if total not in (None, data['total_count']):
            raise ValueError('Certification history changed while it was read')
        total = data['total_count']
        runs.update((run['id'], run) for run in data['workflow_runs'])
        if len(runs) >= total or not data['workflow_runs']:
            break
    if len(runs) != total:
        raise ValueError('Incomplete certification history')
    latest = {}
    for number in sorted(runs):
        run = runs[number]
        if run['workflow_id'] != WORKFLOW or run['trigger_event'] != 'workflow_dispatch':
            raise ValueError(f'Run {number} is not a fast.yml dispatch')
        payload = run['event_payload']
        inputs = (json.loads(payload) if isinstance(payload, str) else payload)['inputs']
        if not isinstance(inputs, dict) or not dispatch_inputs.as_declared(WORKFLOW, inputs):
            raise ValueError(f'Run {number} does not show the inputs {WORKFLOW} declares')
        source = inputs.get('certification_source')
        if source:
            latest[source] = run
    return latest


def verdict(api, run):
    """success, failure, running or unknown for one run; missing without a run."""
    if run is None:
        return 'missing'
    if run['status'] in ACTIVE:
        return 'running'
    jobs = {}
    for job in api(f"/actions/runs/{run['id']}/jobs"):
        if job.get('run_id') == run['id']:
            jobs.setdefault(job.get('name'), []).append(job.get('status'))
    results = [jobs.get(name) for name in hourly_beta.CERTIFICATION_JOBS]
    if ['failure'] in results:
        return 'failure'
    # The run also succeeded: its status jobs reported to the commit Stable reads.
    if results == [['success'], ['success']] and run['status'] == 'success' and run['prettyref'] == 'main':
        return 'success'
    return 'unknown'


def survey(store, api):
    """Per platform: Stable and its newer betas, down to the first certified one."""
    latest, known, result = certifications(api), {}, {}
    for platform in PLATFORMS:
        found, stable = betas(store, platform)
        rows = []
        for beta in found:
            source, run = beta['source'], latest.get(beta['source'])
            if source not in known:
                known[source] = verdict(api, run)
            rows.append(dict(beta, certification=known[source], run=run and run['html_url']))
            if known[source] == 'success':
                break
        result[platform] = {'stable': stable, 'betas': rows}
    return result


def on_main(sources, api, clock=time.monotonic):
    """Those of `sources` in main's first-parent history, as far as the validator could reach."""
    wanted, found, deadline = set(sources), set(), clock() + HISTORY_SECONDS
    if wanted:
        try:
            for commit in hourly_beta.main_history(api('/branches/main')['commit']['id']):
                found |= wanted & {commit}
                if found == wanted or clock() > deadline:
                    break
        except ValueError as error:  # the end of the bounded history
            print(f'Main history: {error}', file=sys.stderr)
    return found


def certify(result, api):
    """Dispatch the first certification of each platform's current beta."""
    heads = dict.fromkeys(row['betas'][0]['source'] for row in result.values()
                          if row['betas'] and row['betas'][0]['certification'] == 'missing')
    eligible = on_main(heads, api)
    for source in heads:
        if source not in eligible:
            print(f'Skipped {source}: not found in the bounded main history', file=sys.stderr)
            continue
        api(f'/actions/workflows/{WORKFLOW}/dispatches', 'POST',
            {'ref': 'main', 'inputs': {'certification_source': source}})
        print(f'Dispatched certification of {source}', file=sys.stderr)
    if not heads:
        print('Nothing to certify', file=sys.stderr)


def report(result):
    lines = []
    for platform, row in result.items():
        lines.append(f"{platform}: Stable {row['stable']['build'] if row['stable'] else 'none'}")
        lines += [f"  {beta['build']} {beta['source']} {beta['certification']} {beta['run'] or ''}".rstrip()
                  for beta in row['betas']] or ['  no newer beta']
    return '\n'.join(lines)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--json', action='store_true', help='print the survey as JSON')
    parser.add_argument('--certify', action='store_true',
                        help="dispatch the first certification of each platform's current beta (needs FORGEJO_TOKEN)")
    args = parser.parse_args(argv)
    result = survey(hourly_beta.PublicFeeds(), hourly_beta.api)
    print(json.dumps(result, indent=2) if args.json else report(result))
    if args.certify:
        certify(result, hourly_beta.api)


if __name__ == '__main__':
    main()
