# Linux unpacked install layout (#3910, Refs #3563)

Owner decision 15.12: keep the compressed AppImage as the download and stored
artifact (~115 MiB), unpack once per install or update into the user profile
(~318 MiB per version on disk), and launch the unpacked `usr/bin/okilum` without
a per-launch FUSE mount.

## Paths (under `XDG_DATA_HOME/okilum`, default `~/.local/share/okilum`)

| Path | Role |
|------|------|
| `Okilum.AppImage` | Managed compressed artifact; SHA-256 identity for updater transactions unchanged |
| `.appimage-owner`, `.appimage-build`, `.appimage-build-incoming` | Existing install/update records |
| `.unpacked-active` | Mode `0600`, one decimal build number; selects the runtime tree only while no build record is bound to the AppImage (#4238) |
| `unpacked/<build>/` | Extracted AppDir payload (`usr/bin/okilum`, bundled libs) |
| `unpacked/<build>/.okilum-tree` | Proof of a complete tree, written last, after a sync of the payload (#4238) |
| `.okilum-update-*` stages | Unchanged; may hold `previous-unpacked-build` during apply |

Launchers (`~/.local/bin/okilum`, `okilum-launch`, `.desktop`) keep targeting the
managed AppImage path for lock and apply-state names; the managed shell launcher
execs `unpacked/<build>/usr/bin/okilum` with `APPDIR` and `LD_LIBRARY_PATH`.
`<build>` comes from the record bound to the installed AppImage; see
[which build starts](linux-appimage-update.md#which-build-starts-and-why-a-rollback-needs-no-repair-4238).

## State machine

1. **Fresh / legacy AppImage-only install** — `installation::install` publishes
   `Okilum.AppImage` as today and only drops an `.unpacked-active` that no
   longer matches the image (a replaced image never starts another build's
   tree). The unpack runs later in the primary instance, on a background
   thread after the first window's first frame
   (`installation::publish_managed_unpacked`, #4018): extract into
   `.unpack-staging-<pid>-*` beside `unpacked/` without locks, sync the files
   and write `.okilum-tree`, then take the
   install and update locks without waiting, re-check the image inode, size
   and mtime, verify `usr/bin/okilum`, rename to `unpacked/<build>/`, write
   `.unpacked-active`. A busy lock or changed image discards the staging tree;
   the next start retries. Staging left by a dead process is removed by the
   next unpack.
2. **Ordinary launch** — `okilum-launch` fast path calls `runtime_exec` (unpacked
   binary). If no build is known or its tree is incomplete, fall back
   to `APPIMAGE_EXTRACT_AND_RUN` on the AppImage (external downloads only).
3. **In-app update APPLY** — after the existing `mv new.AppImage → target`,
   unpack `target` into `stage/unpacked-next/`, verify, rename to
   `unpacked/<new_build>/`, then start the probe with that unpacked binary (no
   `--appimage-extract-and-run`). `.unpacked-active` keeps the previous build.
4. **Startup confirmation / commit** — on commit, sync the new tree and write its
   `.okilum-tree`, atomically write
   `.unpacked-active`, then the build record, and prune older
   `unpacked/<build>/` trees except the active build and the stage’s
   `previous-unpacked-build` when still referenced.
5. **Failed or interrupted update** — if unpack fails after AppImage rename,
   or the probe exits, renaming `previous.AppImage` back is the whole rollback:
   its build record is bound again and `.unpacked-active` never changed.
6. **Rollback (`--restore-previous-update`)** — restoring `previous.AppImage`
   also restores `.unpacked-active` from stage metadata when available. The
   build records of both files are written before the rename, the selection after.

Every unpack (`unpacked::extract_appimage` and the APPLY helper
`unpack_target_into_stage_sh`) runs `--appimage-extract` at `nice 19` in the
idle IO class (`ioprio_set` in Rust, `nice -n 19 ionice -c3` in shell, each
best effort), so the ~326 MiB / ~100-file write burst does not compete with
the desktop on encrypted disks or under on-access scanners (#4018).

## Launcher versions

`okilum-launch` v1 (builds ≤ 8597, no `runtime_exec`) is still recognised as
owned. Before #4018 it was refused as foreign, so it was never rewritten after
an update from such a build and every start mounted the AppImage. Now the
first ordinary start through it (and a receipt start) rewrites it to v2.

## Failure cases

| Case | Expected outcome |
|------|------------------|
| Unpack subprocess non-zero / bad archive | AppImage not committed or prior bytes + prior unpacked left runnable |
| Disk full during unpack | Same; staged temp dir removed |
| Kill mid-unpack after AppImage rename | Next launch restores the previous AppImage, whose record names its unpacked build |
| Partial tree (no executable) | Verify fails before the tree is published |
| Tree damaged later (power loss, partial restore from a backup) | `.okilum-tree` is missing (for builds ≥ 8785, #4272) or does not match: the AppImage runs and the tree is replaced |
| Downgrade / foreign command | Unchanged refusal from `installation.rs` |
| `noexec` home | Unchanged EACCES guard before publish |

## Delivery

Both `crates/okilum-appimage` (install, APPLY, recovery launcher) and
`scripts/dev/okilum-beta-deliver.py` call the same unpack-and-activate steps after
atomic AppImage replace.

## Desktop MIME cache self-healing (#3909 review, folded into #3910)

`enter_managed` (after #3909) already skips synchronous `refresh_caches` when
`install_if_changed` reports no desktop/icon/legacy delta and runs it on a
background thread on the ordinary continue path. That is not self-healing: a
refresh lost once— for example a second instance rewrites the entry and exits
before the first instance’s background thread finishes, because
`enter_managed_appimage` runs before the instance lock— is never retried.

On every managed launch, `enter_managed` also schedules `refresh_caches_async`
when `desktop_mime_cache_stale` is true: `mimeinfo.cache` in the applications
directory is missing or older than `okilum-appimage.desktop` (one `stat` pair).
Install/update still refresh synchronously on the re-exec handoff path when
desktop bytes changed; stale MIME cache alone uses the async path so startup
stays off the hot path.