# macOS update freshness (#1603)

## Current policy (#2467)

[Update modes](update-modes.md) supersedes the download-consent policy described in
the historical lifecycle below. Background mode downloads through the same custom
silent driver and stops at Ready; Ask/Off require an explicit Download. After
freshness, Okilum keeps Sparkle's Ready session open so the prepared installer
can apply on ordinary Quit (#3805) and Cancel can still use `Skip`. Restart now remains
optional and retains all signed freshness, replacement, editor/save and window
restore guards for an immediate relaunch. A refused termination after an already
clicked Restart retains its existing guarded retry/Quit path (#1651). Sparkle's
automatic installer remains disabled, because it bypasses Ready replies.

## Historical behavior and approved lifecycle

Automatic checks stay enabled. Downloads and installations use Sparkle's standard
user-driven flow. The manager explicitly approved this choice on 2026-10-23:
`SUAllowsAutomaticUpdates = false` prevents a previously persisted automatic-download
preference from taking the silent driver, which bypasses user-driver reply blocks.
No release channel, signing key, publication cadence or Stable feed is changed.

The production `TSUserDriver` in `crates/okilum-shell/src/updater/bridge.m` now:

1. Rechecks the appcast after download/extraction, before presenting Ready.
2. Rechecks again when either Restart button is chosen. Rust then protects all
   editors and persists UI state **after** the asynchronous check, before a
   separate guarded FFI entry point consumes the install continuation. Ordinary
   Quit uses this same post-verification Rust protection/persistence boundary;
   only after it succeeds can AppKit accept termination without relaunching.
3. Cancels ordinary AppKit termination during download/extraction/verification,
   and rechecks a prepared update on ordinary Quit when install-on-quit is armed.
   Other application delegate callbacks and existing termination refusal are
   forwarded unchanged.
   **Abnormal termination:** cooperative Quit runs the Rust editor guard before
   Sparkle may replace the bundle. A crash, `kill`, force-quit, or logout that ends
   the process without that guard can still let Sparkle install the prepared update
   because the prepared installer observes process exit. Unsaved in-memory editor
   buffers are not guaranteed to reach disk in that
   case; recovery depends on the same draft/autosave paths Okilum already uses for
   unexpected shutdown, not on the updater. Users who must not update until edits
   are safe should keep the app open and resolve the Ready state explicitly.
4. Cancels a superseded prepared installer using its public
   `SPUUserUpdateChoiceSkip` reply, waits for `didFinishUpdateCycleForUpdateCheck`,
   then starts a new Sparkle check synchronously inside that completion callback,
   preserving foreground/background context. The explicit Install intent
   continues for ordinary updates; informational, major and failed-feed-signature
   prompts are not automatically accepted. Ready-stage Skip cancels without
   recording a user version skip. An installer inherited from an older build
   enters the same hook through the Installing-stage user-driver callback.
5. Cancels installation and reports an error if freshness cannot be established,
   the selected channel changes during verification, the eligible feed regresses,
   or the final editor guard refuses. It never deletes Sparkle caches or changes
   source notes. Quit while install-on-quit is armed but the feed is superseded
   cancels the staged build, downloads the newest eligible update in the
   background, and re-arms install-on-quit for that build before Quit completes.

The freshness probe is a controlled **metadata-only** `SPUUpdater`, not another
installer. Its temporary bundle has a distinct installation identity but uses
Sparkle's supported `SUDefaultsDomain` to share the source's actual selection
preferences, including skips and phased rollout group. This includes the first
assignment of a rollout group; no private preference-key copying or independent
random group is involved. The current cycle's `state.userInitiated` determines
the check type: foreground `checkForUpdates` with a metadata driver that always
replies Dismiss, or background `checkForUpdateInformation`. Replacement cycles
keep the same foreground/background context. Manual inline probes retain their
normal background skip/rollout semantics.

The probe copies the source version/security configuration, effective feed URL,
HTTP headers and allowed channels. A framework symlink preserves the actual
Sparkle executable/locale inputs to delta eligibility. Sparkle owns OS/channel,
skip/phase, version and delta selection and signature validation. There is no XML
picker or `bestValidUpdateInAppcast` override. Only the requested check type is
permitted, the metadata driver never accepts a download, and the transient
updater is released on completion so it retains no second scheduler. A separate
installation identity is necessary because probing the installation updater can
resume retained N instead of fetching the feed.

All Sparkle calls, reply blocks, continuation ownership and AppKit termination
requests run on the main thread. Cancellation precedes a new cycle; callbacks from
a dismissed driver are rejected by a generation token. Freshness is bounded to
the last successful appcast fetch, not a guarantee about publication after it.

## Evidence and incident uncertainty

The full rewritten [issue #1603](https://git.oklabs.uk/BeFeast/okilum/issues/1603)
was read through the Forgejo API on 2026-10-23. The reported screenshot shows
15878 offering 15910 when 15910 was current; that establishes discovery at that
moment, not the version actually installed.

The pinned Sparkle 2.10.0 source, tag commit
`eef1a539a373c1f1a320624b1130fc5de7b2e100`, establishes the mechanism:

- [SPUUpdater.m](https://github.com/sparkle-project/Sparkle/blob/2.10.0/Sparkle/SPUUpdater.m)
  resumes an existing installer/download before fetching the feed, including
  information-only probing on that same updater.
- [SPUBasicUpdateDriver.m](https://github.com/sparkle-project/Sparkle/blob/2.10.0/Sparkle/SPUBasicUpdateDriver.m)
  bypasses `shouldProceedWithUpdate` when resuming.
- [SPUAutomaticUpdateDriver.m](https://github.com/sparkle-project/Sparkle/blob/2.10.0/Sparkle/SPUAutomaticUpdateDriver.m)
  bypasses the user driver's Ready reply; its delegate notification cannot cancel
  install-on-quit. This is why the approved user-driven mode is necessary.
- [SPUUserDriver.h](https://github.com/sparkle-project/Sparkle/blob/2.10.0/Sparkle/SPUUserDriver.h)
  defines the supported cancellation reply used by this implementation.

The read-only search of retained evidence under `/home/god/work/qa-evidence` and
`/home/god/.cache/okilum-qa` found no incident client installation trace. The six
October 10 native-log examples in `1155/s/native-formats/macos-log-show.ndjson`
are unrelated. Release logs prove publication, not the client-installed archive.
Oleg's specific root cause remains a hypothesis supported by this source path;
there is no claim of a reproduced incident on his Mac.

## Hosted replacement stall after #1605

The retained hosted run `40082795045` reached `prepared 2`, published the changed
feed, fetched the appcast again, and reached `dismiss 2`. The installed bundle
remained 1 with no relaunch receipt. This excludes absence of the GUI/download
callbacks; it does not retrospectively verify the original client incident.

Pinned Sparkle 2.10.0 `SPUUpdater.m` explains the deterministic scheduler conflict:

- Its driver completion clears `_driver` and `sessionInProgress`, then calls
  `didFinishUpdateCycleForUpdateCheck:error:` (lines 868–888).
- After that delegate returns, it schedules the next automatic check unless the
  delegate has already started a session. Interval discovery immediately sets
  `sessionInProgress = YES` before its asynchronous installer-info probe
  (lines 502–549).
- Both public foreground and background check methods return without checking
  when that flag is already set (lines 664–667 and 713–716).

The bridge previously dispatched the replacement check onto the main queue from
cycle completion. That dispatch ran after scheduling had reserved the session,
so Sparkle ignored it. Start the replacement directly in the public completion
callback instead: Sparkle has already finished driver cleanup, and its explicit
post-delegate session check then suppresses the competing scheduler. Cancellation
still uses Ready-stage Skip; no restart is initiated from its reply block.
Automatic checks remain enabled. No timer delay or timeout increase is needed.

The hosted delegate asserts that replacement has claimed a session before cycle
completion returns, and traces that boundary. Existing signed archive, actual
N→N+2 installation/relaunch, unchanged-feed, foreground/background eligibility
and post-verification editor-guard cases remain mandatory. Static source evidence
establishes the conflict; hosted CI on the fix head is still required to establish
successful installation and detect any subsequent lifecycle failure.

### Ordinary Quit modal-loop stall

Hosted run `40084047136` on `1ed6e809` passed `newest`, `background-newest`,
`background-phase-unchanged` and `restart-newest`, then timed out in `quit-newest`.
The Quit trace reached `verified-ready 2`, published N+2, and reported verification
starting, but made no subsequent appcast request and never reached the editor
guard. Evidence is retained under `~/work/qa-evidence/1634/quit-newest/`.
The installed-bundle snapshot was taken after the fixture terminated the timed-out
process; its version 2 is not evidence that installation preceded the timeout.

The fixture requests ordinary Quit from the real Sparkle callback on the main
queue. Our delegate returned `NSTerminateLater` while requesting asynchronous
freshness. Apple's [termination contract](https://developer.apple.com/documentation/appkit/nsapplication/terminatereply/terminatelater)
states that this runs a nested `NSModalPanelRunLoopMode` loop until the app replies.
It cannot drain pending blocks from the main queue whose callback is still inside
`terminate:`. Verification and the default-mode editor-guard timer therefore
cannot complete; this is independent of the replacement scheduling fix above.

Return `NSTerminateCancel` for the first Quit instead, so the initiating callback
can unwind. After fresh verification and the Rust editor guard succeed, reissue
ordinary Quit with a one-use approval. The original application delegate still
makes the final decision, including refusal or its own deferred reply. Guard
refusal and supersession keep the app open without arming that approval. This
does not use Sparkle's Restart/relaunch continuation. Hosted Quit cases assert
that the first Quit returns, the guard precedes the original delegate's decision,
and the real N+2 installation occurs without a relaunch receipt.

## Hosted regression

`scripts/ci/sparkle-freshness/run.py` builds an isolated AppKit host including the
**production bridge**, and uses the pinned, unpatched Sparkle framework. The
fixture creates ephemeral Ed25519 keys with CryptoKit, signs actual update ZIPs
and appcasts with the official `sign_update`, and updates throwaway app bundles.
No production credentials, test-feed override in the product, validation bypass,
M4 access or local test execution is needed.

The host automates standard UI choices, not version selection or Sparkle state.
After actual N=2 download/extraction it publishes a signed feed containing N+2=4.
The test asserts the real callback ran, N was rejected at readiness, the new
archive was downloaded, and the installed bundle plus relaunch receipt are 4.
An unchanged-feed control must install 2 with the same hook. Additional cases
cover a feed changing while Ready is displayed, ordinary Quit, Quit during
extraction, stable-only selection, a rejected archive signature, an older eligible
feed, malformed feed, and post-verification refusal for both Restart and ordinary
Quit. The host links the same Rust final-guard coordinator as production and
changes a file-backed editor after verification; accepting Quit/Restart must
protect that new revision, while refusal must leave the app installed at 1.
A separate hosted GPUI regression calls the production protection binding with
an actual Reader editor: it verifies the latest edit is saved before commit and
that a real recovery-directory failure invokes refusal instead of commit.

Eligibility fixtures compare the actual source updater selection and the
production probe's version and payload URL under foreground/background phased,
minor-skip and major-skip contexts, a custom defaults domain, OS filtering and
delta selection. They assert metadata checks download no archive. Foreground
phased unchanged-feed and background phased unchanged-install controls ensure
that valid N is neither rejected nor replaced by an ineligible newer version.

The normal GitHub-hosted macOS PR lane invokes this fixture from
`scripts/ci/check-macos.sh` and uploads logs, callback traces and feed requests.
Corporate/local runners do not execute it. These tests require a hosted CI result
before merge; writing the test is not evidence that it passed.

## Beta cadence recommendation (proposal only)

Recommend latest-wins coalescing of Mac beta publication to at most one per
30 minutes during the every-merge window, ending 2026-10-26 06:00 Israel
(`2026-10-26T04:00:00Z`, after the daylight-saving transition). An explicit manual
urgent bypass should record the tester-blocking reason. Coalesce pending heads
before building; do not interrupt signed publication or publish older heads later.

This reduces redundant downloads/relaunches and signing-runner pressure, at the
cost of up to 30 minutes of ordinary delivery latency. It does not replace the
freshness fix. No cadence/workflow policy change is implemented here; manager
direction is still required for that separate proposal.


## UI ownership (#1649)

Both the installation updater and isolated freshness probe implement the public
Sparkle 2.10 `SPUUserDriver` protocol without inheriting from the standard driver.
Sparkle owns eligibility, signature verification, extraction and installation;
Okilum's existing Rust About status row owns presentation and user intent.
Automatic checks continue, but do not authorize downloads. About Install grants
one download intent, carried forward only for a freshness-driven replacement.
Progress, preparation, Ready/Restart now, cancellation and errors stay inline.
Information-only/major upgrades and failed signing status fail closed with an
inline explanation rather than falling back to a standard window.

Cancel uses Sparkle's check/download cancellation or Ready `Skip` continuation.
Before consuming it, the driver invalidates asynchronous verification generations,
clears restart/replacement/quit authorization and revokes the Rust guard request.
Extraction has no public cancellation continuation: Cancel is unavailable until
Ready. Ready cancellation also works while freshness is pending and prevents
implicit installation on later Quit. The #1634 cycle-completion replacement
ordering and nonmodal ordinary Quit handoff remain unchanged.

The hosted Mac fixture now intercepts public AppKit window ordering throughout
all real update/probe lifecycles. Before arming it, a real standard Sparkle check
must open a detectable window; a missing positive control fails the run. It adds
check/download/Ready/in-flight-freshness cancellation followed by ordinary Quit,
and automatic-discovery-without-download controls. Existing real N→N+2 Restart,
Quit, unchanged feed, bad signature, eligibility and post-verification editor
refusal scenarios remain required. These are authored regressions; hosted CI
must prove runtime behavior on the new head before merge.


### Refused or delayed termination (#1651 review)

After consuming Ready/Install, Sparkle can report that the application is still
running and provide `retryTerminatingApplication`. The custom driver copies that
public reusable callback and reports an actionable retry state to About with the
completed preparation progress intact. It never retries automatically. A new
Restart now click rechecks signed freshness and runs the current Rust editor/save
and UI persistence guards before invoking Sparkle's callback. A single approval
then reaches the original AppKit delegate, whose refusal or deferred reply still
owns the final decision. Ordinary Quit while retry is available takes the same
verification/guard path. Freshness or editor refusal keeps About actionable with
the error and revokes any pending Quit intent.

Dismissal, safe-stage Cancel and application termination clear retained callbacks,
pending guards and one-use termination approval. Once Install has been consumed,
Sparkle exposes a retry callback but no cancellation continuation; About does not
claim a cancellation it cannot perform. Existing pre-install cancellation controls
continue to require no install after subsequent Quit.

Hosted regressions add real signed newest-archive installations where the original
application delegate first returns `NSTerminateCancel` or `NSTerminateLater` with
an eventual NO reply, then accepts an explicit About retry. Assertions cover the
shared Rust About action projection, a second fresh feed check and protection of
an edit made after retry verification, exactly two original-delegate decisions,
relaunch at N+2, and the existing no-window detector with its standard-driver
positive control. A retry-specific editor-refusal control must leave version 1
running with About retry still enabled. The existing cancellation cases additionally
assert no retained retry, readiness, guard request or termination approval after
Cancel. A GPUI regression draws and clicks the actual restored About action.
These checks require normal hosted CI; they were not executed locally.


## Older source behind a higher build number (#3769)

A local Sprint build takes the next number above the published appcast. A
hosted beta whose build number (`5000 + run number`) was reserved earlier, for
an older main commit, can publish after that Sprint with a higher number, and
Sparkle would then install older code over the newer Sprint build.

The publisher cannot see what Sprint installed on a particular Mac, and
refusing every superseded beta at publication would starve the beta channel
while main keeps moving (`publication.snapshot_run`). So the installed build
decides. Sprint writes `OkilumSourceAncestors` into `Info.plist`: the
first-parent main commits its source contains, newest 256, excluding the
source itself. The bridge refuses an appcast item whose `okilum:source` is in
that list:

- at discovery, through Sparkle's public `shouldProceedWithUpdate`
  delegate method: the item is not offered or downloaded, and About reports
  up to date (`OkilumUpdate/8` maps to the no-update path);
- at Ready/Restart/Quit verification (`TSCheckFreshness`), because Sparkle
  resumes an installer inherited from an earlier build without asking
  `shouldProceedWithUpdate`. The prepared installer is cancelled with Skip.

Builds without the key (hosted betas, whose feed order the publisher already
keeps monotonic) and items without `okilum:source` behave as before. A beta
of the same commit, or of a main commit newer than the Sprint's fork point,
still installs. Sparkle owns all other selection.

Hosted regressions: `older-source` installs version 1 with the fixture commit
in its ancestry and offers version 2 built from it (uppercase, padded, to
exercise normalization): no offer, no archive request, `report 0`, version 1
still installed. `newer-source` is the positive control with a source outside
the ancestry: the same lifecycle as `unchanged` installs version 2.

## One run before install (#3797)

macOS checks a published, notarized build before its first instruction. On an
M4 this held the first launch after an update for 1.1–1.4 s. At verified Ready
the bridge starts the unpacked update once with `--build-info`, so that wait
passes while the person still works in the old version. The run needs the running
app's designated requirement and the selected build's code hash and version, all
checked on the suspended process. It gets its own
state directory and none of the parent's `OKILUM_` variables. Two unpacked builds
of the same version, or an entry that cannot be read, are ambiguous: nothing runs. The update shares a process
group with a small guard that kills the group when Okilum closes its pipe or
exits, so cancel, a new cycle, Quit and a crash all end the run without waiting.
Its folder `okilum-update-warm-…` holds a lock for as long as Okilum looks after the
run. If Okilum ended first, the next start or the next run removes the folder; it
never follows links, crosses to another volume or touches a locked folder or one of
any other name. A folder without a lock must be a day old (#4504).

Hosted regressions: `warm-run` requires exactly one such run of version 2 before
Restart, then installs it; its negative control removes the call. Every other
scenario requires that no update ran: their ad-hoc signatures do not satisfy the
requirement. `scripts/ci/sparkle-warm-run.py` holds the
process at fixed points and checks each outcome by process id: a trusted run, a
foreign signature, two matching builds, a build replaced after selection, cancel during the spawn and during the
check, a stalled update, and Okilum exiting around a stalled or suspended one.
The delay itself needs a notarized build and is not measured there.
