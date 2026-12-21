#!/usr/bin/env python3
"""Bridge a trusted Forgejo PR head to GitHub's unsigned native gate.

No Forgejo credentials reach GitHub. The caller's final `macos` job reports the
result using Forgejo's normal job status, without using the corporate M4.
"""
import argparse
import http.client
import hashlib
import importlib.util
import random
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid

REPOSITORY = "BeFeast/okilum"
WORKFLOW = ".github/workflows/forgejo-macos.yml"
BUILD_STEP = "Compile Reader and run quick native regressions"


class Unavailable(Exception):
    """The remote service could not provide a native result."""


spec = importlib.util.spec_from_file_location('github_bridge_auth', Path(__file__).with_name('github_auth.py'))
auth = importlib.util.module_from_spec(spec)
spec.loader.exec_module(auth)


_evidence_spec = importlib.util.spec_from_file_location('gate_log_evidence', Path(__file__).with_name('gate_log_evidence.py'))
gate_log_evidence = importlib.util.module_from_spec(_evidence_spec)
_evidence_spec.loader.exec_module(gate_log_evidence)


class RateLimitExhausted(Unavailable):
    pass


def poll_delay():
    return random.uniform(30, 60)


class GitHub:
    def __init__(self, token=None):
        self.quota_exhausted = False
        # Seconds per API request; the post-job cancellation hook lowers it (#844).
        self.timeout = 30
        try:
            self.credentials = auth.Credentials(fallback=token) if token is None or isinstance(token, str) else token
        except auth.CredentialError as error:
            raise Unavailable(str(error)) from None

    @property
    def token(self):
        try:
            return self.credentials.token
        except auth.RateLimitError as error:
            self.quota_exhausted = True
            raise RateLimitExhausted(str(error)) from None
        except auth.CredentialError as error:
            raise Unavailable(str(error)) from None

    def log_quota(self):
        try:
            self.credentials.log_quota()
        except auth.RateLimitError as error:
            self.quota_exhausted = True
            raise RateLimitExhausted(str(error)) from None
        except auth.CredentialError as error:
            raise Unavailable(str(error)) from None

    def request(self, path, method="GET", data=None):
        if self.quota_exhausted:
            raise RateLimitExhausted('GitHub API quota exhausted earlier in this job; no further request')
        request_path = path
        headers = {"Authorization": f"Bearer {self.token}",
                   "Accept": "application/vnd.github+json",
                   "X-GitHub-Api-Version": "2022-11-28"}
        if method == "GET" and path.startswith("actions/"):
            separator = "&" if "?" in path else "?"
            request_path += f"{separator}_bridge_read={uuid.uuid4().hex}"
            headers["Cache-Control"] = "no-cache"
        request = urllib.request.Request(
            f"https://api.github.com/repos/{REPOSITORY}/{request_path}",
            data=json.dumps(data).encode() if data is not None else None,
            method=method, headers=headers)
        try:
            with urllib.request.urlopen(request, timeout=self.timeout) as response:
                self.credentials.note_quota(getattr(response, 'headers', {}))
                body = response.read()
                return json.loads(body) if body else None
        except urllib.error.HTTPError as error:
            self.credentials.note_quota(error.headers)
            reason = auth.http_error(error, f"GitHub {method} {path.split('?')[0]}")
            if isinstance(reason, auth.RateLimitError):
                self.quota_exhausted = True
                raise RateLimitExhausted(str(reason)) from None
            raise Unavailable(str(reason)) from None
        except (urllib.error.URLError, TimeoutError,
                http.client.RemoteDisconnected, ConnectionResetError) as error:
            raise Unavailable(f"GitHub {method} {path.split('?')[0]}: {type(error).__name__}") from None


    def job_log(self, job_id):
        """Fetch one bounded job log; never forward API credentials to storage."""
        if type(job_id) is not int or job_id <= 0 or self.quota_exhausted:
            raise Unavailable('Invalid log job or exhausted quota')
        class NoRedirect(urllib.request.HTTPRedirectHandler):
            def redirect_request(self, *args):
                return None
        request = urllib.request.Request(
            f'https://api.github.com/repos/{REPOSITORY}/actions/jobs/{job_id}/logs',
            headers={'Authorization': 'Bearer ' + self.token,
                     'Cache-Control': 'no-cache', 'Accept': 'application/vnd.github+json'})
        try:
            try:
                response = urllib.request.build_opener(NoRedirect()).open(request, timeout=30)
            except urllib.error.HTTPError as error:
                self.credentials.note_quota(error.headers)
                if error.code != 302:
                    reason = auth.http_error(error, 'GitHub job log GET')
                    if isinstance(reason, auth.RateLimitError):
                        self.quota_exhausted = True
                        raise RateLimitExhausted(str(reason)) from None
                    raise Unavailable(str(reason)) from None
                location = error.headers.get('Location', '')
                parsed = urllib.parse.urlparse(location)
                if (parsed.scheme != 'https' or parsed.username or parsed.password
                        or not parsed.hostname or not (
                            parsed.hostname.endswith('.blob.core.windows.net')
                            or parsed.hostname.endswith('.actions.githubusercontent.com'))):
                    raise Unavailable('Unexpected GitHub job-log storage origin')
                # New request without the API Authorization header.
                response = urllib.request.urlopen(urllib.request.Request(location), timeout=30)
            with response:
                raw = response.read(gate_log_evidence.MAX_LOG_BYTES + 1)
            if len(raw) > gate_log_evidence.MAX_LOG_BYTES:
                raise Unavailable('GitHub job log exceeds evidence bound')
            return raw
        except (urllib.error.URLError, TimeoutError, http.client.RemoteDisconnected,
                ConnectionResetError) as error:
            raise Unavailable(f'GitHub job log unavailable: {type(error).__name__}') from None


def ref_name(number, sha, run_id, attempt, invocation=None):
    if not re.fullmatch(r"[0-9a-f]{40}", sha):
        raise ValueError("Expected a full PR head SHA")
    if any(not re.fullmatch(r"[1-9][0-9]*", str(value))
           for value in (number, run_id, attempt)):
        raise ValueError("Expected positive PR/run/attempt identifiers")
    if invocation is not None and not re.fullmatch(r"[0-9a-f]{32}", invocation):
        raise ValueError("Expected a UUID hex invocation identifier")
    suffix = f"-{invocation}" if invocation is not None else ""
    # A legacy branch can be named forgejo-*-pr/<number>. Git cannot create
    # children below that file. Keep every invocation a sibling of legacy refs.
    return f"forgejo-pr/{number}-{sha}-{run_id}-{attempt}{suffix}"


DIAGNOSTIC_LIMIT = 4096


def safe_diagnostic(message, token):
    """Redact before bounding so truncation cannot expose a credential prefix."""
    message = str(message)
    if token:
        for secret in (token, urllib.parse.quote(token, safe="")):
            message = message.replace(secret, "[REDACTED]")
    message = re.sub(r"https?://[^\s/@]+(?::[^\s/@]*)?@", "https://[REDACTED]@", message)
    message = re.sub(r"(?i)(authorization[:=]\s*(?:bearer|basic|token)\s+)\S+",
                     r"\1[REDACTED]", message)
    message = re.sub(r"[\x00-\x08\x0b-\x1f\x7f]", "?", message)
    return message[:DIAGNOSTIC_LIMIT] + (" [truncated]" if len(message) > DIAGNOSTIC_LIMIT else "")


PUSH_ATTEMPTS = 3
PUSH_RETRY_SECONDS = 15


def has_commit(api, sha):
    if not re.fullmatch(r"[0-9a-f]{40}", sha or ""):
        return False
    try:
        commit = api.request("git/commits/" + sha)
    except Unavailable:
        return False
    return isinstance(commit, dict) and commit.get("sha") == sha


def push_head(branch, sha, token, *, sleep=time.sleep, api=None):
    actual = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
    if actual != sha:
        raise ValueError("Checkout is not the requested PR head")
    if api is not None:
        try:
            api.request("git/refs", "POST", {"ref": "refs/heads/" + branch, "sha": sha})
            return
        except RateLimitExhausted:
            raise
        except Unavailable:
            pass
    with tempfile.TemporaryDirectory(prefix="okilum-github-") as directory:
        askpass = Path(directory) / "askpass"
        askpass.write_text('#!/usr/bin/env python3\nimport os,sys\n'
                           'print("x-access-token" if "Username" in sys.argv[1] '
                           'else os.environ["MIRROR_TOKEN"])\n')
        askpass.chmod(0o700)
        env = dict(os.environ, MIRROR_TOKEN=token, GIT_ASKPASS=str(askpass),
                   GIT_TERMINAL_PROMPT="0")
        # GitHub sometimes rejects a push transiently ("remote rejected ... (failed)"):
        # retry before reporting the lane unavailable, and say what git said. The token
        # reaches git through askpass, never on the command line or in its output.
        reason = ""
        for attempt in range(PUSH_ATTEMPTS):
            try:
                # Unique ref: never replace another attempt or publish internal tags.
                subprocess.run(["git", "-c", "credential.helper=", "push",
                                f"https://github.com/{REPOSITORY}.git",
                                f"{sha}:refs/heads/{branch}"], env=env, check=True,
                               timeout=120, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
                return
            except subprocess.CalledProcessError as error:
                lines = (error.stderr or b"").decode("utf-8", "replace").strip().splitlines()
                reason = safe_diagnostic("\n".join(lines), token) if lines else f"git exit {error.returncode}"
            except subprocess.TimeoutExpired:
                reason = "git push timed out"
            if attempt + 1 < PUSH_ATTEMPTS:
                sleep(PUSH_RETRY_SECONDS * (attempt + 1))
        raise Unavailable(f"Could not push the GitHub native-check ref: {reason}")


def hosted_request(api, path, *, sleep=time.sleep):
    """Retry transient hosted-service reads without creating duplicate builds."""
    for attempt in range(3):
        try:
            return api.request(path)
        except RateLimitExhausted:
            raise
        except Unavailable:
            if attempt == 2:
                raise
            sleep(poll_delay())


# GitHub's hosted macOS pool is small and queues for well over an hour when
# several PRs land at once; waiting is not a failure (2026-10-09). The
# Forgejo job timeout in ci.yml must exceed QUEUE_TIMEOUT + RUN_TIMEOUT.
QUEUE_TIMEOUT = 3 * 3600
RUN_TIMEOUT = 75 * 60
PROGRESS_EVERY = 300


def executed_step(jobs, job_name, step_name):
    """Exactly one successful job of this name with exactly one successful named step."""
    named = [job for job in jobs if job["name"] == job_name]
    steps = [step for job in named for step in job.get("steps", [])
             if step.get("name") == step_name]
    return (len(named) == 1 and named[0].get("conclusion") == "success"
            and len(steps) == 1 and steps[0].get("conclusion") == "success")


def wait_for_run(api, branch, sha, *, clock=time.monotonic, sleep=time.sleep,
                 queue_timeout=QUEUE_TIMEOUT, run_timeout=RUN_TIMEOUT, workflow=WORKFLOW,
                 job_name="macos", build_step=BUILD_STEP, log=print, deadline=None,
                 also_required=(), on_run=None):
    """`deadline` (same clock) caps both the queue and the run for a fixed caller budget.

    `also_required` lists further (job, step) pairs of the same run that must each
    have executed and passed; they are proven by the jobs API only, never by logs.
    `on_run` receives the single matching run as soon as it is listed (#844).
    """
    def capped(moment):
        return moment if deadline is None else min(moment, deadline)

    query = urllib.parse.urlencode({"branch": branch, "head_sha": sha,
                                    "event": "push", "per_page": 100})
    started = clock()
    queued_until = capped(started + queue_timeout)
    running_until = None
    never_started = False
    next_progress = started + PROGRESS_EVERY
    while True:
        runs = hosted_request(api, f"actions/runs?{query}", sleep=sleep)["workflow_runs"]
        matches = [run for run in runs if run["head_sha"] == sha
                   and run["head_branch"] == branch and run["event"] == "push"
                   and run["path"] == workflow]
        if len(matches) > 1:
            return "failure", "Ambiguous GitHub workflow runs"
        if matches:
            run = matches[0]
            if on_run is not None:
                on_run(run)
            url = run["html_url"]
            if run["status"] == "completed":
                if run["conclusion"] == "startup_failure":
                    raise Unavailable(f"GitHub runner could not start: {url}")
                if run["conclusion"] != "success":
                    return "failure", f"GitHub native gate: {run['conclusion']} — {url}"
                # The completed run and its jobs/steps are separate API projections.
                # Re-read this exact run's evidence before rejecting a green result;
                # do not send it through the execution deadline/cancellation path.
                for attempt in range(3):
                    jobs = []
                    for page in range(1, 11):
                        path = f"actions/runs/{run['id']}/jobs?per_page=100"
                        if page > 1:
                            path += f"&page={page}"
                        batch = hosted_request(api, path, sleep=sleep)["jobs"]
                        jobs.extend(batch)
                        if len(batch) < 100:
                            break
                    else:
                        raise Unavailable(f"GitHub jobs pagination exceeded 10 pages: {url}")
                    native = [job for job in jobs if job["name"] == job_name]
                    also = all(executed_step(jobs, *pair) for pair in also_required)
                    if also and executed_step(jobs, job_name, build_step):
                        return "success", f"GitHub native gate passed: {url}"
                    evidence = [{key: job.get(key) for key in
                                 ("id", "name", "status", "conclusion", "steps")}
                                for job in jobs]
                    log(f"GitHub gate evidence {attempt + 1}/3: run_id={run['id']} "
                        f"status={run['status']} conclusion={run['conclusion']} "
                        f"expected_job={job_name!r} expected_step={build_step!r} "
                        f"also_required={list(also_required)!r} "
                        f"jobs={evidence!r} — {url}", flush=True)
                    if attempt < 2:
                        sleep(poll_delay())
                # Only an EMPTY steps projection may use log evidence. A known
                # skipped/failed/pending step must never be overridden by a log.
                if (also and len(native) == 1 and native[0].get('status') == 'completed'
                        and native[0].get('conclusion') == 'success'
                        and native[0].get('steps') == []
                        and native[0].get('run_id') == run['id']
                        and native[0].get('head_sha') == sha
                        and callable(getattr(api, 'job_log', None))):
                    raw = api.job_log(native[0]['id'])
                    if gate_log_evidence.executed(raw, sha=sha, run=run['id'],
                            attempt=run.get('run_attempt'), job=job_name, step=build_step):
                        return 'success', (f'GitHub gate passed with exact job-log step/exit evidence '
                                           f"job={native[0]['id']} log_sha256={hashlib.sha256(raw).hexdigest()}: {url}")
                # Missing, skipped, failed, unmarked or ambiguous gates still fail.
                return "failure", f"GitHub did not execute the native gate: {url}"
            if run["status"] == "in_progress":
                never_started = False
                if running_until is None:
                    running_until = capped(clock() + run_timeout)
        if running_until is None and clock() >= next_progress:
            next_progress = clock() + PROGRESS_EVERY
            where = f": {matches[0]['html_url']}" if matches else ""
            log(f"Waiting for a GitHub runner, queued {int(clock() - started) // 60} min{where}", flush=True)
        if running_until is not None and clock() >= running_until:
            if never_started:
                return "failure", (f"GitHub macOS runner did not start within {queue_timeout // 60} min "
                                   f"and the queued run could not be cancelled: {url}")
            # Do not turn a hanging test into a successful retry on another host.
            try:
                api.request(f"actions/runs/{run['id']}/cancel", "POST")
            except Unavailable:
                pass  # A cancellation outage cannot turn a hung test into fallback.
            return "failure", f"GitHub native gate exceeded its execution deadline: {url}"
        if running_until is None and clock() >= queued_until:
            if matches:
                try:
                    api.request(f"actions/runs/{matches[0]['id']}/cancel", "POST")
                except Unavailable:
                    # Cancellation may race with runner startup or be refused.
                    # Keep observing this exact run within one execution budget;
                    # never turn a live run into an unavailable/fallback result.
                    running_until = capped(clock() + run_timeout)
                    never_started = matches[0]["status"] == "queued"
                    sleep(poll_delay())
                    continue
            raise Unavailable(f"GitHub did not start the gate within {int(queued_until - started)} seconds")
        sleep(poll_delay())


# All callers of ref_name, including standalone Linux and the generic PR bridge.
BRIDGE_PREFIXES = (
    "forgejo-pr", "forgejo-linux-pr", "forgejo-shared-pr", "forgejo-linux-binary-pr",
    "forgejo-brain-pr", "forgejo-inbox-pr", "forgejo-inbox-restart-pr", "forgejo-arch-pr", "forgejo-windows-release-pr",
    "forgejo-native-core-pr", "forgejo-native-sync-pr", "forgejo-native-shell-pr",
    "forgejo-perf-linux-pr", "forgejo-fast-pr", "forgejo-shell-full-pr", "forgejo-check-pr",
    "forgejo-sync-source-sharing-pr", "forgejo-feedback-pr", "forgejo-excalidraw-pr",
)


def cleanup(api, number):
    if not re.fullmatch(r"[1-9][0-9]*", str(number)):
        raise ValueError("Expected a positive PR number")
    invocation = r"[0-9a-f]{40}-[1-9][0-9]*-[1-9][0-9]*(?:-[0-9a-f]{32})?"
    for namespace in BRIDGE_PREFIXES:
        root = f"refs/heads/{namespace}/{number}"
        # New sibling refs, old nested invocation refs, and the legacy PR leaf.
        owned = re.compile(re.escape(root) + rf"(?:[-/]{invocation})?$")
        refs = api.request(f"git/matching-refs/heads/{namespace}/{number}")
        for ref in refs:
            if owned.fullmatch(ref["ref"]):
                api.request("git/" + ref["ref"], "DELETE")
                print(f"Deleted {ref['ref']}")


# #844: a cancelled or superseded Forgejo job cancels the one GitHub run its own
# bridge invocation dispatched. The Forgejo runner kills the bridge step, skips
# ordinary always() steps and then runs action post steps, so the bridge keeps a
# credential-free receipt and .forgejo/actions/hosted-cancel cancels from it
# (scripts/ci/github-cancel.py). Release and publication producers never take
# part (#2891: producers are not cancelled automatically), nor does the shared
# fast-forward `forgejo-fast-pr/<n>` ref, which identifies no single invocation.
RECEIPT_ENV = "OKILUM_HOSTED_RECEIPT"
NEVER_CANCELLED_PREFIXES = ("forgejo-arch-pr", "forgejo-windows-release-pr", "forgejo-fast-pr")
CANCELLABLE_PREFIXES = tuple(p for p in BRIDGE_PREFIXES if p not in NEVER_CANCELLED_PREFIXES)
NEVER_CANCELLED_WORKFLOWS = frozenset(f".github/workflows/{name}.yml" for name in (
    "forgejo-arch", "forgejo-arch-release", "forgejo-windows-release",
    "forgejo-macos-shipping", "forgejo-macos-depot", "forgejo-fast"))


def owned_identity(branch, sha, workflow):
    """(Forgejo run id, attempt) of a cancellable unique invocation ref, else None."""
    if (not isinstance(branch, str) or not isinstance(sha, str) or not isinstance(workflow, str)
            or not re.fullmatch(r"[0-9a-f]{40}", sha)
            or workflow in NEVER_CANCELLED_WORKFLOWS
            or not re.fullmatch(r"\.github/workflows/forgejo-[a-z0-9-]+\.yml", workflow)):
        return None
    prefixes = "|".join(re.escape(prefix) for prefix in CANCELLABLE_PREFIXES)
    match = re.fullmatch(rf"(?:{prefixes})/[1-9][0-9]*-{sha}-([1-9][0-9]*)-([1-9][0-9]*)-[0-9a-f]{{32}}",
                         branch)
    return match.groups() if match else None


class Receipt:
    """What this invocation owns, written atomically for the post-job hook.

    Holds no credentials. `finished` is set only once the bridge reached its own
    verdict; an interrupted, killed or crashed bridge leaves it unset.
    """

    def __init__(self, path, branch, sha, workflow):
        self.path = Path(path)
        self.data = dict(version=1, branch=branch, sha=sha, workflow=workflow,
                         run_id=None, finished=False)
        self.write()

    @classmethod
    def open(cls, branch, sha, workflow, env=None):
        env = os.environ if env is None else env
        if not env.get(RECEIPT_ENV) or owned_identity(branch, sha, workflow) is None:
            return None
        return cls(env[RECEIPT_ENV], branch, sha, workflow)

    def write(self):
        # A receipt failure only loses cleanup; it never changes the gate result.
        try:
            temporary = self.path.with_name(self.path.name + ".tmp")
            fd = os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
            with os.fdopen(fd, "w") as handle:
                json.dump(self.data, handle)
            os.replace(temporary, self.path)
        except OSError as error:
            print(f"::warning::Hosted cancellation receipt not written: {type(error).__name__}", flush=True)

    def observed(self, run):
        run_id = run.get("id")
        if type(run_id) is int and run_id > 0 and run_id != self.data["run_id"]:
            self.data["run_id"] = run_id
            self.write()

    def finish(self):
        if not self.data["finished"]:
            self.data["finished"] = True
            self.write()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=["run", "cleanup", "has-commit"])
    args = parser.parse_args()
    if args.command == "has-commit":
        try:
            api = GitHub()
            raise SystemExit(0 if has_commit(api, os.environ.get("PR_HEAD_SHA", "")) else 1)
        except Unavailable:
            raise SystemExit(1)
    if args.command == "cleanup":
        api = GitHub()
        api.log_quota()
        cleanup(api, os.environ["PR_NUMBER"])
        return
    result = "failure"
    receipt = None
    try:
        api = GitHub()
        sha = os.environ["PR_HEAD_SHA"]
        branch = ref_name(os.environ["PR_NUMBER"], sha, os.environ["GITHUB_RUN_ID"],
                          (os.environ.get("GITHUB_RUN_ATTEMPT") or "1"), uuid.uuid4().hex)
        api.log_quota()
        receipt = Receipt.open(branch, sha, WORKFLOW)
        push_head(branch, sha, api.token)
        result, message = wait_for_run(api, branch, sha,
                                       **(dict(on_run=receipt.observed) if receipt else {}))
        if receipt:
            receipt.finish()
        print(message)
    except Unavailable as error:
        if receipt:
            receipt.finish()
        result = "unavailable"
        print(f"GitHub macOS unavailable — rerun later: {error}")
    finally:
        with open(os.environ["GITHUB_OUTPUT"], "a") as output:
            output.write(f"result={result}\n")


if __name__ == "__main__":
    main()
