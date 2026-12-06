# Run a commit in CI

Heavy PR checks run on standard GitHub-hosted runners in the public
`BeFeast/okilum` mirror. Workers must never run cargo on maestro. Source
and logs must be suitable for that public repository; no signing or private
cache credentials go to GitHub.

1. Rebase on current Forgejo main (the commit must contain these workflows).
2. Push your exact commit to Forgejo as `ci/<issue>-<purpose>`. The `commit-ci`
   workflow automatically runs the full Linux gate and reports its result on
   that commit. Alternatively push a normal branch and open a draft PR: the
   existing PR gates run, including path-selected platform release checks.
3. For Windows tests or unsigned packaging, manually run Forgejo **commit-ci**
   on the same branch, selecting `native-core` (core `windows_` tests),
   `native-sync` (sync-controller `sidecar::` tests), `windows-release`, `arch`,
   `brain`, `inbox`, or `inbox-restart` (Inbox + nginx ordered restart, drift
   refusal and rollback integration on Ubuntu 24.04 with Docker/Compose; no
   secrets or CT119 access). `linux` is the default. Native tests use default features,
   `--nocapture --test-threads=1` on Windows 2022. For a different package/filter,
   owners use exact-source `windows-native.yml` dispatch; CI owner handles lane failures.

For a runnable Linux QA build, dispatch `commit-ci` with `lane=linux-binary` (`baseline=true` also builds a pinned main snapshot); on muninn download its `linux-binary-<sha>` artifact with `gh run download <run> -R BeFeast/okilum -n linux-binary-<sha>`, verify `sha256sum -c *.tar.zst.sha256`, unpack with `tar --zstd -xf <archive>`, enter the payload directory, verify `sha256sum -c SHA256SUMS` and `SOURCE_SHA`, then run `(flock -w 2700 9 && xvfb-run -a ./okilum --vault /path/to/qa-vault 9>&-) 9>/tmp/okilum-gui-qa.lock` (omit `xvfb-run -a` for a visible session); artifacts expire after three days and require compatible Linux x86_64 runtime libraries.

4. Read the linked GitHub run in the Forgejo job log. Check the run SHA and
   named tests; a green job with zero matches is not acceptance evidence.
   Unsigned release artifacts are available on that GitHub run for three days.
   A newer source commit needs its own evidence when the tested crate,
   dependencies, lockfile, toolchain or workflow changed.

The bridge pushes an isolated temporary ref and accepts only that exact SHA,
workflow, job and executed acceptance step. Missing mirror source, skipped
steps, capacity timeouts and network errors fail closed. The ref is deleted
when the bridge finishes; an interrupted coordinator can leave a ref for CI
owner cleanup. There is no automatic dispatch retry. Branch CI is evidence,
not a replacement for the unchanged required `ci/check` PR aggregate.

Linux PRs use `OKILUM_LINUX_LANE=hosted` permanently. To explicitly fall back,
set that variable to `local`; set `OKILUM_PR_LANE=local` for the supplemental
Brain/Inbox/Arch/Windows PR jobs. Neither changes running jobs. Same-repository
PRs use hosted bridges; untrusted forks keep the isolated local fallback and
never execute on the bridge host with a mirror token. Existing local main,
nightly, manual release, publish and signing workflows remain unchanged.

The organization budget is up to 20 simultaneous standard jobs, shared across
repositories and macOS/Windows, with a separate macOS cap. This is a capacity
limit, not a promise of immediate starts. Windows packaging uses a short Linux
icon job followed by one `windows-latest` compiler job. Other selected lanes
use one job each. Branch pushes run Linux only; request additional lanes when
needed. Linux/Brain consume the existing main cache; new lanes do not save
large per-branch target caches into the shared 10 GiB quota. Missing caches
fall back to cold builds. Capacity incidents are reported, not retried in a loop.

## Cancelled or superseded bridge jobs (#844)

A Forgejo job that waits on a hosted run (shared, Linux, macOS, Windows, perf,
the nightly Brain/Inbox/Feedback/Excalidraw lanes, `commit-ci`, and ordinary
`fast.yml` runs) registers `.forgejo/actions/hosted-cancel` right before its
bridge step. When Forgejo cancels or supersedes the job, the runner kills the
bridge step and skips ordinary `always()` steps, but it still runs action post
steps. The post step reads a receipt the bridge wrote in `RUNNER_TEMP`: the
unique invocation ref, source SHA, workflow and, once listed, the GitHub run ID.
It holds no credentials.

`scripts/ci/github-cancel.py` acts only if the bridge never reached its own
verdict. It cancels a run only when the run's ID, ref, SHA, `push` event and
workflow all match the receipt, and the ref carries this Forgejo run's ID and
attempt. A replacement invocation of the same PR or source has a different
ref and is never selected. Completed runs are left alone. If the run is not
listed yet, the hook reads the list at most five times, 3 s apart. Each request
has a 10 s timeout; a refused cancel is not retried. The hook then deletes the
unique ref and prints one `Hosted cancellation outcome=…` line: `accepted`,
`already-completed`, `not-found`, `refused` or `failed`. The hook never fails
the job.

Release and publication producers never take part. The release workflows do not
register the hook, and the ref and workflow rules exclude the `arch` and
`windows-release` lanes, the Mac shipping and depot workflows, and the shared
`forgejo-fast-pr/<n>` ref. Hosted producers are not cancelled automatically
(#2891). Source-pinned `fast.yml` certification skips the hook, because its
checkout may predate it. A wait timeout, or a refused cancel while the Forgejo
job is still live, keeps the #802 behavior: the bridge goes on waiting for the
same run.

Rollback: revert the hook and the receipt. The exact-source gates do not change.

## Logs of failed jobs

Hosted Linux dependency setup uses `scripts/ci/apt-bounded.sh` on both build
runners and in the Ubuntu AppImage smoke container. Each apt invocation has a
four-minute deadline plus a 15-second kill grace, 30-second HTTP/HTTPS inactivity
timeouts, two download retries and a 60-second dpkg lock wait. Failed index
downloads fail the step rather than silently using stale indexes. Output remains
visible for diagnosis; the two build dependency steps also have a ten-minute
workflow deadline. No compiler or acceptance command is retried or skipped.

Incident evidence (2026-10-22): GitHub run `39767622990`, `linux-checks` job
`119786892717`, entered **Install system libraries** at 11:02:51 UTC and was
cancelled at 12:05:34 UTC, with no apt output between those events. Its old
`-qq` commands do not distinguish update/install, mirror/network or lock stalls.
Run `39772117886` had already reached **Run full Linux gate**; its live job log
returned `404 BlobNotFound`, so an apt cause for that run is not established.
The bounded helper prevents another hour-long apt stall and provides diagnostic
output; it does not establish a mirror/network root cause.

Run `39781817542` subsequently passed the full Linux gate and built the AppImage
on Ubuntu 22.04. In the clean Ubuntu 24.04 container, update fetched 33.6 MB in
19 seconds, but installation requested 87.7 MB / 104 packages and HTTP archive
downloads progressed around 80 KB/s before the four-minute bound returned 124.
Runtime execution, Fedora and signed installation were not reached.

The smoke container now uses `scripts/ci/ubuntu-smoke-apt.sh`: official
`https://archive.ubuntu.com/ubuntu`, then one explicit fallback to
`https://security.ubuntu.com/ubuntu`. Both serve Noble, Noble updates and Noble
security; read-only metadata checks confirmed the base and security InRelease
paths. This is availability evidence, not hosted throughput evidence. The normal
hosted run tests these routes with a bounded signed index update (60 seconds)
and verified package download (150 seconds) per candidate, logging the selected
host and failures. There are at most two candidates; final installation retains
the shared four-minute bound and uses `--no-download`. A 12-minute total deadline
plus 15-second kill grace bounds the whole provisioning stage, including retries.
The runner's one-hour ceiling stays unchanged.

The clean image receives only the hosted runner's CA bundle as a read-only file
for HTTPS bootstrap; no TLS or apt signature/hash verification is disabled.
Sources explicitly retain the Ubuntu archive keyring and Noble amd64 suites.
Completed deb downloads can be reused within this fresh container on fallback;
there is no cross-run cache or restored installed runtime. Ubuntu/Fedora native
smoke and signed installation remain required. Offline fake-apt tests cover
primary success, download timeout fallback and fail-closed exhaustion in the
normal hosted Linux gate; no local tests or artifact execution were performed.

Run `39801660311`, `linux-checks` job `119903695926`, then failed before
any tests in **Install system libraries** (exit 124 at 15:19 UTC). Index update
fetched 12.5 MB in one second, but package downloads from HTTP
`azure.archive.ubuntu.com` progressed around 80 KB/s: 19.4 MB / 29 packages,
including 11.2 MB of CMake. The four-minute bound correctly stopped this run.
The earlier HTTPS mitigation covered only the clean smoke container.

Both hosted build runners (Ubuntu 24.04 checks and Ubuntu 22.04 AppImage build)
now use `scripts/ci/hosted-ubuntu-apt.sh`. It makes disposable copies of the
existing `.list` and deb822 `.sources` configuration and local `mirror+file:`
lists, changing only official Ubuntu archive URLs to verified HTTPS: Azure
first, then one explicit fallback to archive. Original runner source and mirror
files remain byte-for-byte unchanged. Suites, components, architecture,
Signed-By settings, third-party sources and mirror-list selection metadata are
retained. Apt signature/hash checks and TLS CA/hostname validation remain on.
Each route gets 60 seconds for update and 150 seconds for verified download;
the final install uses `--no-download` under the existing four-minute bound.
A shared temporary package cache retains completed downloads between candidates;
it is removed after provisioning, with no cross-run cache restore. A nine-minute
outer deadline plus 15-second kill grace stays within the unchanged ten-minute
workflow step. No compiler, test, infrastructure timeout or acceptance gate changes.

The normal hosted gate also runs offline fake-apt regression cases covering
primary success, download-timeout fallback with cache reuse, exhaustion without
installation, GitHub local mirror lists, deb822 and legacy sources, untouched
third-party configuration and unchanged originals. Local validation is limited
to syntax and diff inspection; these regression cases run only on hosted CI.

Run `44244922674` (2026-11-18, from ~03:30 UTC) failed **Install system
libraries** five attempts in a row. The hosted Ubuntu 24.04 image now lists
`http://us-east-2.ec2.archive.ubuntu.com/ubuntu/` first in its local mirror list.
The official-origin pattern matched only `azure.archive`, two-letter country hosts,
`archive` and `security`, so that AWS-region host was never rewritten: on every
route the signed index update succeeded (36-37.5 MB in 15-24 seconds), but all
package downloads still came from the HTTP ec2 mirror at roughly 60-500 KB/s,
and each 150-second download window returned 124. The transport probes that
followed showed IPv4 HTTPS reaching both Ubuntu hosts (`http=200`); the IPv6
failures only reflect a runner without IPv6. The pattern now rewrites any
`*.archive.ubuntu.com` host (including `<region>.ec2.archive`) plus `security`.
HTTPS was chosen for throughput, not integrity: apt verifies Release signatures
and package hashes on HTTP too. So after the three HTTPS routes, one last route
uses the runner's own sources and mirror lists in place, unchanged, under the
same per-phase bounds and with the shared package cache. Fake-apt cases cover
the ec2 host in the mirror list, fallback to the original sources and exhaustion
across all four routes.

Three HTTPS routes alone could take 3 x (60 + 150) = 630 seconds, beyond the
540-second outer deadline, so the runner-sources route might never start. The
script now keeps its own 525-second budget on a monotonic clock. Each HTTPS
phase is shortened so that 150 seconds stay reserved for the runner-sources route
(a full 60-second update plus 90 seconds of download on top of the shared cache)
and 90 seconds for the final `--no-download` install (about 20 seconds in run
`44255520770`). A phase whose window would drop below 15 seconds is skipped and
logged. Fast failures (DNS) keep every route at its nominal bounds, and after a
successful download the install keeps its full four minutes. While a later
route is still protected, the clip also subtracts apt-bounded.sh's 15-second
kill grace, so a SIGKILL cannot eat that reserve. The fallback download keeps
its promised 90 seconds beside the 90-second install reserve.
Fake-clock tests cover this timeline, fallback success after HTTPS timeouts,
fast failures and the unchanged HTTPS-success bounds.

Separate read-only infrastructure evidence: baldr's
`forgejo-runner-bridge.service` accepted Forgejo task `22335` (job `34758`, API
run `15757`, web run `10092`). Its actual ExecStart config is
`/var/lib/forgejo-runner-bridge/config.yaml`, with `runner.timeout: 1h` and
`runner.shutdown_timeout: 1h`. The extra service's separate
`/var/lib/forgejo-runner-bridge-extra/config.yaml` has both values `130m`.
Forgejo 16.0.5 in loki CT102 has no explicit timeout override in `[actions]`
of `/etc/forgejo/app.ini`. No live configuration was changed.

The primary bridge's one-hour ceiling remains unchanged; this CI-only fix does
not authorize a live runner change.
An existing bridge rerun still creates a new GitHub ref/build; this patch does
not add receipt replay or permit older-source evidence for a new head.

Logs of this repository's jobs are public; no token is needed. The usual trap is
the run number: the number in a run's web URL (`/actions/runs/6123`) is not the
API run id, so `GET /actions/runs/6123/jobs` reads another run or nothing.

- **One run:** `python3 scripts/ci/ci-logs.py get <run URL or number> [job]`
  prints the failed jobs' logs (or the named job). It resolves the number first.
- **Every failure, already saved (maestro):** `~/.cache/okilum-qa/ci-logs/`.
  A user timer (`okilum-ci-logs.timer`, every 5 minutes) runs
  `ci-logs.py collect` into it from `~/.cache/okilum-qa/tools/ci-logs.py`:
  - `<run>-<job>.log` is the Forgejo job log;
  - `<run>-<job>.github.log` holds the failed steps of a hosted lane's GitHub run
    (`gh run view --log-failed`);
  - `index.tsv` has one line per failed job: time, run, job, workflow, event,
    branch, sha, summary, links. The summary names failing tests or the first
    compiler error. It also says when the job only aggregates others (`linux`,
    `macos`, `check`), ran on GitHub, or produced no build or test output
    (likely infrastructure).

  Files are kept for 30 days. Start with `column -t -s$'\t' index.tsv | tail`.

## Mac shipping artifacts (delivery #1445)

The trusted `macos-release.yml` selector now honors `OKILUM_MACOS_LANE`.
`local` keeps the existing keychain/sign/notarize/beta-publication path. `hosted`
never falls back to the local Mac: scheduled ticks stop before selecting a
compiler; a separately authorized manual run on `main` can request `source=<full
main ancestor SHA>` and hands one artifact job to GitHub's arm64 runner. The
bridge uses the existing mirror credential only on Forgejo; GitHub receives no
Forgejo/private cache/signing secrets. Required CI remains unchanged.

Product source and reviewed workflow SHA are distinct. The bridge checks both,
pins the mirror workflow SHA, retains the original Forgejo `5000+run_number`
version, and accepts only its exact workflow/ref/run/attempt/job/artifact. The
hosted job checks out the product source and executes its existing
`build-macos-ci.sh`, which performs Developer ID signing, notarization, stapling
and Gatekeeper checks for the app ZIP and DMG. Provenance records both SHAs and
the actual app plist/source/tree/version. No fabricated source marker, CI cache
export, signing bypass or #1431 claim reuse is involved.

**Runtime prerequisite:** separately approved signing inputs must be provisioned
before an artifact dispatch. Empty/missing credentials, wrong certificate SHA256,
team or private identity, unavailable notary authentication and any partial setup
fail before Cargo. Code/CI/merge do not authorize reading/exporting the existing
key-holder identity, creating GitHub secrets or dispatching a build.

The setup step consumes only `OKILUM_MAC_DEVELOPER_ID_P12` (base64 PKCS#12),
`OKILUM_MAC_DEVELOPER_ID_PASSWORD`, `OKILUM_MAC_NOTARY_APPLE_ID`,
`OKILUM_MAC_NOTARY_PASSWORD`, `OKILUM_MAC_NOTARY_TEAM`, plus the frozen public
certificate pin `OKILUM_MAC_CERT_SHA256` (repository variable). No credential is
present in the repository; these bindings remain unprovisioned until separately
approved. No new account/token/identity is requested by the code.

`scripts/releases/macos-keychain.py` creates a unique mode0700 directory under
`RUNNER_TEMP/okilum-signing-<run>-<attempt>/`, imports into its own
`shipping.keychain-db`, matches certificate SHA256 to the one private-key identity
and team, and stores the existing notary credential only there. It captures the
original default/search-list and restores/verifies them immediately after
`create-keychain` (which may add itself), and again during cleanup. Every signing,
identity lookup and notary command uses the explicit ephemeral keychain; no
persistent login-keychain lookup/fallback. Secret command argv/stdout/errors are
never printed. Only sanitized ready/failed state is logged.

An `always()` cleanup copied outside the product checkout deletes only the exact
operation keychain/files and restores/verifies baseline before artifact upload.
Partial import/notary failure is cleaned; unknown/foreign/aliased residue stops
rather than removing it. Private keychain/P12/env never enter caches/artifacts.
The reviewed delivery scripts (`DELIVERY_SCRIPTS` in
`scripts/releases/macos-hosted.py`: the build entry point, sync-helper and
draft-shortcut-helper staging/signing, bundle signing, DMG and stapler) are
retained before checkout of an older product source and sourced from
`OKILUM_DELIVERY_TOOLS`: app/Rust source, the helper executables and their
LaunchAgent plist remain that exact tree, while provenance records workflow SHA
and delivery-script hashes. No tracked product-source overlay or
fabricated source marker is used.

Live operation/rollback (separate approval): first freeze the existing identity
SHA256/team/exportability and approved existing notary credential; provision only
the five named secrets and public pin, then one normal source-pinned artifact job.
No private material is copied by preparation/tests. Rollback deletes only secrets
created by that recorded operation and its private transient copies; preserve the
original key-holder login identity/profile and encrypted backup. No rotate/revoke,
M4 SSH, lane/runner/service changes or Stable mutation. Revert the integration to
rollback code; never dispatch the old local path during workday as fallback.

On success the authenticated GitHub run provides `macos-shipping-<source>-<build>`:
only the signed/notarized app ZIP, first-install DMG and `provenance.json`. Download
with the existing GitHub artifact UI/API, verify the API artifact digest and asset
SHA256s, and mount the DMG/drag Okilum.app to Applications (or unpack the app ZIP).
This is QA distribution: **no Stable or beta feed mutation and no automatic
promotion completion** in the hosted route. Native product acceptance stays
separate. Existing local shipping beta publication is unchanged.

Rollback before provisioning/build: revert #1445; no keychain, secret, service,
runner or feed rollback is needed. Do not flip the lane or dispatch the legacy
local path during workday as a rollback. A failed/ambiguous hosted run is a stop,
not permission for rerun, fallback, a second compilation or a new version claim.

## Portable Linux AppImage (issue #1470, slice 1)

The required hosted Linux workflow builds one unsigned x86_64 AppImage on
Ubuntu 22.04, independently of the existing Arch package. Its final `linux`
job requires both the unchanged full Linux checks and AppImage compatibility
checks. QA must reuse this artifact rather than dispatch `linux-binary` or
compile another release. No release/publish/signing workflow is changed.

The GitHub run retains `linux-appimage-<full-source-sha>` for three days:
`Okilum-x86_64.AppImage`, `SHA256SUMS`, `provenance.json` and the bundled-library
inventory. Upload happens before smoke testing; an available artifact is not a
claim that smoke passed. Verify the download's checksum and provenance source
before running it. The same artifact is extracted without FUSE and checked for
ELF dependency resolution, a real visible X11 Reader window, and clean Ctrl+Q
exit in fresh Ubuntu 24.04 and Fedora 44 containers. Evidence logs are uploaded
as `linux-appimage-evidence-<full-source-sha>`, including on smoke failure.

The build uses pinned/checksummed linuxdeploy, appimagetool and Type-2 runtime.
linuxdeploy bundles its non-system dependency closure and the existing desktop
entry/icon; glibc and the host GPU driver remain system libraries. Mesa software
Vulkan in CI proves packaged startup, not hardware rendering or Wayland support.
The container dependencies are runtime libraries/fonts/display tooling, without
the product source's build dependencies. The visible-window probe has a visible
X11 positive control; the missing-library detector also checks its failure path.

This slice does not install desktop integration, publish beta or Stable assets,
add signatures, or enable in-app self-update. Those need separate changes and
native install/update acceptance before merge. Later publishing should reuse the
same bytes in the existing Linux path with immutable `builds/<n>/` assets and
`beta/Okilum-x86_64.AppImage`; later self-update must verify existing GPG trust,
respect beta/stable selection and replace a writable AppImage atomically without
root. Until implemented, this unsigned CI artifact is for explicit QA only.

### Slice 2: exact-main reuse and beta signing

The same `forgejo-linux.yml` now also runs on public mirror `main` pushes, so
merge source has its own AppImage rather than a relabelled PR artifact. The
hosted AppImage job additionally verifies disposable-key signing/install/tamper
rejection on the actual payload. No live signing credentials reach GitHub.
The existing Linux bridge resolves completed exact-source acceptance and transfers
one original archive plus evidence; it never rebuilds or dispatches a replacement.
Missing/expired/ambiguous evidence fails closed. The existing protected Linux
publisher signs and publishes beta using the same key/R2/lock. See
[AppImage beta publication](linux-releases.md#appimage-beta-publication-1470-slice-2)
for numbering, paths, retry semantics and remaining live verification gates.
