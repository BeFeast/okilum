# Uninstall: what Okilum leaves on a machine (#974)

After uninstall the machine should look as if Okilum was never installed. The
only exception is the user's vaults: Okilum never deletes, moves or edits
anything inside a vault, and an app directory that contains a recorded vault is
kept rather than removed.

This file is the single inventory of every location Okilum writes. The test
`app_footprint::tests::every_base_directory_in_production_code_is_in_the_uninstall_inventory`
fails when production code computes a new base directory; add the location here
and to `app_footprint::roots()` (or the OS-specific removal) before updating it.

## Shared rules

- **Roots** (`app_footprint::roots()`, computed by the same functions the app
  writes through):
  - the state directory (`reader_history::state_directory`, honours `OKILUM_STATE_DIR`);
  - `<config>/okilum` (`reader_layout::config_base`);
  - `<cache>/okilum`, the default search index (`reader_open::cache_base`);
  - on Unix, `${XDG_CONFIG_HOME:-~/.config}/okilum` (Brain profile and outboxes).
- **Temp:** `<tmp>/okilum-search-session-*`, one per run. A crash leaves one behind;
  startup sweeps those older than a day, uninstall removes all.
- **Vault guard:** vault roots recorded in `update-session.json` (`recent_roots`,
  `quick_roots`, `last_documents`) and `reader-ui.json` (`vaults`,
  `vault_colors`) are read first, with Windows `\\?\` / `\\?\UNC\` prefixes
  stripped. A root that contains one of them, or any Markdown file or `.obsidian`
  folder even without a record, is reported and kept.
- **Unsaved drafts:** `<state>/editor-drafts/*.json` whose `text` differs from the
  file on disk, or whose file is gone, are exported to
  `Documents/Okilum unsaved drafts/` before the state is removed. Drafts equal to
  the saved file are dropped. The drafts folder is never removed with its
  root (#3307), even while it does not exist yet: roots and stale search
  sessions (also the startup sweep) are emptied around it, a linked folder
  stays a link, a linked journal keeps its target, and a folder that cannot be
  fully listed keeps every root. Then each journal (`*.json`, any case, a
  journal write in flight `.tmp*`, and the `.okilum-save-*.prepared`/
  `.previous`/`.raced` copies an interrupted Windows journal write leaves) is
  settled on its own, in the folder the path resolved to when a link on the
  way is gone. A journal is removed only when it equals its note (and has no
  pending input, such as an Undo back to the saved text) or its export was
  written to a new file, flushed (`fsync` of the file, of its
  folder and of every folder the export created; one failed folder flush
  keeps every draft) and read back unchanged; removal moves it aside under a
  name unique to this uninstall and compares it again, so a revision a
  still-running editor published meanwhile is settled in turn, never removed
  unjudged. Every other journal stays: an export that fails (folder not
  writable, full volume, the folder name taken by a file, a name the volume
  refuses, an export folder inside anything uninstall removes, including the
  macOS post-quit Library folders, Velopack's install folder and its
  `%TEMP%\velopack_BeFeast.Okilum`), a journal
  the editor itself would not read (unreadable, garbled, or missing `path`,
  `base` or `text`), a journal that is a link. Beside the journals only the
  editor's bookkeeping (`*.lock`, `source-history`) is removed;
  folders left only for the drafts go once empty, and the macOS post-quit
  cleanup never removes a Library folder that holds the state folder, the
  drafts folder or a linked journal's target. A drafts folder linked into
  Velopack's install folder is not supported: Velopack empties that folder
  after the hook. The user is told which drafts were kept and where: Linux prints
  every one and exits 1; macOS first saves every open editor or makes its
  latest text a durable journal (the update-restart boundary; if that fails,
  nothing is removed), leaves the emptied drafts folder for the editors that
  run until quit (the post-quit cleanup removes it when still empty), then
  shows a warning before it quits (an
  `osascript` alert when the window is gone). After quit, the detached cleanup
  lists any additional journals it finds, including interrupted journal
  writes. It leaves their bytes in place and stops cleanup if it cannot verify
  the paths that hold them. Windows first starts a
  read-only helper, before the Sync stop and the purge, that lists the
  journals still in the drafts folder from disk once Update.exe has exited,
  so a hook that fails, refuses to purge (Sync could not be stopped; Velopack
  still removes the app) or is ended by Velopack's 60 s hook limit is
  covered; if it cannot start, the removing cleanup gives the notice, and if
  that cannot start either, the hook shows the message itself.
- **Inside vaults:** `.okilum-save-*` / `.okilum-create-*` transient files may
  remain after a crash. They are part of the vault and are never deleted
  automatically.
- **Saved untitled files:** a new untitled file is saved where the user picks;
  the suggested folder is `~/Documents` (or home). These are user files, outside
  the app's owned data, and uninstall keeps them. Unsaved untitled drafts live
  under the state directory and are removed with it.
- **Sync destinations:** folders selected or created in the native directory
  dialog are user vaults, outside the app's owned data. The picker does not
  compute a separate home-based destination root; uninstall keeps these vaults.

## Windows (Velopack, per user)

For an installed copy, use **Okilum → Settings → About → Uninstall Okilum…**.
After confirmation, Okilum saves or journals open edits. It then resolves
the install root that Velopack will delete and checks it against the
retained Sync folders and unsaved drafts, including linked targets. If
these checks pass, Okilum stops Sync and unregisters its task. Okilum
protects any edits made during the stop before starting Velopack's
uninstaller. If the handoff fails after the stop, Settings explains that
Sync was turned off if it was set up and how to turn it back on.

**Windows Settings → Apps → Okilum → Uninstall** runs Velopack directly.
Velopack proceeds with install-root removal after the callback. Use the
in-app action to check for retained data under a moved install root before
Velopack starts. The hook removes each Explorer, Markdown Open With and
`okilum:` registration whose command points to this copy's executable.
Velopack removes its shortcuts.

The installer adds the console launcher to your user PATH. Open a new
PowerShell or Windows Terminal session to run `okilum .` from a vault directory.
After uninstall, open a new session for the PATH change to take effect.

Before the app-data purge, the hook resolves the kept Sync paths and purge
roots canonically, including junctions, symlinks, 8.3 names and case. A root
that is itself a junction or symlink is left when Sync's identity is reached
through it. Otherwise the purge removes only the link. An unresolvable path
stops the data cleanup before Sync is touched. On an enrolled installation,
the Sync controller authenticates the stop, verifies the supervisor's reply
and exit, then unregisters the task. The identity, Syncthing configuration
and journals in `%LOCALAPPDATA%\Okilum\Sync\` and
`%LOCALAPPDATA%\Okilum\SyncDirect\` stay. The hub receives no removal
request. NTFS compares names without case, so the purge empties the state
root `%LOCALAPPDATA%\okilum\` around those folders.

The hook limits the time spent on registry cleanup, retention and Sync
checks, data cleanup and warning delivery within Velopack's 60 s cap. A
failed or timed-out Sync check skips the app-data purge and shows a Sync
warning independently of the drafts notice, normally after Velopack exits.
The separately staged Sync task may remain registered and syncing.
Reinstalling Okilum lets you check or repair Sync in Settings before
retrying the in-app uninstall.

| Item | Path / key | Removed by |
|---|---|---|
| Install root | `%LOCALAPPDATA%\BeFeast.Okilum\` (`Update.exe`, `Okilum.exe`, `current\`, `packages\` update cache) | Velopack |
| Uninstall entry | `HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\BeFeast.Okilum` | Velopack |
| Shortcuts | Start menu and desktop `Okilum.lnk` | Velopack |
| Console command | `current\cli\okilum.exe` in the install root, its directory in `HKCU\Environment\Path` (`REG_EXPAND_SZ`), and the ownership record in `HKCU\Software\BeFeast.Okilum.CliPath` | Velopack removes the file. The hook removes its recorded PATH entry and ownership record, then broadcasts the environment change. A pre-existing PATH entry is kept. |
| Markdown Open With | `HKCU\Software\Classes\BeFeast.Okilum.Markdown`, value `BeFeast.Okilum.Markdown` in `HKCU\Software\Classes\.md\OpenWithProgids` | hook, when the ProgID command targets this copy |
| Explorer context menus | Okilum verbs under `HKCU\Software\Classes` | hook, when each verb command targets this copy |
| `okilum:` links | `HKCU\Software\Classes\okilum` (installed build only; the portable ZIP registers nothing) | hook, when the protocol command targets this copy |
| Notification identity | `HKCU\Software\Classes\AppUserModelId\com.befeast.okilum` | retained as a shared identifier for every copy |
| State and search index | `%LOCALAPPDATA%\okilum\` (state files, `editor-drafts\`, `link-moves\`, `sidebar\`, `reminders\`, `reader\<sha>\` index, `reader-diagnostic.log`, `windows-update-channel`, `windows-update-verified`), except `Sync\` and `SyncDirect\` | hook |
| Sync task | `Okilum-Sync-<instance>` in Task Scheduler and its `\\.\pipe\Okilum-Sync-…` pipe (only after Sync was set up) | Settings preflight and hook, stopped and unregistered before app data is removed |
| Sync identity | `%LOCALAPPDATA%\Okilum\Sync\`, `%LOCALAPPDATA%\Okilum\SyncDirect\` | kept, so a reinstall pairs as the same device |
| Config | `%APPDATA%\okilum\` (`reader-layout.json`, `appearance.json`, `reader-runs\`) | hook |
| Search sessions | `%TEMP%\okilum-search-session-*` | hook; startup sweeps stale ones |
| Crash dumps | `%LOCALAPPDATA%\CrashDumps\okilum.exe.*.dmp` | detached cleanup after a verified purge |
| Velopack's per-app log | `%LOCALAPPDATA%\velopack\velopack_BeFeast.Okilum.log` (Velopack writes it after the hook); the `velopack` folder only if then empty | hook, by a detached cleanup that waits for `Update.exe` to exit |
| What Windows records about the app | values under the actual install root in `HKCU\Software\Classes\Local Settings\…\Shell\MuiCache` and `HKCU\…\AppCompatFlags\Compatibility Assistant\Store`; `velopack.BeFeast.Okilum` / `com.befeast.okilum` in `HKCU\…\CurrentVersion\Search\JumplistData`, `…\Start\TileProperties\W~<id>` and `…\Explorer\UserAssist\{…}\Count` (names in ROT13); `okilum_okilum` and `BeFeast.Okilum.*` in `HKCU\…\CurrentVersion\ApplicationAssociationToasts` | the same detached cleanup, matched by exact name |

There is no Run key, service or Credential Manager entry. The only scheduled
task and named pipe are Sync's, above.

Acceptance on a clean profile: `scripts/uninstall/windows-snapshot.ps1 -Out before.txt`
before install, use the app, uninstall, snapshot again, then
`scripts/uninstall/diff.py before.txt after.txt --vault <vault>`. It lists every
added entry and fails on anything named after Okilum outside the vault and
the exported `Okilum unsaved drafts`. Names are checked only below the home
recorded in the snapshot, so a QA home whose path says okilum is fine.

Velopack's uninstaller ends with an "uninstall complete" dialog. It removes
`Update.exe` and the install folder about 3 seconds after that dialog is
closed, and the detached cleanup runs then too; until someone clicks OK, both
are still there. Acceptance therefore closes the dialog like a person would. If the hook cannot
identify its updater, the process query fails, or the updater is still running
when the wait expires, the helper leaves Okilum's detached cleanup records in
place. It logs the reason to `%TEMP%\Okilum-uninstall-cleanup-*.log` and still
shows any pending Sync or unsaved-draft notice.
A build installed from a branch's `Setup.exe` updates itself within a minute
when its channel (stable unless `windows-update-channel` says `beta`) has a
newer version, so the uninstall hook that runs is then that build's. Check
`current\okilum.exe`'s version before uninstalling.

Known residue owned by Windows or Velopack, not by Okilum: Velopack's shared log
`%LOCALAPPDATA%\velopack\velopack.log` (written by `Setup.exe`), Update.exe's
`velopack_BeFeast.Okilum.log` in the same folder, and
Explorer's `Recent` entries. The acceptance snapshot lists them separately.

## Linux (Arch package `okilum`)

Remove in this order, as yourself:

```sh
okilum --uninstall-data     # per-user data; asks once, keeps your notes
sudo pacman -Rns okilum     # the package
```

- **Package files**, removed by pacman: `/usr/bin/okilum`,
  `/usr/share/applications/okilum.desktop`,
  `/usr/share/icons/hicolor/*/apps/okilum.*`, `/usr/share/licenses/okilum/`.
  The package's `okilum.install` lists the remaining per-user folders on
  `post_remove` (the binary is already gone by then). pacman runs as root and cannot reach each
  user's home, so it does not delete per-user data itself.
- **Per user**, removed by `okilum --uninstall-data` (`--yes` skips the one
  confirmation):
  - `${XDG_STATE_HOME:-~/.local/state}/okilum/`, `${XDG_CONFIG_HOME:-~/.config}/okilum/`
    (Brain profile and outboxes too), `${XDG_CACHE_HOME:-~/.cache}/okilum/`;
  - `/tmp/okilum-search-session-*` and `/tmp/okilum-sync-enrollment-<uid>`.
- **New draft shortcut.** The state directory holds `draft-shortcut.json`.
  For a recorded GNOME or KDE binding, uninstall uses the same desktop backend
  as Settings to unregister it before purging that preference, lists it in the
  confirmation and prints a `Removed …` line for it. KDE removes the
  owned marker-bearing `${XDG_DATA_HOME:-~/.local/share}/kglobalaccel/com.befeast.Okilum.NewDraft.desktop`;
  GNOME removes Okilum's custom GSettings entry ("Okilum: New draft").
  - Hyprland: whatever the preference records, uninstall checks
    `${XDG_CONFIG_HOME:-~/.config}/hypr/` and removes Okilum's binding file
    (`okilum-new-draft.lua` or `.conf`, only with the bytes Okilum wrote) and
    its marked include block in `hyprland.lua`/`hyprland.conf`, lists them in
    the confirmation, and leaves anything it did not write.
    The state directory also holds `draft-shortcut-hyprland-reload-pending`
    (a binding change Hyprland has not been seen to reload); the state-directory
    purge removes it.
    Okilum stages each Hyprland edit as a `.okilum-new-draft-*` file beside the
    file it changes. After an interrupted write, or when a displaced entry could
    not be restored, such a file can remain there. For a symlinked
    `hyprland.lua`/`hyprland.conf` that is beside the symlink's target, which can
    be outside `hypr/`. Uninstall leaves these files in place because they can
    hold the user's config; delete them by hand once checked.
  - A portal binding has nothing for uninstall to remove. GNOME 48+ and KDE
    portal backends keep their own per-app-id record of the shortcut, and the
    GlobalShortcuts portal has no unbind call. That record never starts
    Okilum; delete it in the desktop's shortcut settings if wanted.
  - If `draft-shortcut.json` cannot be read (damaged, or written by a newer
    Okilum with a backend this build does not know), uninstall still removes
    an Okilum-owned KDE file (its marker proves ownership) and an
    Okilum-owned GNOME entry. When GNOME cannot be checked (no `gsettings`,
    schema or session), it prints a warning naming the file and continues.
  - If the recorded desktop cannot be reached (a GNOME binding with no
    `gsettings` or session bus, as over ssh or on a tty, or a KDE binding after
    switching to another desktop), uninstall prints the error, the preference
    file and the way out, then exits 2. By then the instance check has passed
    and a confirmed, retired `okilum-syncthing-<id>.service` has been stopped
    and unregistered (its unit file unlinked and lifecycle journal updated).
    The app-data purge has yet to run. Settings, drafts, history and caches
    remain. Either run
    `okilum --uninstall-data` again from that desktop session, or remove the
    shortcut by hand (GNOME Settings → Keyboard → Custom Shortcuts; KDE System
    Settings → Shortcuts, or delete the `.desktop` file above), delete
    `draft-shortcut.json` from the state directory, and run it again.
- **Refuses, removing nothing,** while Okilum runs. The instance lock is
  taken before the first deletion and held until uninstall returns. An active
  `sync/setup.json` (not retired) also refuses: remove that Sync connection in
  Okilum → Settings → Sync first, so the hub forgets this computer.
- **Confirmed sync unit.** A current `okilum-syncthing-<id>.service` whose
  file matches Okilum's lifecycle journal is stopped and unregistered, whether
  it is running or already stopped. Any other unit with that name is left in
  place and uninstall stops.
- **AppImage update.** A busy update lock or a backup hard link refuses
  uninstall before app state, the desktop entry, or the `okilum` command is
  removed.
- **Managed Sync bootstrap (#2396):** its runtime, preparation identity and
  Syncthing config live under `<state>/sync/managed/`; the retained selection is
  `<state>/sync/runtime.json`. These are covered by the state root above.
  Its owned `okilum-syncthing-*.service` lives under
  `${XDG_CONFIG_HOME:-~/.config}/systemd/user/`. Installation and uninstall use
  the same `managed_service_directory()` resolver. The Sync controller removes
  its exact owned unit before uninstall may proceed; the shared `systemd/user`
  directory and unrelated services are preserved.
- `okilum.desktop` in `~/.config/mimeapps.list`, if the user chose Okilum as the
  default for Markdown, is the user's own choice and stays. It is harmless once
  the package is gone.

## macOS (`com.befeast.okilum`)

On first launch from `/Applications/Okilum.app`, Okilum creates `~/.local/bin/okilum`
if that name is free. The command uses the app at that path after Sprint or
Sparkle replaces the bundle. If `~/.local/bin` is missing from your login shell's
`PATH`, add `export PATH="$HOME/.local/bin:$PATH"` to your shell's login profile.

Explicit native Sync acceptance uses `OKILUM_SYNC_QA_ROOT` with a separate
`HOME` and absolute `OKILUM_STATE_DIR`. `initialize_native_sync_qa()` reads
`HOME` only to validate that both Reader directories belong to the supplied
private QA profile and do not overlap its Sync controls or synthetic vaults.
It adds no default account root to `app_footprint::roots()`. The profile marker,
`Sync/` and `SyncDirect/` are inside that caller-owned QA root; the acceptance
driver stops its owned processes and retains the profile as evidence. Ordinary
account uninstall does not discover or remove QA profiles or their vaults.

Okilum → Settings → About → **Uninstall Okilum…** shows one confirmation with
what goes and which vaults stay, then:

0. identifies the running Okilum bundle and checks whether macOS allows deleting
   it. Then it stops Sync on this Mac if it was set up (#588): the signed helper gets an
   authenticated Stop, its exit is captured, the retirement is recorded and the
   `com.befeast.okilum.sync` login agent is unregistered
   (`sidecar::macos::bootstrap::disable_current_app`, decision in
   `sidecar::macos::uninstall`). The agent is checked even when Sync's state
   folder is missing: with no journal it is unregistered only while launchd runs
   no helper. Sync's identity, Syncthing
   configuration and journal in `~/Library/Application Support/Okilum/Sync/`
   stay, and the hub is not told. If Sync cannot be stopped (helper not
   answering, unconfirmed registration, unfinished update or another pending
   operation), the uninstall stops here and **nothing** is removed. Before the
   stop, the purge is planned: the kept Sync paths and every root are resolved
   canonically (symlinked HOME/XDG folders, case-insensitive names), and a
   path that cannot be resolved also refuses the uninstall. No other Sync
   action of the app runs from here to the quit: Sync admission is closed
   (Settings, background serving, forwarded `okilum sync` commands and the
   post-update helper restart refuse, even when already queued), background
   Sync is suspended and the Sync action lock is held across the stop and
   step 1. A refused uninstall reopens admission;
1. uses the macOS Trash API to move the running bundle to the Trash. If macOS
   refuses the move, Okilum shows the error, stays open and preserves user data
   (#3310). After macOS confirms the move, Okilum exports unsaved drafts to
   `~/Documents/Okilum unsaved drafts/` and removes the
   roots: `~/Library/Application Support/com.befeast.okilum/` (state),
   `~/Library/Application Support/okilum/` (config, except `Sync/` and
   `SyncDirect/`: on the default case-insensitive volume this is the same
   folder as `Application Support/Okilum`, which holds Sync's retained
   identity; a symlinked root that leads there is never followed and stays as
   it is), `~/Library/Caches/okilum/`
   (search index), `~/.config/okilum/` (Brain), `$TMPDIR/okilum-search-session-*`,
   and `~/.local/bin/okilum` if it carries Okilum's launcher ownership header;
2. quits, and a detached cleanup waits for the process to exit, then removes:
   - preferences with `defaults delete <bundle id>` (cfprefsd caches them, so the
     plist alone is not enough) and `~/Library/Preferences/<id>.plist`;
   - `~/Library/Saved Application State/<id>.savedState` (written by AppKit on quit);
   - `~/Library/HTTPStorages/<id>[.binarycookies]`, `~/Library/WebKit/<id>`;
   - `~/Library/Caches/<id>/` (Sparkle's update cache);
   - `~/Library/Logs/DiagnosticReports/okilum*`;

The bundle id is read from the app's `Info.plist` before the move, so the QA build
(`com.befeast.okilum.intel-qa`) cleans its own domain; anything that is not
`com.befeast.okilum[.*]` is left alone. Moving the app to the Trash alone
cannot clean these up. The only login agent is Sync's, unregistered in step 0;
there are no keychain items. LaunchServices forgets the document types and the
`okilum:` URL scheme with the app.

### AppImage desktop payload (#1716)

Ordinary primary-instance AppImage launches silently refresh the owned launcher
and icon off the UI thread through `okilum_appimage::desktop::install`. Help,
build-info and active AppImage acceptance fixtures do not install them. Shortcuts
exec a stable launcher under the data root. That launcher runs the chosen install
while it is still executable, then the managed image, so moving the image does
not leave the old absolute path in the desktop entry.

`--uninstall-data` lists and removes only the helper-owned files after its
existing running-instance/Sync checks and confirmation, even if the image moved.
Paths are under `$XDG_DATA_HOME` when that variable is non-empty and absolute,
otherwise under `~/.local/share`:

- `$XDG_DATA_HOME/applications/okilum-appimage.desktop`
- `$XDG_DATA_HOME/icons/hicolor/scalable/apps/okilum-appimage.svg`
- `$XDG_DATA_HOME/okilum/okilum-desktop-launch`

The user desktop database and shared hicolor icon cache are refreshed when the
tools are available. Shared caches and other applications' icons are retained.

An empty or relative `XDG_DATA_HOME` uses `~/.local/share`. A previous owned
desktop entry, icon and launcher left there are removed when the active root
is elsewhere; foreign files and symlinks are left in place.
Foreign payloads are refused and reported; distribution launchers are preserved.
The optional desktop database refresh does not change default handlers.

## Linux Sprint (explicit development build)

The `linux-sprint` feature requires `OKILUM_SPRINT_BUILD=1` and a `Sprint `
release version; default/release builds do not enable it. Before other startup
work, it sets state to `~/.local/state/okilum-sprint` and XDG config/cache/state/data
and temporary sessions to subdirectories there. The existing `roots()` inventory
therefore resolves only these private roots. Credential keys have their own
`okilum-sprint:` prefix. This build neither starts the AppImage updater nor
installs the ordinary desktop registration. Its ordinary `--uninstall-data`
entry refuses, so it cannot remove production registrations or Sync services.

The Linux Sprint installer owns only `~/Applications/OkilumSprint.AppImage` and
`~/.local/share/applications/okilum-sprint.desktop`. To retire Sprint, quit it,
remove those two files, and preserve/export any unsaved drafts before deciding
whether to remove its private state tree. `~/Applications/Okilum.AppImage` and
ordinary Okilum data/registrations are outside that inventory. Vaults opened
explicitly in Sprint remain the user's canonical files, with ordinary editing
and save/recovery guards.

Linux managed AppImage (#2100): `$XDG_DATA_HOME/okilum/Okilum.AppImage` (or
`~/.local/share/okilum/Okilum.AppImage` when `XDG_DATA_HOME` is unset, empty or
relative), its `.appimage-owner` marker, `.appimage-build` and `.appimage-build-incoming` records (#2455, #3326),
`okilum-launch` recovery wrapper (#3309), installation lock, durable
`.Okilum.AppImage.apply-state` transaction marker, and the owned
`~/.local/bin/okilum` symlink are removed by `--uninstall-data` after the
existing quit/Sync guards.
The managed directory's private updater stages (including retained rollback
images) and update lock are removed too. An active updater or live unconfirmed
update probe prevents removal; its replacement and recovery data remain intact
until the transaction finishes.
Foreign launchers, foreign command files, and unmarked installed images are refused,
never deleted.
The shared `.local/bin`, `.local/share` and legacy `~/Applications` directories
are not recursively removed.
