# Dev builds

A dev build is a branch or commit built on the machine that will run it, when a
fix has to be seen now (#2589). It replaces the installed Okilum: same app, same
state, same Sync. It gets a build number one above every published build, so the
updater never puts an older beta over it, and the next newer beta replaces it.
Local builds skip notarization, package upload and feed updates. Maestro can
publish just the What's new sidecar for an installed build. Windows comes later.

## Mac: `okilum-sprint.sh <branch>`

Run it in Terminal on an Apple Silicon Mac, from the one Okilum checkout
(`~/Developer/personal/okilum`, origin = Forgejo SSH; the Mac cannot reach
`https://git.oklabs.uk`):

```bash
cd ~/Developer/personal/okilum && git fetch origin main && bash <(git show origin/main:scripts/dev/okilum-sprint.sh) <branch>
```

What it does:

1. Fetches the branch in that checkout and builds in its git worktree
   `~/Developer/worktrees/okilum/sprint/src`, with the warm Cargo target in
   `…/sprint/target` (`OKILUM_CHECKOUT` and `OKILUM_SPRINT_HOME` move them). No
   separate clone: an old `~/Developer/personal/okilum-sprint` clone is removed
   after its cache is moved. Local changes in the worktree stop the script.
2. **Build number:** one above the newest of the appcast, installed bundle,
   and last local reservation. Without the feed, set `OKILUM_SPRINT_BUILD`
   to a number above them. Sprint records the reservation under its build lock.
   A hosted beta already in flight for an older main commit can still finish
   later with a higher number (#3769). Sprint therefore writes the main
   commits the build contains (`OkilumSourceAncestors`, first-parent, newest
   256) into `Info.plist`, and the app refuses an update whose
   `okilum:source` is one of them. A beta of the same commit or of a newer
   main commit still replaces the Sprint build.
3. Waits for the shared Mac heavy-build lock, then builds the `sprint` profile
   at normal priority, adds the Sync helper, the New draft shortcut helper with
   its LaunchAgent plist (#3473) and the pinned Syncthing
   runtime, and signs with the local Developer ID (`OKILUM_SIGNING_IDENTITY`).
   If the staged bundle lacks the shortcut helper or its plist, Sprint fails
   before it touches the installed app. Branches from before the helper crate
   build without it.
   It does not notarize. When `machine-lease` is available, Sprint queues this
   phase with `machine-lease build` and releases both the machine queue and the
   heavy-build lock before waiting to install. Call Sprint directly as shown
   above. Existing outer `machine-lease build ... -- bash ...` wrappers still
   work and hold the queue until Sprint exits. Remove that wrapper to release
   the queue as soon as the build finishes. `OKILUM_SPRINT_BUILD_MINUTES` sets
   the queue's estimated build duration (default 10 minutes).
4. Closes Okilum and replaces `~/Applications/Okilum.app` (Oleg 15.11),
   creating `~/Applications` when it is missing. An account without admin
   rights can neither replace `/Applications/Okilum.app` nor let Sparkle update
   it there (28.11). An account that can still replace a complete
   `/Applications/Okilum.app` left by earlier Sprints keeps updating that copy
   in place (until `~/Applications/Okilum.app` exists), so Sync and the running
   instance never split across two copies. Otherwise the old copy is only
   unregistered from LaunchServices; a few seconds after launch the app moves
   Sync to its new location by itself once the old helper file is gone and no
   helper runs (same signing identity; device identity, peers and vaults
   kept). A copy whose helper still exists keeps Sync, with a warning.
   By default (`OKILUM_SPRINT_IDLE_NEEDED=0`), a ready build asks an open
   Okilum to quit immediately, including when the Mac is in use. The Sprint
   opens it again with `open -g` on every way out, using whichever bundle is
   installed by then. A closed Okilum stays closed after replacement.
   With `OKILUM_SPRINT_NO_LAUNCH=1` an open Okilum is never closed.
   Callers can set a positive `OKILUM_SPRINT_IDLE_NEEDED` in seconds to require
   Mac input idle. In that mode the Sprint waits up to 2 min
   (`OKILUM_SPRINT_IDLE_WAIT`) and checks AppKit foreground identity and
   `HIDIdleTime` before Quit, SIGTERM and replacement. Unknown or timed-out
   probes defer the install when this mode is enabled.
   First Quit, then up to 60 s for Okilum to quit by itself: «User canceled.
   (-128)» is not a refusal, because Okilum cancels the first Quit while its
   updater/editor guard runs and then quits by itself. Then SIGTERM, which
   saves like Quit. Signals go only to the processes found at the start (pid,
   start time, exact installed `Okilum.app` executable, your uid),
   checked again right before the signal. **No SIGKILL:** if Okilum is still
   open 30 s after SIGTERM, it keeps running. If an enabled idle check blocks the install or Okilum stays open, the build
   is kept and the Sprint exits 75 with `Sprint DEFERRED` and no report. On retry Sprint reuses the
   signed staging bundle after checking the reserved build number, source
   commit, update feed, Sparkle public key, shortcut helper files, and bundle signature. A new
   source commit discards the staged build and compiles again. So does an
   installed build number that is not below the staged one, for example after
   Sparkle installed an update between the two runs (#4297).
   If a Sparkle installer was seen during the run, Sprint gives it up to 120 s
   after Okilum quits to finish and leave a bundle with a valid signature. If
   that check times out, Sprint exits 75. With no installer active during the
   run, Sprint can repair a bundle with a broken signature. If Sparkle finishes
   an update during the run, the Sprint build can still replace that
   higher-numbered beta. If the guard
   blocks replacement after Sprint closed Okilum, the current app opens again.
   If replacement or startup
   verification fails, Sprint restores the bundle installed immediately before
   the swap from the adjacent `.noindex` directory.
   With `OKILUM_SPRINT_WAIT_FOR_CLOSE=1` the Sprint does not exit 75 at this
   point. It releases the build queue as usual, prints `Sprint waiting: build N
   source SHA is ready` if Okilum is open, and waits without a time limit until
   replacement is safe. With a positive idle threshold it checks every
   second for Okilum to close or the Mac to reach the configured idle time. A prepared Sparkle update installs
   first. If something still blocks the swap after the Sprint closed Okilum,
   Okilum opens again once no Sparkle installer runs, and the Sprint sends no
   further Quit for 30 minutes. The Sprint holds both locks while it waits;
   another Sprint exits 75 without a report. To replace the waiting build with
   a newer one, send SIGTERM to the pid in `build.lock/owner`: the Sprint exits
   143, files no report and leaves the installed app as it is. If a Sparkle
   installer runs at that moment, the Sprint waits up to 10 minutes for it
   before it opens an Okilum that it closed.
   The old bundle's Sync helper
   (`okilum-sync-supervisor`, a launchd agent that outlives the app) gets
   SIGTERM, never SIGKILL, and `launchctl kickstart` starts it from the new
   bundle; a failed kickstart is logged as a warning with its exit code. This
   is the last step, after the startup gate (7) confirmed or deferred the
   launch: a failed check restores the previous bundle, whose helper was then
   never touched. Nothing in this step fails the Sprint. Sprint finds that helper by the kernel's path of its
   program (`proc_pidpath`), because `ps` shows a launchd agent only as
   `Contents/MacOS/okilum-sync-supervisor`. A helper that still runs from the
   kept `previous-Okilum.app` counts too; one of another installed copy does not.
   Sprint notes the helper before it asks Okilum to quit and again before the
   swap, because a prepared Sparkle update can replace the bundle in between.
   The log then names the helper that runs from the new bundle, or says
   `unknown` when the process could not be identified. Sprint also restarts a
   running New draft shortcut helper (`okilum-draft-shortcut`) once the launch
   outcome is settled and the installed bundle provides the helper. It uses the
   existing launchd registration, preserving the shortcut setting and approval.
5. **One registered app:** the staged and previous bundles live in
   `staging.noindex`, which Spotlight does not index, and are unregistered from
   LaunchServices. Any other registered `com.befeast.okilum` bundle (copies left
   by older versions of this script, a mounted DMG) is unregistered as well, so
   SMAppService and the Sync helper resolve to the installed `Okilum.app`.
   Unregistering deletes nothing.
6. **Locks:** Sprint holds `build.lock` for the worktree and `target.lock` for
   the app continuously from before the build through the install or deferral.
   Each owner record stores the pid and start time. If that process
   is gone (crash, closed Terminal, reboot), the next run removes the lock. A
   lock without an owner, left by an older version of the script, is removed
   once it is 2 hours old. The same check applies to the old clone's lock.
7. **Startup gate.** Sprint assesses the installed bundle with
   `spctl --assess --type execute`, then executes the installed binary with
   `--build-info` from temporary state. Both are headless, and Sprint logs
   their outcomes and durations. It
   then checks for at least 600 s of HID idle and acquires a focus
   `machine-lease`. Under that lease, Sprint prewarms AppKit in the signed
   binary with activation prohibited and no window or event loop. It rechecks
   HID idle before the AppKit prewarm and before each of two launches.
   Each uses a fresh temporary home, `OKILUM_STATE_DIR`, and a synthetic
   saved Reader session. Sprint launches the installed executable directly
   and terminates only the process it started. It reports
   `reader_first_paint`, the `ui_scale` first frame, and wall time to observing
   both diagnostics. The receipt uses the later in-process timing per launch
   (`start <first>/<repeat> ms`). If either launch exceeds the limit
   (including observed wall time), the receipt says `START SLOW`. The limit
   defaults to 300 ms and can be set with `OKILUM_SPRINT_MAX_START_MS`.
   An unavailable, refused, busy, or interrupted screen lease defers
   confirmation and keeps the install. A completed probe that reports failure
   triggers rollback to the immediately previous bundle. The install receipt
   carries the result into m4tick's decisions log. Only `START OK` qualifies for a try notice.
   Gatekeeper cache reuse on a normal LaunchServices launch requires separate
   unified-log verification.

### Shared slot for local Mac builds

On the same Mac account, wrap every other project's heavy build (including
local OK Player builds) with the same helper from an up-to-date Okilum
checkout. For example, from the OK Player repository:

```bash
python3 "$OKILUM_CHECKOUT/scripts/dev/mac-heavy-build.py" \
  --project ok-player --label "OK Player macOS preview" run -- \
  bash scripts/build-macos-preview.sh
```

Set `OKILUM_CHECKOUT` to the local Okilum checkout. This wraps only local Mac
builds. Use the same wrapper for direct `swift build`, `swift test`, and
`xcodebuild` commands on that Mac. It waits on the exclusive
`~/Library/Application Support/oklabs/mac-heavy-build.lock` file held by Sprint.
Keep that file in place. The kernel releases the lock when its holders exit.
Unwrapped commands are outside this serialization. Start and end events append
to `~/Library/Application Support/oklabs/machine-activity.jsonl`. Each row has
`ts` (UTC), `project`, `kind: "build"`, `state: "start" | "end"`, and `label`.

Output goes to `…/sprint/stages.log`, compiler output to `build.log`. On failure
the existing report flow runs: diagnostics are filed through the feedback
endpoint and kept in `~/Library/Logs/OkilumSprint/last-sprint-report.txt`.

A failed build exits non-zero and its last line is `Sprint FAILED at stage
<stage> (exit N)`. The script already writes `stages.log` itself, so there is no
need to pipe it. If you do pipe it into `tee`, the shell reports `tee`'s status
(0), not the build's (13.11: a failed assemble-sign looked like exit 0). Print
the build's own status; macOS Terminal runs zsh, which numbers `pipestatus` from 1:

```bash
cd ~/Developer/personal/okilum && git fetch origin main && bash <(git show origin/main:scripts/dev/okilum-sprint.sh) <branch> 2>&1 | tee ~/sprint-run.log; echo "Sprint exit: ${pipestatus[1]}"
```

In bash the same value is `${PIPESTATUS[0]}`.

### What's new for local deliveries

The binary embeds Git titles at build time. Manual builds and m4tick use the
installed Mac source as the comparison base when it is available in the checkout.
What's new shows the embedded titles with **From commit history** when it cannot
load the public sidecar.

m4tick publishes notes from Maestro after seeing the successful Sprint receipt.
For a manual install outside the cadence logs, run the same publisher on the
release host, from the Okilum checkout:

```bash
python3 scripts/dev/publish-install-notes.py macos \
  --build "$build" --source "$source" \
  --previous-build "$previous_build" --previous-source "$previous_source"
```

The publisher uses the preconfigured release-store environment or the Maestro
Infisical reference `services/prod/okilum`. The managed idunn AppImage delivery
uses notes published by the release job before it exposes the signed beta
descriptor. For a manually installed AppImage, use `linux-appimage` with its
installed build and source. Publication can be retried independently of installs.

The script from main also builds branches older than
`okilum-macos-bundle-tools` (#2880): there it uses the old `bundled_plist` and
`macos_app_icon` examples, which produce the same bytes.

Status: the 05.11 changes (computed build number, `.noindex` staging,
LaunchServices cleanup, stale lock) are covered by `scripts/ci/test_dev_builds.py`
on Linux. They have not run on a Mac yet. No agent runs this script over ssh.

## Linux: `okilum-dev-linux.sh <branch|commit>`

Run it on the Linux machine itself, from your Okilum checkout:

```bash
cd ~/path/to/okilum && git fetch origin main && bash <(git show origin/main:scripts/dev/okilum-dev-linux.sh) <branch-or-commit>
```

1. **One repository:** it fetches in the checkout it is run from (or
   `OKILUM_CHECKOUT`) and builds in a git worktree of it,
   `~/.cache/okilum-dev/src`. Only without any checkout does it clone one into
   `~/.cache/okilum-dev/repo` (`OKILUM_DEV_REPO`, default
   `https://git.oklabs.uk/BeFeast/okilum.git`). The checkout's origin must be
   BeFeast/okilum.
2. A branch, or a commit on any origin branch, is checked out in the worktree.
   The warm Cargo target is `~/.cache/okilum-dev/target`; `OKILUM_DEV_HOME` moves
   worktree, target and logs. Cargo never prunes it, so once it passes
   `OKILUM_DEV_TARGET_CAP_GIB` (default 30) GiB the next build starts it fresh.
   Inside a `build-slot` run the slot's target is used instead and the slot
   bounds it. Local changes in the worktree stop the script,
   and so does a ref whose `scripts/appimage/build.sh` predates `OKILUM_LOCAL_DEV`
   (merge main into it).
3. **Build number:** one above the newest build in
   `https://updates.befeast.com/okilum/linux/{beta,stable}/latest.json`, or
   `OKILUM_DEV_BUILD`.
4. Builds with `OKILUM_LOCAL_DEV=1 scripts/appimage/build.sh`: the same AppImage
   steps as CI, minus the Ubuntu 22.04 base check, linuxdeploy stripping and the
   CI provenance record. The profile is `release` (`OKILUM_DEV_PROFILE` changes it).
   The AppImage carries this machine's libraries, so it is for this machine,
   not for testers.
5. **Install:** `~/.local/share/okilum/Okilum.AppImage` is replaced by a rename
   while Okilum's own install and update locks are held. An update that the
   running app has staged or is applying is never overwritten. The previous
   file stays as `Okilum.AppImage.previous`. To go back:
   `mv -f ~/.local/share/okilum/Okilum.AppImage.previous ~/.local/share/okilum/Okilum.AppImage`.
6. **Restart:** Okilum windows are found by `/proc/<pid>/exe` (an `okilum`
   executable) holding the single-instance lock, never by command line, so
   `okilum sync serve` is left alone. The window gets SIGTERM (Okilum saves and
   exits) and up to 30 s to quit; it is never killed. The new build then starts
   with the old window's environment, minus the AppImage runtime variables, so
   this also works over ssh. `--no-restart` skips this step.

Exit status: `0` installed (and restarted if Okilum was running), `1` failed
(nothing installed; a window that was quit is started again), `3` installed, but
Okilum did not quit and keeps the old build until it is reopened. Logs: the last
20 runs in `~/.cache/okilum-dev/logs`.

Needs Rust, git, curl, python3, gpg and gpgv, flock (util-linux), readelf
(binutils) and the system libraries gpui builds against (Wayland, xkbcommon,
fontconfig, freetype, xcb, Vulkan).

## Linux beta auto-install with a 15-second countdown

The desktop installs a verified beta automatically when Okilum is closed.
When Okilum is open and the screen is unlocked, the update normally shows a
15-second countdown before closing Okilum and installing. Cancel defers the
update for 1 hour. The script installs the hosted Linux beta that CI publishes for every main push
(`https://updates.befeast.com/okilum/linux/beta/latest.json`). A systemd user
timer runs it 2.5 min after the previous run ends, in the graphical session.

One run:

1. **Feed:** reads the signed beta descriptor and checks it the way the in-app
   AppImage updater does (`crates/okilum-appimage/src/lib.rs`): gpgv against
   the pinned release key (fingerprint and key are copies of the crate's,
   `scripts/ci/test_beta_deliver.py` keeps them equal), every descriptor field,
   the payload signature, size and sha256, and the signed provenance (source,
   build, version, sha256). Stops if the managed AppImage already holds that
   build or a newer one (the `.appimage-build` record, or the same bytes).
2. **Offer:** if the managed Okilum is open and the screen is unlocked, show a
   top-right GTK4 layer-shell card with a live 15-second countdown, «Отменить»,
   and «Поставить сейчас». The card leaves keyboard focus where it is. Without a
   click, installation starts automatically when the 15-second countdown ends.
   «Отменить» defers that build for 1 hour (`OKILUM_DELIVER_DEFER_SECONDS`,
   default `3600`, capped at `mtime + defer_seconds`) under
   `~/.local/state/okilum-deliver` — including while the screen is locked — until
   the hour expires or Okilum closes. A newer build can still be offered on the
   next check. If the screen is locked (Hyprland `ext-session-lock` via
   `hyprctl -j monitors`, systemd-logind `LockedHint`, or a running Wayland
   locker), installation starts immediately with no prompt window and no
   countdown. The lock is checked again after the download, just before Okilum
   would be quit: if the screen was unlocked meanwhile, the normal card with its
   countdown is shown first. If Okilum closes while the card is open, the card closes and
   installation starts. If the prompt fails to spawn, crashes, has no Wayland
   compositor, or misses its parent-side deadlines (10 s to show, countdown + 15 s
   to complete), delivery terminates any hung overlay, logs the concrete reason,
   and installs immediately.
3. **Download** and verify the payload in `~/.cache/okilum-deliver/<build>`
   before quitting Okilum. After an update fails, the same card offers
   «Отменить» or «Повторить» with a bounded 60 s timeout so a neglected error
   card never holds `run.lock` indefinitely. Diagnostic details go to the
   delivery log.
4. **Quit:** after the countdown expires, «Поставить сейчас» is clicked, when
   the screen is locked, or after a prompt failure/timeout fallback, resolve the
   managed windows again and pin their uid, executable and start time by pidfd.
   SIGTERM runs Okilum's normal Quit path, which saves editors and clears the
   launch marker. If a window stays open after 30 s, delivery stops and leaves
   it running. If Okilum was already closed, the script skips the prompt and
   installs without reopening it.
5. **Install** with the updater's transaction: Okilum's install and update
   locks (an update the app has staged or is applying is never overwritten).
   Under both locks the installed build is checked again: the script never
   installs a build at or below the installed one, and reopens Okilum
   unchanged instead. Then a `.okilum-update-*` stage beside the AppImage with
   `previous.AppImage`, `expected.json` and `apply.log`, the build record and
   a rename. Old stages are pruned like the updater does (the newest
   completed and the newest interrupted one are kept). The new build is
   always a new file renamed into place; the running file is never written
   to or truncated. Other processes started from the same AppImage (QA
   instances with their own `OKILUM_STATE_DIR`, `okilum sync serve`) are not
   quit. They keep running the old build from the old inode, which stays
   alive while their AppImage runtime holds it open, even after
   `previous.AppImage` is pruned.
6. **Reopen** (only after delivery quits Okilum) in its own unit in `app-graphical.slice`
   (`systemd-run --user`, as uwsm launchers do, with `ExitType=cgroup` so a
   later in-app Restart now does not kill its own update helper together
   with the unit, #3077), with
   `OKILUM_APPIMAGE_UPDATE_RECEIPT` set to the stage, so the new build itself
   confirms that it started. Only the update lock is held meanwhile, as in the
   updater's APPLY helper. If the build exits before confirming, the previous
   AppImage is put back and reopened; after two failures that build is skipped
   and the next one is tried.

Log, one line per action: `~/.local/state/okilum-deliver.log`, for example
`installed build 7760 source fc5a8fc9d · beta published 10:52:43 · seen 10:59:01 · quit TERM · installed 11:00:02 · running 11:00:03 (start confirmed by the app, …)`.
Each check also writes `~/.local/state/okilum-deliver/last-check.json` (feed
build, installed build, time). `~/.local/state/okilum-deliver/hold` makes betas
wait while a shared local build with unmerged fixes is installed: line one is a
deadline with an offset, at most 7 days from the last write. The Mac has no
such hold: every Sprint build keeps the update feed (#4179), so a newer beta can
replace a shared build at Quit; build and install the shared build again then.
`okilum-beta-deliver --check` prints the feed
and installed build and changes nothing.

The old `OKILUM_DELIVER_ASSUME_USER_ABSENT` environment variable and
`--assume-user-absent` option are ignored. The timer schedules its next check
after the service ends. The script holds an exclusive run lock while the
prompt is open, so manual runs exit without opening a second card.

Install as the desktop user from a checkout or copies of these three files.
Remove the obsolete drop-in if it was installed:

```bash
install -Dm755 scripts/dev/okilum-beta-deliver.py ~/.local/bin/okilum-beta-deliver
install -Dm644 scripts/dev/systemd/okilum-beta-deliver.service ~/.config/systemd/user/okilum-beta-deliver.service
install -Dm644 scripts/dev/systemd/okilum-beta-deliver.timer ~/.config/systemd/user/okilum-beta-deliver.timer
rm -f ~/.config/systemd/user/okilum-beta-deliver.service.d/assume-user-absent.conf
systemctl --user daemon-reload && systemctl --user enable --now okilum-beta-deliver.timer
```

Remove:

```bash
systemctl --user disable --now okilum-beta-deliver.timer; systemctl --user stop okilum-beta-deliver.service
rm -f ~/.local/bin/okilum-beta-deliver ~/.config/systemd/user/okilum-beta-deliver.service ~/.config/systemd/user/okilum-beta-deliver.timer
rm -rf ~/.config/systemd/user/okilum-beta-deliver.service.d
systemctl --user daemon-reload; rm -rf ~/.cache/okilum-deliver ~/.local/state/okilum-deliver
```

Needs Python 3.9+, Linux 5.3+ for pidfd, gpgv and systemd-run. The prompt
uses GTK4, PyGObject, Gtk4LayerShell 1.0 and a Wayland compositor that supports
layer-shell (such as Hyprland).

## Delivery lifecycle hooks

Set a hook in the delivery process environment to receive two positional
arguments in this order: the event name and the decimal build number. For
example, a hook receives `ready 7760` as two arguments.

```sh
export OKILUM_DELIVER_EVENT_CMD='delivery-event --channel beta'
export OKILUM_SPRINT_EVENT_CMD='delivery-event'
```

Linux splits `OKILUM_DELIVER_EVENT_CMD` into an executable and optional fixed
arguments using shell-style quoting, without running a shell. Sprint treats
`OKILUM_SPRINT_EVENT_CMD` as a single executable name or path, including any
spaces. Use an executable wrapper to include fixed arguments on Sprint.
An unset or empty variable disables the hook. Each invocation has a 10-second
timeout. Execution errors, timeouts and nonzero exits produce a warning and
delivery continues.

- Linux emits `ready` for an actionable newer build from the signed feed,
  `prompt` when the offer window maps, `deferred` when the user chooses Later
  or closes a failed offer, `failed` for an unsuccessful delivery attempt,
  and `installed` on successful installation. Retry uses the same prompt.
  Feed errors before a build can be authenticated have no build event.
- Sprint emits `ready` for a staged, signed bundle and `failed` if replacement
  fails. A clean deferral can emit `ready` without a subsequent event. Sprint
  emits `installed` after the installed binary passes `--build-info` and
  the startup gate settles successfully. `OKILUM_SPRINT_NO_LAUNCH=1` skips
  binary verification and therefore emits no `installed` event.
