# AppImage in-app updates (#1470, slice 3)

## Per-user extraction (#2750)

The shipped static type2-runtime is rebuilt from a checksum-pinned upstream
archive with `scripts/appimage/runtime-per-user.diff`. Its extraction cache is
`$TMPDIR/appimage_extracted_<effective-uid>_<image-md5>_<random-suffix>` (the runtime's default
temporary directory when TMPDIR is absent). Both `APPIMAGE_EXTRACT_AND_RUN`
and `--appimage-extract-and-run` use this namespace, including the first external
launch, managed self-install/re-exec and updater restart. Existing content-only
cache directories are never reused, removed or changed. Normal FUSE startup remains unchanged. Extraction cleanup gets a positive
`nftw` descriptor budget: musl treats the upstream zero budget as a successful
no-op, leaving the cache behind after ordinary exit. `NO_CLEANUP` still explicitly
retains it. Each launch creates a private mode-0700 directory with `mkdtemp`;
ending one launch cannot remove another running payload, even for the same UID.
The image MD5 is only an extraction namespace; release authenticity continues to
use the signed SHA256 descriptor below.

`scripts/appimage/build-runtime.sh` uses the upstream static Alpine build and its
checksum-pinned dependency archives. The hosted required check additionally
builds the unchanged runtime, requires a real two-user extraction failure, then
executes startup/copy/restart/cleanup controls against the patched runtime. A
cleanup-only mutation must also lose a still-running same-UID payload before
the private-directory overlap controls can pass.

## Update behavior

An AppImage launch is identified by `APPIMAGE`. Settings and About use the existing
channel selector, inline check result and Restart to update action. The existing
`appimage-update-channel` preference outside the disposable index always wins.
Without one (#2369), the background check verifies the signed Stable descriptor.
A running build at or below Stable starts on Stable (equal builds must match the
published source). A newer build starts on Beta only after its immutable signed
`linux/builds/<build>/release.json` proves the exact beta build/source was published;
this also covers a download older than the latest Beta. Stable promotion reuses
those same archived bytes, so publication scripts need no artifact mutation.
Successful discovery records the preference once without overwriting a concurrent
explicit choice. Offline, missing or invalid publication evidence leaves the
channel undetermined and writes no preference; Check for Updates retries.
About and Settings show the resolved channel, or an undetermined state with no
channel selected. Discovery never downloads an application payload; the normal
update path still accepts only builds strictly newer than the running build.
An ordinary Linux package continues to use its package manager.

Only a Settings choice is explicit (#2455): it also writes
`appimage-update-channel.explicit`; the preference bytes stay `beta`/`stable` so
older builds still read them. An automatic Beta is kept without network. An
automatic Stable (discovery, or a file without the marker) is re-checked on every
update check: a running build newer than signed Stable whose immutable archive
proves this exact beta build/source moves to Beta. That covers a beta tester
whose build was promoted before first discovery and a beta downloaded by hand.

The managed install `~/.local/share/okilum/Okilum.AppImage` records its committed build in
`.appimage-build` (written on install, on a managed launch and after an applied
update's startup confirmation). While a self-update is armed or awaiting startup
confirmation, the incoming build is recorded separately in `.appimage-build-incoming`
so downgrade protection sees the new build immediately after rename while auto-rollback
or pre-apply abort leaves the committed `.appimage-build` intact (#3326). An AppImage launched from another path replaces
the managed copy only when it is strictly newer or the installed build is
unknown; otherwise it just execs the managed copy. A launcher pinned to an old
download therefore can no longer undo self-updates (#2455). A foreign
`~/.local/bin/okilum` (a hand-written wrapper, another package) is never
replaced and blocks installing bytes from another path, but a launch of the
managed copy itself still writes the owner marker and build record (#3248).
`scripts/dev/okilum-beta-deliver.py` writes the build record for the verified
build it installs, with or without the owner marker.

The updater downloads `https://updates.befeast.com/okilum/linux/{beta,stable}/latest.json`
and its detached signature. The public key is the existing Linux authority
`7FFE9F27ECC8E253E45BAEA08AACBFB2C9E47882`, compiled into the updater. Gpgv is bundled
in the AppImage; its private verification homedir excludes the user's keyrings.
HTTPS redirects and alternate origins are refused. A descriptor must match its
channel, schema, platform, build/version, full source SHA, size, SHA256, authority
and exact immutable payload key. The payload's detached signature, size and hash
are checked independently. Provenance is authenticated by the signed descriptor's
hash and must agree on source/build/version/payload hash. Only newer builds apply.
An absent Stable feed reports a failed check and retains the installed file;
it never falls back to Beta.

The original absolute user-owned regular writable executable is the target.
Symlinks, hardlinked installs and unwritable destinations require a manual update.
An actual temporary-file create checks the parent directory. The verified payload
is staged in a private sibling directory on the same filesystem, retaining regular
permission bits and stripping special bits. A per-target flock serializes updates.
No root, host configuration or vault source writes are involved.

Restart first collects supported relaunch arguments, protects editors and persists
window state using the existing restart contract. It then arms a bounded external
helper and quits through GPUI. The helper inherits the lock, waits up to 120 seconds
for the original process to stop, rechecks the original inode/hash and staged hash,
writes durable apply state beside the target (`.<target>.apply-state`, mode 0600,
non-symlink), then atomically renames the payload over the original pathname and
flushes storage. The helper records the probe PID and `/proc/<pid>/stat` start time
before letting the probe execute the AppImage. The probe closes the inherited
transaction descriptor and uses the extraction fallback with the original arguments.
Recovery verifies the stage's per-target binding and both image checksums before
restoring a backup. A compiled build/source/hash confirmation after GPUI has
an active window commits the transaction, clears the apply state, and releases the
helper lock. The confirmation is bounded to 60 seconds; if the application remains
open without confirming, the helper records `phase=timed_out`, releases the lock,
and offers a recovery dialog/notification to stop the stuck process, restore the
previous copy, and launch it; if the user keeps waiting, the live process and backup
stay intact for explicit recovery (`okilum --restore-previous-update` or the managed
`okilum-launch` entry point). Exit before confirmation restores the old executable
only if installed bytes still match the replacement, clears the apply state, and
automatically relaunches the restored previous AppImage with the original arguments.
If the helper dies after rename, the next launch through `okilum-launch` (used by
`~/.local/bin/okilum` and `okilum-appimage.desktop`), `okilum --restore-previous-update`,
or an external download checks the durable apply state: dead probes are rolled back
and the previous copy launched automatically; live stuck probes offer a confirmation
to stop and restore without spawning another broken instance; confirmed updates are
finalized and never rolled back.
The helper inherits no descriptor other than the lock and stdio (#3076): the
AppImage runtime keeps its mount directory open as fd 1023 in the app, and
passing that on kept the replaced image's runtime and FUSE mount alive for the
whole next session. When Okilum runs inside a systemd user service
(`systemd-run --user` without `--scope`, uwsm `-t service`), systemd stops that
unit when Okilum quits and, with the default `ExitType=main`, kills every
process in it. Arming therefore moves the helper into its own transient scope
`okilum-update-<pid>.scope` through the user manager (#3077); the relaunched
build runs there. Until the move is done the helper waits at a gate (a pipe on
fd 8) and runs shell builtins only, so no child of it is left in the service.
The outcome is recorded in `apply.log`. If the move fails, Okilum asks the
user manager whether the unit keeps its other processes after the app exits
(`ExitType=cgroup`, or `KillMode=process`/`none`). If it does, the helper
stays there. Otherwise the helper is stopped at the gate, its unapplied backup
link is removed, and Restart now reports the error while Okilum stays open.
The helper's lock and gate are copied above stderr before spawn, so a source on
fd 0–2 cannot be replaced by the child's stdio.
After relaunching the previous version the helper watches it for 15 seconds,
without the update lock and without signalling it. A non-zero exit in that time
shows a dialog with the reason the update stopped; status 0 (the user quit) does
not, and neither does 124, the quit limit's status for a teardown that hung after
every save (#4257), nor 76: the version could not start, its own window said why and
the user closed it (`REFUSAL_SHOWN_EXIT`). Those are only logged. If the installed file changed and cannot be verified, it is not started and
the dialog asks for a new download (#4088). After a refusal the
active unpacked build runs only if the build record bound to the verified
AppImage names it; otherwise the AppImage itself runs. That choice is made once,
under the update lock, and only reads the records. A manual restore at the same
moment can still decide which version opens, but it is always a complete one. On
a refusal the helper itself writes no installed file, build record or selection
and only removes its own transaction's leftovers; the relaunched app then starts
normally, including its usual maintenance. Session end (TERM, HUP, INT) before the
swap stops the helper without a relaunch. Only a rollback sets
`OKILUM_APPIMAGE_ROLLED_BACK`; a refusal leaves the installed file in place.
A refusal sets `OKILUM_APPIMAGE_UPDATE_REFUSED` to a stable reason code for that
one launch (#4235), so the reason needs no file and survives a full disk and the
removal of the update folder. `launch_notice.rs` maps the code to the text the app
shows once: `disk-full`, `write-failed`, `download-damaged`, `installed-unverified`,
`unsafe-files`, `slow-close` or `unexpected` (also for an unknown code). The app removes both
variables from its environment in the first statement of `run`, before any thread
exists; the managed-install handoff passes a refusal on explicitly, and the helper is
started without them. The notice appears in one window. After a refusal, automatic update checks wait until
the user checks for updates or starts Okilum again. When a write fails the helper
tries one small write to a new file made by `mktemp` in the update folder, so the log says "No free disk space" for a full
disk or an exhausted quota.
A later session exit never rolls back a committed update. The recovery directory
is printed in the diagnostic log; it contains `previous.AppImage` and `apply.log`.
A successful replacement retains the previous file for explicit rollback: run
`okilum --restore-previous-update` (through the installed `okilum-launch` /
`~/.local/bin/okilum` launcher) or the installed `Okilum.AppImage --restore-previous-update`
to verify the retained `expected-sha256` and `previous-sha256` receipts under the
install and update locks, stage the restored build metadata before rename, atomically
restore `previous.AppImage`, and launch it without weakening downgrade protection for
ordinary older downloads (#3326). Use the installed launcher or installed AppImage
rather than invoking an older pre-#3326 `previous.AppImage` directly. A retained
completed stage missing either required checksum receipt (`expected-sha256` or
`previous-sha256`) — including stages created before those receipts existed — is
refused fail-closed, leaving both the installed AppImage and the backup untouched. A crash before arming leaves
the installed file intact. If the old process needs more than 120 seconds to close,
for example for a slow save, the update is refused (`slow-close`), but the helper
goes on waiting, for about an hour at most, and starts the installed version once
that process has gone (#4258). It holds the update lock meanwhile. Okilum passes its
PID with its start time, so another process that gets the PID is never waited for.
Crash
recovery does not silently install an unconfirmed/stale staged download.

## Which build starts, and why a rollback needs no repair (#4238)

A start decides from what is on disk and writes nothing for it:

1. The build is the one named by the build record **bound to the installed
   file** (size, mtime, inode): `.appimage-build-incoming` or `.appimage-build`.
   `.unpacked-active` is not consulted, so a selection of another build is ignored.
   A record is read whatever its mode and link count, if it is an own regular file:
   size, mtime and inode already bind it to the installed file.
2. Only when no record is bound (a home restored from a backup, an install
   without records) does `.unpacked-active` decide, as it always did.
3. That build runs from `unpacked/<build>` if the tree is **proven complete**;
   otherwise the AppImage itself runs, and the background unpack after the first
   frame replaces the tree.

The proof is `.okilum-tree` inside the tree, written last, after the files are on
disk: the build, then number and total size of the files, once for `usr/bin` and
`usr/lib` and once for everything. An ordinary shell start compares only the file
count and total size of those start-up folders, so it does not notice a file
replaced by another of the same size; Rust also compares the whole tree. Trees
of older builds (`< 8785`, before #4248/#4327) have no such file; there the
proof is a `.unpacked-active` that names the build, as it was for them, or,
during a restore, the stage that recorded the build as usable. Builds from
`8785` onward must carry `.okilum-tree`; without it, the AppImage runs and the
background unpack replaces the tree (#4272), except when the extraction folder
(`TMPDIR` if set, else `/tmp`) is not writable, is mounted `noexec` or has less
than 512 MiB free:
then a selected or stage-proven tree with no proof at all still starts so an
upgrade from a pre-8785 helper keeps opening. A present but mismatched
`.okilum-tree` still always rejects the tree. The background unpack repairs a
tree without a proof however little room there is.

Syncing the files takes seconds (2.5 to 4.5 s for 333 MB on a virtual ext4 disk),
so no start waits for it: the helper does it after the new window has confirmed,
the background unpack on its own thread. If that is interrupted, the next start
runs the AppImage and the tree is unpacked again.

The launcher, the APPLY helper and Rust use this one rule (`select_build_sh`,
`unpacked::selected_build`) without reading a payload file. An update does not
touch `.appimage-build` or `.unpacked-active` before the new build confirms its
start. The helper starts the new build by number. A rollback is therefore one
rename: the moment `previous.AppImage` is back, its record is bound again, and
everything after that is tidying up.

| On disk | Written by, in this order |
|---|---|
| stage: `previous.AppImage` (hard link), checksums, `previous-build-record`, `previous-unpacked-build`, `expected-build` | app, when arming; before that it brings `okilum-launch` up to date |
| `.appimage-build-incoming` (new build, new file) | app, when arming |
| `.Okilum.AppImage.apply-state` | helper before the swap; updated for the probe |
| `Okilum.AppImage` | helper (swap); helper, launcher or Rust (restore), always one rename |
| `unpacked/<new>`, its proof still in the stage | helper after the swap |
| stage `started` | new app |
| `.okilum-tree` in `unpacked/<new>`, after a sync of its files | helper |
| stage `completed` | whoever commits |
| `.unpacked-active`, then `.appimage-build` | whoever commits, after `started` |

| Interrupted | Next start sees | It does |
|---|---|---|
| while the old process still closes, or before the swap | installed file and `previous.AppImage` are one file | drops the link, starts the previous build |
| after the swap, before `started` | new file, valid backup | verifies both, renames the backup back, starts the previous build |
| after the new build handed over (status 75), before the restoring rename | the same | the same; the previous version then hands over to the open one |
| new build open, `started` not written yet | the same, and its process | offers to restore while that process runs; `started` ends this. If it quit first: as above |
| after the restoring rename, at any later step | previous file, no backup, apply state | starts the previous build; tidies up again |
| after the apply state is gone | previous file and its record | ordinary start of the previous build |
| after `started`, before `.okilum-tree` | new file, incoming record bound to it, unproven tree | starts the new AppImage; commits, unpacks again |
| after `.okilum-tree`, during the commit | the same with a proven tree | starts the new build; commits again |
| manual restore before its rename | new file, now with a committed record of its own | starts the new build |
| manual restore after its rename | previous file, incoming record bound to it | starts the previous build |
| background unpack | no tree, or an unproven one | starts the AppImage; unpacks again |

Tidying up (sync, records, apply state) never prevents the start. The apply state
goes last and only after a successful sync, so an unfinished clean-up is repeated.
Without a bound record that clean-up matters, because a helper from before #4238 has
already selected the failed build. The start then takes the previous build from the
stage and never runs the replaced one. The clean-up puts `.unpacked-active` right:
a selection that is already right is left alone, a failed write changes nothing, and
without a usable previous build only a selection of the replaced build is removed.
If the two receipts of the previous build name different builds, only a record bound
to the restored file counts; without one no build is known and the AppImage runs.

A manual restore is also one rename. Before it, both files get a bound build
record: the installed one too, because a copy from a backup has lost its own, and
its checksum has just been verified. If the receipts or a bound record name
different builds, the restore is refused before anything changes. `.unpacked-active` changes only after the
rename. If a file cannot get a record (an install without the owner marker, or no
known build), the selection is removed first; the AppImage itself is then right on
either side of the rename.

### Okilum opened during the update (#4252)

If the installed version is opened after the old process has gone, it can own the
instance lock before the new build. The new build then hands its request over and
has no window of its own, so nothing shows whether it works. It ends with status 75
(`HANDED_OVER_EXIT`), but only as the first start of an update. The helper puts the
previous file back, starts nothing, because that version is open, and says in a
notification and in `apply.log` why the update was not installed. The lock is not
checked before the swap: a start may have been made by then without having reached
the lock, so the outcome of the new build is the only answer that is always right.

| Okilum is opened | Owner of the instance lock | Result |
|---|---|---|
| while the old process quits | the old process | not a second owner; see `docs/deep-links.md` for the request |
| before or during the helper's checks, or before the swap | the installed version | update taken back, the user is told |
| before the swap, but at the lock only after the new build | the new build | update stays; the late start hands over |
| after the swap, before `started` | the new build | `okilum-launch` says that the update is starting |
| after `started` | the new build | update stays; the start hands over |
| twice before the swap | the first of the two | as for one |

A new build that is refused the start (its data folder or the instance connection
fails) ends with status 1 and without the window that explains it (#4254). So the
rollback follows at once, and the start of the previous version shows the reason.

A helper of a build before this change does not know status 75 and rolls back as
for a crash, without the explanation.

### A receipt that cannot be written (#4253)

The new build repeats a failed write of `started` every two seconds for as long as
it runs, also after the helper has given up; then it commits the update itself. A
full disk does not have to wait for that: `payload.sig` of the stage, which nothing
reads after arming, is renamed to `started`. That works without a free inode too: to
check which AppImage runs, the new build creates no file. A failed sync of the folder
is repeated like the write. Only the existence of `started` counts.
A wrong identity, a replaced AppImage or a removed stage ends the attempts.

A concurrent manual restore: the helper and the recovering launcher choose under
the update lock and then start exactly that build, or the installed AppImage,
which only a verified rename replaces. Proving the
tree is part of the choice. An ordinary start takes no lock. It reads
the incoming record first, and a commit writes in the opposite order, so it finds
either the old or the new build, never a mix.

An older launcher would not know the rule. Confirming a start therefore refreshes
`okilum-launch` even while the old helper still holds the update lock, and arming
an update refuses if the launcher cannot be refreshed. If an older launcher does
start an unpacked build that is not the installed one, that build hands over to
the build a start would choose. Both records have to agree on it, so two builds
never hand over to each other.

## Hosted and native acceptance

`cargo test -p okilum-appimage` exercises malformed descriptors, target links and
permission checks, target changes, actual rename/rollback, child launch failures,
and production rejection of a real disposable-key signature. Negative probes have
positive controls. These tests are transaction controls, not native build proof.
The regular hosted lane still builds one AppImage and runs it on Ubuntu and Fedora;
the bundled gpgv gets a load/execution control too.

PR AppImages alone enable `appimage-acceptance-harness`. Main/release artifacts do
not compile its CLI entry, and production publication rejects harness provenance.
The explicit `--appimage-update-acceptance` entry accepts a local fixture directory,
disposable fingerprint and receipt path; it cannot change normal updater trust.
It first proves that the actual executable's production verifier rejects fixture
trust, then verifies the fixture descriptor and payload with the explicitly supplied
public-only key. It shares production staging and apply code. The real newer
executable must confirm its own compiled build/source after restart and record its
installed hash. Acceptance requires genuinely distinct increasing build/source
identities. Fixture trust is never selected from an environment variable.

Preserve artifacts from two meaningful implementation/review commits, each compiled
once. Native pre-merge proof must update actual N to actual N+1, check the restart
receipt and original-path hash, and include tamper/failure controls. No version
relabeling, rebuilt source artifact, production private key or moving feed change
is part of this test. This document describes the gate; it does not claim a run.
Production signed beta verification remains separately reported evidence.

## Review 3788 follow-up

Initial head `028474c0` is not a working native baseline: review identified Linux
restart definitions gated to Windows/tests and a live-executable write-open that
fails with ETXTBSY. The fixed source expands the Linux definitions and proves the
kernel ETXTBSY control without write-opening the target during detection. A
long-lived-child regression verifies that the helper commits and another update
can acquire the lock while that child remains running. A real-editor GPUI test
uses the production restart preparation function, refuses a failed recovery-journal
write, retains the latest editor text and succeeds after recovery storage repairs.
These new regressions must execute in hosted CI; local compile checks are not PASS
execution evidence.

The native driver is `scripts/appimage/update-acceptance.py`. It consumes existing
older/newer artifact directories, checks actual executable build facts, signs the
fixture with an ephemeral key, tests descriptor/payload tamper retention and actual
next-executable failure rollback, then verifies the real N-to-N+1 restart receipt.
Run it unprivileged in the hosted Ubuntu/Fedora runtime with loaded GUI libraries.
No compilation or downloads occur in the driver.

The first accepted artifact after these fixes becomes working N. Preserve it before
pushing a meaningful final native-UI/review commit for N+1. Native Settings channel
selection, an unsaved editor/recovery refusal, successful protected Restart and
window/document restoration must additionally be driven through the actual GUI;
the early CLI pair driver does not exercise those paths. Those native GUI controls
and the two-artifact execution remain open acceptance work, requiring independent
review; neither this document nor hosted unit tests substitute for them.

## Review 3789 follow-up (execution still pending)

The pair driver no longer accepts an identity file alone. It requires the real
startup acknowledgement, the restarted child's successful compiled-identity marker,
the helper's committed log and acquisition of that transaction's exact flock before
checking installed/backup hashes. New helpers additionally persist an atomic
`completed` acknowledgement. The external CLI identity receipt is now published
atomically after successful startup confirmation. Failure workspaces are retained;
no driver cleanup removes a live target or stage. Hosted instrument controls cover
identity without startup, startup without commit, commit while the lock is held,
full completion as a positive control, and explicit rollback rejection.

The native feature now also exposes an explicit `--appimage-gui-acceptance DIR`
route. Main/release builds omit this route. It runs the normal GPUI application,
Reader editors, native Settings/About methods and the production protected Restart
path; it does not enable `gpui-test-support` or the preview-status/channel fixtures.
Only that explicit non-shipping route may stage a public-key disposable fixture,
after first proving production rejects its valid signature. A bounded command
harness records actual windows, documents, geometry, editor text and compiled
build/source/installed hash. `gui-acceptance.py` drives Stable/Beta persistence,
About, a real failed editor recovery write and refused Restart, repair and successful
protected Restart, then actual multi-window/document/geometry restoration. With the
new GUI still open it verifies the helper lock is released and restages/discards
the exact signed current payload through production staging as a lock positive
control. That last control does not install or invent an N+2 release.

The runtime-only `appimage-acceptance.yml` workflow takes accepted old/current
producer run IDs and full SHAs, validates successful source-pinned producer results,
downloads their retained artifacts and runs the pair plus required GUI gate under
Xvfb as an unprivileged user on Ubuntu and Fedora. It contains no compile step.
The parent runs it only after accepting those producer results. Before the workflow
exists on default, push the already-built exact N+1 source to
`forgejo-linux-acceptance-pr/<old_run>/<old_source>/<new_source>`. This starts only
the runtime job and discovers the single existing exact-source N+1 producer. It
never starts a new compile. Old run/source must be selected explicitly; the failed
parked producer is not a default. Once the workflow is on default, explicit
workflow-dispatch inputs support accepted pairs. Disposable signer private material
is removed before evidence upload; artifact copies/stages are retained in the hosted
workspace, and uploaded diagnostic evidence excludes AppImage copies. No release
feed or production signing authority changes.

**Concrete retained-artifact limitation:** `3c2532e3` has only the early CLI fixture
entry, so its normal native Settings process cannot stage a disposable-key fixture
or enter the new GUI harness. Preserve it as intended working N if its existing
hosted gates pass. It can prove the repaired transaction pair with a genuine later
artifact, but the full GUI-pair workflow must report BLOCKED for that older binary.
Do not relabel/recompile it, inject trust into its production Settings process, or
claim the CLI pair satisfies native GUI acceptance. A real GUI pair needs two
meaningful source artifacts that actually contain the native route. This new route
and all regression/runtime results still require hosted execution and independent
exact-head review; source inspection is not PASS evidence.

## Resume after #1488 / #1564

The updated branch merges main `cb2995dcc3d3009bc43e5d886e5fe4957417cb4d`
without changing the protected independent AppImage publication path. The pacman
lane remains active until the separate #1564 switch, after self-update acceptance.
No Stable promotion or pacman freeze is part of this PR.

Retained producer inspection on 2026-10-23 found:

- `3c2532e39b328f35d03ea962a4a0c1c14f285b59`, run `39764166082`,
  AppImage artifact `12420221751`, evidence `12420233109`: AppImage job succeeded,
  overall run failed; binary lacks the GUI route. Not an accepted GUI baseline.
- `db88c49ffd7690fa2b65eaaca858ac1fc50971d9`, run `39766629494`,
  AppImage artifact `12420827286`, evidence `12420259451`: AppImage job succeeded,
  overall run failed at `clippy::cmp_owned` in provenance comparison. GUI-bearing,
  but not an accepted producer under the existing validator. The comparison now
  compares the expected build string explicitly, preserving the string schema.
- Both payload artifacts were unexpired at inspection, expiring 2026-10-25 around
  11:00 UTC. Retention does not convert failed aggregate results into acceptance.

There is currently no accepted existing GUI pair. Do not rerun or recompile those
identities. The final updated meaningful source is a candidate N after its single
ordinary CI run succeeds. Preserve its artifact and producer receipts. The separate
coordinated desktop lifecycle/UI integration is a meaningful potential N+1; compile
that source once, then use the retained pair for mandatory update/signature/native
acceptance. Parent coordinates source/build ownership and runtime execution; this
child neither polls nor dispatches extra positive-control rounds. Production-signed
beta N-to-N+1 on Arch/Ubuntu and muninn no-argument launch/vault chooser/beta-to-beta
remain separate pending evidence, without changing trust or hosts.

## Desktop integration helper contract (#1564)

Decision: silent first-launch integration, with no consent dialog. CI/release owns
`okilum_appimage::desktop::{install,remove,paths}` and its bundled approved SVG.
The helpers accept an explicit absolute home; install additionally accepts the
original absolute `APPIMAGE` path. They own only the desktop entry, the SVG icon
and `okilum-desktop-launch` under `$XDG_DATA_HOME` (or `~/.local/share` when that
variable is unset, empty or relative). The three `Exec` lines name that stable
launcher (`%u`, `--vault %f`, `--single-file %f`) with desktop-entry escaping.
The launcher execs the chosen install, or the managed image when the chosen
path is no longer executable. Install refreshes the launcher after an AppImage
move without rewriting those `Exec` lines. Unowned files and symlinks are
refused. Distribution `okilum.desktop` is preserved.
No MIME/default-handler change or system integration dependency is introduced.

The launcher uses the installed SVG's absolute file path for `Icon`, so the
first window and app grid do not depend on GNOME noticing a new icon in an
already cached hicolor theme. The shell also refreshes the user hicolor cache
with `gtk-update-icon-cache` when available, alongside the desktop database;
missing cache tools do not prevent startup. Wayland app_id and StartupWMClass
remain `okilum`, including on Hyprland/Omarchy. GNOME's window tracker matches
StartupWMClass even though the AppImage launcher has a separate desktop id.

An existing visible user launcher whose main `Exec` targets the running
AppImage takes precedence over self-installation. This includes Gear Lever's
`env DESKTOPINTEGRATION=1 …` entries and AppImageLauncher's generated desktop
files. Okilum keeps that executable in place and updates that same path; it does
not copy it to the Okilum-managed XDG installation or publish another launcher.
The check parses desktop data without executing it and requires the exact
executable path, rather than assuming every file in `~/Applications` belongs to
a manager. Manager launchers/icons are preserved. A previous launcher bearing
Okilum's own ownership marker is retired when the running image acquires such
external integration.

When an older version has already made a duplicate XDG copy, updating that copy
retires only Okilum's marked launcher if a live manager entry identifies Okilum
through `Name`, `X-AppImage-Name`, and matching `Exec`/`TryExec`. The current XDG
image must have both its ownership marker and an identity-bound build record.
The existing manager image and launcher are retained. Launching the older
manager image still reaches the newer recorded XDG copy through the older
installer's existing downgrade guard; startup removes its transient duplicate
again. Fresh manager installations stay at the manager path from the outset.

The UI owner must coordinate through the parent's registry before wiring the
minimal lifecycle hook: invoke install off the GPUI thread only on ordinary
AppImage startup (not help/build-info/QA fixture routes), silently; log an error
without blocking launch. Invoke remove after existing uninstall refusal and
confirmation checks, even if the AppImage has moved, include its exact paths in
the uninstall inventory/report, and refresh the desktop database if available.
This PR delivers the payload/helper only: neither startup nor uninstall is wired
here, so first-launch integration is not claimed complete. That boundary leaves
a meaningful coordinated GUI-bearing N+1 and avoids duplicate shell ownership.

**Since wired (#1716):** ordinary AppImage startup now installs the launcher and
icon off the UI thread, and `--uninstall-data` removes them after its existing
checks. The current behaviour is described in
[AppImage desktop payload (#1716)](uninstall.md#appimage-desktop-payload-1716);
the paragraph above records the scope of the original PR only.

Local verification at resume: changed Rust formatting, Python/YAML/bash syntax and
whitespace checks only; no local tests/builds/containers/artifact execution.
Workspace `cargo fmt --check` is blocked by the existing vendored
`bidi_geometry.rs`; `scripts/vendor-setup.sh --verify` reports that this local
checkout differs from the complete patch stack. No vendor files were changed.
The hosted lane prepares and verifies a fresh pinned vendor before its gates.
AppImage payload/evidence retention is seven days for the accepted pair handoff.
