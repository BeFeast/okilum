# Releases and promotion

Forgejo builds and publishes each platform's Beta independently. GitHub receives
only public `main`, release tags, and completed cross-platform release artifacts.
No build/signing credentials are needed on GitHub.

## Build cadence and manual builds

Forgejo workflows do not run on pull requests, and main has no required status
checks. Before merge, each worker runs `H=github scripts/agent/gh-check.sh` on
its committed exact HEAD, waits for green, then merges the PR themselves.
A later commit requires a fresh check. See `docs/agent-checks.md`.

Forgejo check, full shell, source-sharing and acceptance suites (`fast`, `ci`,
`brain-ci`, `inbox-ci`, compatibility) run on nightly schedules and manual
dispatches, never on main pushes; only beta packaging and the GitHub mirror run on
push. Legacy native-check ref cleanup is manual maintenance.

Before Stable promotion, require a successful `fast / shell-full` on the exact
source being promoted, including its `(workflow_dispatch)` certification status.
Never substitute a newer main result or a PR result for that source. If absent,
dispatch `fast.yml` on main with `certification_source` set to the candidate SHA
and wait for that source's full-suite result. Beta never reads it.

`stable-night-certification.yml` makes that dispatch once a night for each
platform's current beta that is newer than Stable, unless its source was ever
certified before, whatever the result. It never retries: after a red or unclear
run, and for a beta published later, a person decides.
`python3 scripts/releases/stable_candidates.py` (read-only, no token) lists each
platform's newer betas down to the first certified one, with the result of each
source's latest certification run. The list looks back through at most ten betas
per platform; an older certified one is not shown. The night dispatch skips a
source it does not find in main's first-parent history (at most 2,000 commits,
60 seconds).

Speed budget (#2094, #3561): dispatch `.github/workflows/stable-speed.yml` on the
GitHub mirror with `source` set to the candidate SHA, collect the
exact-source reference-machine reports (`linux-gpu`, real-GPU Linux:
`docs/performance/stable-speed-2026-12-13-linux-gpu.md`; `m4`, Mac M4 Pro:
`docs/performance/stable-speed-m4-2026-12-14.md`; Xvfb CT series:
`docs/performance/stable-speed-2026-12-04.md`), and consume them together with
`scripts/perf/speed/consume.py --candidate-sha <full SHA> --report <label>:<profile>=<path> ...`
to include the verdict table in the Stable report. The hosted run already
consumes its own summary (`github-hosted:hosted`) in a report-only step and
uploads `stable-consume.json`; the Stable report re-runs the consumer with the
reference reports added:

- **Exact-source SHA matching:** every consumed report must carry a valid 40-char
  `source_commit` equal to the candidate SHA. Reports from an older or newer
  commit are rejected as `STALE` and never substituted; missing or malformed
  provenance is `UNAVAILABLE`.
- **Reference evidence is required:** each reference machine with a recorded
  baseline (`linux-gpu`, `m4`; the Windows VM joins after #3559) must supply an
  exact-source `reference` report. A missing one is its own `UNAVAILABLE` row,
  and without a passing reference report the verdict is never `PASS`: hosted
  and `xvfb-ct` reports cannot stand in for a reference machine.
- **Unavailable evidence:** absent reports, unreadable/corrupt JSON, failed
  positive controls, or missing/non-finite metrics are surfaced explicitly as
  `UNAVAILABLE` and never treated as a silent pass.
- **Reference machines vs. runner-specific ceilings:** reference-machine reports
  (`reference` profile) are judged against the strict product budgets
  (`< 300 ms` cold start, `< 16 ms` typing to `presented_ns`, `< 1000 ms`
  10 MiB open over tiny control, `< 100 ms` 10k-note search). Any breach on a
  reference machine flags `P1_REGRESSION` and requires a P1 regression follow-up.
  The Stable report names that follow-up issue for each P1 metric (Linux: cold
  start #3563, typing #3564). The 2026-12-14 M4 baseline is already over on cold
  start (313.5 ms) and typing (50.2 ms, mostly synthetic HID delivery), so a
  Stable candidate with an M4 report reads `P1_REGRESSION` until those metrics
  pass; thresholds do not move, and the follow-up stays open until they do.
  Software-rendered runners (`hosted` on GitHub `ubuntu-24.04` Xvfb, `xvfb-ct`
  on the Linux reference CT) are judged only against their runner-specific
  regression ceilings in `scripts/perf/speed/budgets.json` (`CEILING_FAIL`),
  with strict product budgets shown as informational only.
- **Report-only until authorized:** both `stable-speed.yml` (`enforce` off) and
  `scripts/perf/speed/consume.py` (default exit `0` for every verdict) remain
  **report-only** and do not block Stable promotion until Oleg explicitly
  authorizes turning enforcement on here. Any future release or publishing
  workflow change that wires `--enforce` must land as a PR with tests covering
  exact-source SHA matching and missing/unavailable evidence. What it measures:
  `scripts/perf/speed/README.md`.

Since #2589 both certification jobs wait on a `bridge` runner while GitHub's
dedicated `ubuntu-24.04` runners execute that source's own commands: `check`
runs the CI tooling, releases and updater Python suites and
`scripts/ci/fast.sh` (`.github/workflows/forgejo-check.yml`, two parallel jobs
of one run), `shell-full` runs `scripts/ci/shell-full.sh`
(`.github/workflows/forgejo-shell-full.yml`). The status contexts Stable reads, `fast / check (workflow_dispatch)` and
`fast / shell-full (workflow_dispatch)`, and their reporting jobs are unchanged.
GitHub being unavailable is a failure, never a fallback pass. A source that
predates a hosted workflow fails at once with `predates hosted check` (or
`predates hosted shell-full`); certify a newer main commit. Nightly and
ordinary manual runs use the same hosted jobs. Details and budgets:
`docs/fast-runner.md`.

### Beta on every main push (Oleg 05.11)

Every push to `main` starts `linux-release`, `macos-release` and
`windows-release` for **that exact commit**. There is no cron and no
certification gate: merges are gated by the worker's exact-HEAD gh-check, and
each platform's compile, package and signing run is the beta gate. The only
skip is a pushed commit that already is that platform's beta (the actual feed
head, not an archive catalog).

A running beta always finishes (manager 13.11: merges faster than a build kept
cancelling the Linux beta, so none was published for hours). Linux and Windows
push runs each have their own group (`linux-beta-<commit sha>`,
`windows-beta-<commit sha>`; Forgejo has no run id yet when it evaluates the
group), so a merge starts its beta at once instead of queueing behind the
previous merge's whole run (14.11: queueing added up to 23 minutes on Linux and
25 on Windows); release-publish still serializes each feed's writes and never publishes
an older build over a newer one. Mac push runs share the concurrency group
`macos-beta-main` without
`cancel-in-progress`: a newer push waits for the running one. When a queued push run starts and main
has moved on, its select step skips (`hourly_beta.push_select` reads main's tip;
the newer push's own run builds it). If the tip cannot be read, the run builds as
before rather than skip; the same holds when the check exceeds its 60-second
budget, and for a source outside main's last 200 first-parent commits (it builds;
it does not fail closed, and publishers still refuse a build older than the feed).
Forgejo 17 queues the group FIFO and never replaces a pending run, so the push
run that starts cancels every older queued push run of its workflow and keeps
only the newest (`coalesce_queued_pushes`); a burst of merges costs one extra
select at most. The beta is therefore at most one build behind main. The hosted GitHub producers follow: each Linux
AppImage producer runs in the group of its own write-once ref and always
finishes; a second dispatch for the same source queues behind it and reuses its
bytes instead of cancelling it. Mac hosted runs use `macos-shipping-beta-<source>`
without `cancel-in-progress`, so a delayed manual dispatch of an older source
cannot cancel a newer push producer (#2891). Verify-only runs use a separate
per-source namespace. Main Mac selection counts push and manual attempts
together, by each run's `hosted-artifact` producer job: the oldest run owns a
source while that producer is pending, running, or signed and awaiting
publication, and a later push or manual run for that source backs off. A backoff
run skips its producer and never owns the source, even though it ends green. A
failed or cancelled producer leaves the source to a manual recovery run. A stale pinned dispatch that captured a newer main SHA does not
reserve that newer source. An incomplete attempt inventory fails selection
before a producer is dispatched. Manual, pinned, archive, AppImage-only
and Windows re-sign dispatches keep their own Forgejo groups: a push never
cancels their Forgejo run, and they never cancel a push run.

Linux retains exact run/job/artifact SHA provenance by creating a write-once
GitHub branch `forgejo-linux-pr/hourly-<source>` (the name predates push betas).
Its push starts the producer; existing completed or active producers are reused.
A mismatched existing ref is an error, never force-updated. The branch is
created only after the GitHub mirror has the pushed commit (bounded wait, 10
minutes); the Mac bridge waits the same bound for the mirror.
A cache saved on such a ref is never visible to the next one, so
`beta-appimage-cache.yml` builds the same graph on each mirrored `main` push
(only when its exact entry is missing) and saves a `Swatinem/rust-cache` entry
on `main`; producers restore it and never save. It holds registry/git
dependencies only: workspace and vendored path crates always compile from the
producer's checkout. After a new entry is saved, the same workflow deletes every
other `v0-rust-beta-appimage-v1-Linux-*` entry, so the beta cache occupies one
entry (~1 GiB) of the 10 GiB quota.
Before rust-cache, both jobs run `scripts/ci/rust-cache-toolchains.sh`, which
leaves only the `rust-toolchain.toml` toolchain installed. rust-cache hashes
every installed toolchain into its key, and GitHub's ubuntu-22.04 images differ
in their preinstalled stable Rust (19.–20.11: 20261103 had 1.99.1, 20261111
1.100.0). Each image produced its own key, the prune kept only one of them, and
a producer on the other image compiled 847 crates cold: 12–20 minutes instead
of about 6, and 17–27 minutes from merge to Linux beta instead of about 13 (#3043).

The Ubuntu/Fedora smoke and disposable-key signing checks stay the beta gate
(idunn installs every beta automatically). The producer is one hosted job:
admission (`hourly_beta.py linux`), build, package check, both acceptance
checks. Since every Okilum lane runs on GitHub (#2928) the free plan's 20-job
limit is often full, and each further job on the critical path is another queue
wait (14.11: a separate `select` job waited 11 minutes, and a separate
acceptance job would be a third wait). `appimage-reuse` still re-checks both
steps (`appimage_handoff.py await-acceptance`) before `appimage-publication`
may dispatch, and the publisher refuses a handoff whose `appimage-reuse` job
did not succeed. A failed or missing check never reaches the feed. Mac and Windows
build the pushed product source with their existing delivery tooling.

Push runs carry Forgejo's native statuses on their own commit, named
`<platform>-release / <job> (push)`; the 09:00 Stable selector matches them.
Manual dispatches report the same contexts with `(workflow_dispatch)` through
`shipping-status`. Signing, channels and Stable promotion are unchanged;
Windows push betas stay unsigned.

Manual branch builds publish nothing. Explicit older-source archive and Windows
re-sign requests retain their existing routes. A manual main dispatch (recovery
after a failed push build, or an urgent rebuild) builds the newest unpublished
first-parent main; a dispatch whose snapshot is older than main re-dispatches
itself pinned to main's tip.

To observe it after a merge: within a minute of the push, Forgejo Actions shows
three new `push` runs on that commit (`linux-release`, `macos-release`,
`windows-release`) plus `github-mirror`. Linux creates
`forgejo-linux-pr/hourly-<sha>` on GitHub and a `forgejo-linux` run there; Mac
starts a `forgejo-macos-shipping` run. Each successful build dispatches
`release-publish`, which then refreshes `releases` (the GitHub rolling Beta).
A second merge before those finish shows the first commit's Mac and Windows runs as
cancelled or skipped; both Linux betas run to completion.

Release compilation uses pinned sccache with the existing private S3 cache when
credentials are available, otherwise the ordinary compiler. Arch/Windows cache
Cargo downloads and the verified pinned vendor checkout, never per-commit target
archives. Native macOS tests and signing/notarization remain enabled.

Sparkle, cargo-xwin, AppImage tools/runtime, Velopack and the Sync test fixture downloads retain
their pinned versions and SHA256.
If the normal GitHub Releases URL fails, they retry through the pinned public
GitHub asset API with binary content negotiation. Both routes must return the
same locked bytes before a destination is created. A digest mismatch fails
without fallback or publication. This changes neither packaged assets nor
signing/update authority.

## All-platform Stable: one accepted source, three builds

CI run numbers differ between platforms. Select the **macOS build number** as the
public release number (`v0.1.<build>`); the release notes list the Windows and Arch
build numbers. For an all-platform promotion, all three must name the same source
commit. Linux-only Stable can advance independently; Stable sources may differ by
platform. Nothing is rebuilt or renumbered, so native updater versions remain
monotonic.

Each successful publisher writes an artifact descriptor under
`okilum/releases/<source>/<platform>.json`. Windows also archives its portable
ZIP. The coordinator verifies every downloaded asset's size and SHA-256 before
publication. Missing artifacts or mismatched source commits fail closed.

## Rolling Beta

Every successful protected platform publication dispatches **releases** with empty
inputs. There is no polling schedule; if that refresh fails, the next publication
or a manual `releases` dispatch with empty inputs reconciles it. The workflow uses
a light runner and no compilation or macOS slot. It reads the current public
Sparkle, Velopack and Arch beta heads and verifies their exact catalog build/source
and asset hashes. Missing catalogs wait; mismatches fail closed. Each platform has
its own rollback guard.

Rolling Beta deliberately contains the latest published build **per platform**;
they need not share a source. Notes list each build and exact SHA. The moving tag
anchors the macOS source, not a claim that Windows/Arch used that commit.
All-platform Stable promotion still requires all three platforms to share one accepted source;
Linux-only promotion uses its own accepted source/build.

The GitHub prerelease named **Beta** is updated in place, with one moving `beta`
tag. It contains the macOS ZIP, Windows installer and portable ZIP, Arch package
and signature, and `SHA256SUMS`. During asset replacement it is temporarily a draft,
so partially replaced assets are not offered as a completed release.

## Stable promotion

The working process in [AGENTS.md](../AGENTS.md) governs Stable selection and
promotion. Manager approval is not a release gate. The coordinator's artifact,
signature, CI and recovery checks still apply; Windows requires Oleg's signing.

For the all-platform coordinator path, run **releases** on **main** with `build`
set to the accepted macOS Beta build. This promotes all OSes together; the explicit
Linux-only path below is independent. Use these protected coordinator paths for promotion.

The action validates all artifacts and Arch signatures, mirrors the release tag
with public main, then promotes the signed Arch repository, Windows stable feed,
and macOS appcast. It publishes GitHub **Okilum 0.1.<build>**, marked Latest, with
the original files and merged PR titles since the previous stable source.

Stable URLs stay fixed:
- `https://updates.befeast.com/okilum/macos/latest.zip`
- `https://updates.befeast.com/okilum/windows/stable/Setup.exe`
- [Signed Linux AppImage](https://updates.befeast.com/okilum/linux/stable/Okilum-x86_64.AppImage) · [signature verification and legacy Arch migration](linux-releases.md)

Channels on separate systems cannot change atomically. A saved promotion manifest
pins the exact source and platform builds. If a network/API failure interrupts
publication, rerun the **same build**; do not select a different one until it
finishes. If that build is irrecoverable, the owner may select a **newer** build
and explicitly enable `supersede_pending`. All artifact and channel rollback
checks still run before replacing the saved selection; this never rolls back a
partially promoted channel. The final `okilum/releases/stable.json` is written only after all feeds
and GitHub assets succeed. Completed retries are no-ops; rollback is refused.

The `github-mirror` job only pushes `main` and the selected reachable `v0.1.*` or
`beta` tag. It never mirrors other branches, internal tags, or archived history.
Secrets are the existing R2, Arch signing and `OKILUM_GITHUB_MIRROR` credentials;
`FORGEJO_TOKEN` comes from the Actions token. Stable promotion shares the macOS
appcast publication lock; scheduled Beta does not block the macOS release queue.

### Linux-only Stable (#1432)

Dispatch **releases** on **main** with both the exact Linux
`build` and full lowercase `source` SHA, and `linux_only=true`. Leave
`windows_only`, `skip_windows`, `supersede_pending` and `linux_rollback` false.
For the first accepted pilot the inputs are:

```json
{"ref":"main","inputs":{"linux_only":"true","build":"14108","source":"f4b64e77f93448c6204c806204873528a699f355","linux_rollback":"false","windows_only":"false","skip_windows":"false","supersede_pending":"false"}}
```

The workflow invokes `scripts/releases/linux.py --build 14108 --source <full SHA>`
in the existing protected publisher, under `okilum-macos-release` with cancellation
disabled. Operators must use this protected workflow; do not invoke an Arch or
Linux publication CLI outside it or bypass the shared lock. It does not request
or compile any build. It verifies main ancestry, exact Linux catalog/archive source and build, expected asset paths, sizes and
checksums, package identity, and package/repository signatures from the configured
full signing fingerprint. No macOS or Windows artifact is required or accessed.
It writes only Arch stable payloads/feeds and Arch promotion receipts. The shared
public signing key, Beta, all-platform `releases/stable.json`, GitHub release and
release tags remain unchanged. Windows signed-only enforcement remains unchanged.
Linux Stable's authoritative head is `arch/stable/x86_64/latest.json`.

The publisher uses the existing Arch channel helper to prepare the signed DB before
any remote write. A durable receipt at
`okilum/arch/promotions/<build>-<source>.json` saves the exact before/after feed bytes,
identity, state and timestamps. `okilum/arch/stable/promotion.json` points at the active
receipt. Keep these operational records. Immutable package/signature bytes precede
feed writes; each object is read back before completion. Retry an interrupted
promotion with **identical inputs**. The saved signed DB is reused. A different
selection cannot replace an active interrupted transaction. Ordinary backwards
promotion and conflicting immutable payloads are refused.

For explicitly approved rollback, dispatch the same Linux-only source/build inputs
with **`linux_rollback=true`**. This restores only that receipt's exact previous DB,
signature and head (or removes them if none existed), retaining package downloads.
Rollback does not downgrade installed clients. Retry an interrupted rollback with
the same rollback inputs. Recovery refuses feed bytes that differ from both saved
states, so it cannot overwrite a later publication. After completed rollback that
selection cannot be promoted again; select another accepted build.

**Remaining atomicity gap:** every R2 PUT is atomic for one object, but the Arch DB
and detached signature are two objects. A client crossing their replacement can
fail verification until retry; `latest.json` is written last but pacman does not
use it as a generation pointer. The current consumer cannot provide atomic
replacement of the pair. This path retains `DatabaseRequired` fail-closed behavior
and makes interruption recoverable; it does not claim multiobject atomicity or
change the consumer/infrastructure. A strict requirement for atomic DB/signature
visibility remains unmet by the existing protocol.

### Promoting an older main commit (#1040)

Main often moves on before a source has all three builds: a newer push cancels
an unfinished beta, so a commit that was main's head only briefly may lack one or
more platform builds. To promote such a commit, run **releases** on **main** with `source`
set to its full SHA and `build` empty:

1. The commit must be on main's history and must already have a macOS build. That
   lane signs on the M4 under separate rules; without it the run stops and says so.
2. Linux and Windows builds that are missing for that commit are started with the
   same `source` input on their release workflows. They check out exactly that
   commit, record it in their publication artifact, and are published to the **build
   archive only**: the catalog, `arch/builds/<n>` and `windows/builds/<n>`. The beta
   feeds keep their newer builds.
3. A promotion request is saved in `okilum/releases/requests/<sha>.json`. When the
   last missing build is published, publication starts the ordinary
   `releases build=<mac>` promotion. If nothing was missing, that happens at once.

No step waits on a runner, so publication and promotion keep their single lock. You
can also run the Linux or Windows release workflow by hand with `source` to fill the
catalog without promoting. A commit that already has its build for that platform is
not built again.

## Superseded main builds (#562)

A newer main push cancels the unfinished push build of an older commit (see
"Beta on every main push" above). Manual, pinned and archive builds are not
cancelled by a push.

Build workflows only upload private Actions artifacts and dispatch `release-publish`.
The publisher requires a successful trusted main run. Push and manual snapshots
can publish after main advances, but every feed's published build number is
checked under the shared publisher lock. A completion older than its feed is a
no-op. The platform publishers retain their independent rollback guards.
Failed/cancelled builds never publish.
Versions retain the source build's original
`5000 + run number`; the publication workflow's number is never used.

Forgejo concurrency is workflow-wide. Publication therefore runs in a separate,
serialized workflow with cancellation disabled. macOS, Windows and Arch
publications share the stable-promotion lock (`okilum-macos-release`): the
appcast, the per-source catalog, the #1040 promotion request and the beta objects
stable promotion copies are cross-platform state, and R2 has no compare-and-swap.
The AppImage beta touches none of it and holds its own `okilum-publish-appimage`
group (#3043), so it never waits for other platforms; publications of one platform
never overlap (`publication.publication_group`).
A main push during an already-started publication lets that short transaction
finish; the newer successful build follows it. Automatic cancellation cannot
interrupt public metadata writes. Existing feed-last/hash/signature checks remain;
this is not a claim of cross-object atomicity under a network failure or manual
cancellation. A publication error is visible in `release-publish`, separately from
the platform build status. Manual recovery can dispatch it with the source run ID
and platform; the same current-main/provenance checks still apply.


### Reserved publication runner

The `publish` label has a dedicated runner process with capacity 1. It must not
also advertise `light`, `ubuntu-latest`, or any PR/build label. Publication,
release mirroring, and scheduled/manual release selection use this slot; Windows
PR selection stays on `light`. Rust compilation stays on the build runners.

Provision this runner before deploying the workflows. Use its own service user,
registration, work directory and container resource slice (1 CPU / 2 GiB per
container; 2304 MiB slice ceiling), independently of the build pool. Disable its
runner cache: publication does not compile. Merely adding a label to an existing
capacity-1 build runner does not reserve a slot. Publication jobs keep their
concurrency groups (see above), feed locks and monotonic guards.

Verify the runner advertises only `publish`, then observe a main mirror and a
release publisher start while a build runner remains occupied. Record queue wait
and merge-to-feed separately; this removes PR queue starvation, not build time.

## Independent signed Windows Stable (#1688)

With a signed Windows build selected under v3 and exact-build
installation/feed/Restart/data checks satisfied, dispatch `releases.yml` on `main` with
`windows_only: true`, `build: "<Windows build>"`, and `source: "<full main SHA>"`.
Forgejo's dispatch API represents boolean inputs as strings (`"true"`). This selects
that Windows build, independently of the current Mac Stable build/source. Without
`source`, `windows_only` retains the legacy matching-Mac-build behavior.

The independent route verifies main ancestry, archived source/build, catalog sizes
and hashes, `signed=true` with signer fingerprint, Velopack package checksums and
monotonic Stable version before any write. It requires no compilation or signing.
`OKILUM_WINDOWS_STABLE_REQUIRE_SIGNED` remains `1`; the independent route also
rejects unsigned metadata if that variable is missing. Only Windows Stable package,
Setup.exe and feed plus an exact-identity promotion receipt change. Mac/Linux feeds,
tags, shared catalog Stable marker and notes remain unchanged. Failed publication
can retry the same pinned identity; a different metadata identity fails closed.
