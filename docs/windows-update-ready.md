# Windows downloaded-update affordance (#683)

Proposed bounded implementation; this document does not enable the behavior.
Installed Windows releases should announce a completed download once, with a
quiet bottom overlay: **Update ready** and **Restart**. Dismissal does not discard
the package. About and the existing Check for Updates entry retain access to the
same ready state. Linux continues to use pacman; macOS retains Sparkle.

## Existing behavior and implementation boundary

`updater/windows.rs::check(false)` downloads on a background thread but discards
its result. Manual checks use a Win32 message box. `get_update_pending_restart()`
already identifies a downloaded package, so readiness must derive from that
package, not from a successful feed check or an available-but-incomplete download.

Track downloaded-package identity in a small platform-independent ready-state
model; retain the existing background check/download serialization. Publish ready
changes onto the GPUI thread and refresh windows. Deduplicate notifications by
package identity across checks and windows; render in the active Reader. A later
Reader must still observe readiness if the download completed before it existed.
Keep readiness after toast dismissal and clear it only when the package is no
longer pending. Never run package or network I/O in a render callback.

Use the existing bottom notification layer, without shifting document layout or
creating a second modal. Give the ready notification a stable identity and an
explicit dismiss action and the normal four-second lifetime; do not replace a Trash/Undo action or a recovery notice.
About and Check for Updates show **Restart to update** when ready. Errors remain
visible on explicit interaction; failed background checks do not spam notices.

## Restart transaction

1. On explicit Restart, serialize the request and revalidate the pending package.
2. Run `reader_editor::protect_all_for_quit` for every open editor. If protection
   fails, remain open and show the failure; do not arm the updater or lose edits.
3. Persist normal window/vault/note/history state and prepare supported relaunch
   arguments. Preserve single-file launches and normal multi-window restoration;
   do not pass obsolete installer flags or assume one active vault is all state.
4. Use Velopack `wait_exit_then_apply_updates(..., restart=true, args)`, then normal
   GPUI quit. Its immediate `apply_updates_and_restart` helper calls `exit(0)` and
   would bypass normal shutdown. The wait helper itself times out after 60 seconds,
   so complete blocking preparation before arming it.
5. If arming fails, stay open with ready state intact and permit an explicit retry.
   A duplicate click must not spawn another updater. No automatic forced exit.

## Delivery and evidence

- PR 1: state model, Windows event delivery and guarded restart, tested with an
  injected updater. Cover download failure, ready before first window, duplicate
  checks/clicks, multiple windows, dismissed toast, pending-package disappearance,
  editor protection failure and updater-arm failure. Assert call order.
- PR 2 only if needed: shared ready UI and restoration gaps found in PR 1.
- Linux light/dark screenshots use an injected ready state and are labelled UI
  fixtures; Linux must never expose a functioning Windows restart action.
- Windows cross-build validates compilation; native installed N -> N+1 acceptance
  must verify draft/vault/note/window restoration, failure recovery and one restart.
  A Linux fixture or portable ZIP is not evidence of successful Velopack apply.
- One PR-Agent review per implementation PR, required CI and normal release flow.
  No changes to M4, its VPN window, installer signing or release cadence.

Estimate: 1–2 executor days plus installed Windows QA. The critical gate is a
normal safe quit after arming the updater, not merely showing a clickable toast.

## Exact window restoration (#2385)

Restart now carries each live Reader window's current target explicitly, including
single-file viewers. Windows and Linux AppImage share `update_restart_args`:
`--restore-vault-window ROOT NOTE` repeats once per vault window (including duplicate
windows of one vault), and `--restore-quick-window ROOT NOTE` once per quick viewer
or folder view (empty `NOTE` for a folder view). `ROOT` is the folder the window was
opened with, so a document in a subfolder does not narrow it (#3124). The older
`--restore-file-window ABSOLUTE_PATH`, written by builds before #3124, is still read
and roots that window at the file's folder.
These internal options supersede inherited launch targets. Startup reuses the normal
vault session restoration and creates separate quick-viewer windows, even if a file
is inside an already restored vault. It does not ask users to close other windows.
Missing single files produce an open error; restoration never creates a replacement.

Sparkle relaunches without application arguments. After the final editor guard and
UI-state flush, macOS atomically writes the same target list to a one-use
`update-restart-windows.json` in Reader state, outside disposable indexes. Normal
startup consumes it before ordinary vault restoration. A failed installation
continuation clears the handoff and keeps the application open. Ordinary Quit
with a prepared update creates no relaunch handoff. Ordinary startup continues
to record vault windows only.

Every platform keeps the existing `protect_all_for_quit` boundary: save current
editor contents or retain the latest durable recovery draft, including canonical
conflicts. Failure to protect a draft stops restart before updater arming. Recovery
copies remain available through the existing Recover notes flow; restart does not
silently discard an unsaved single-file editor.

## Failed installs after Restart now (#3756)

Velopack's `Update.exe apply` shows no error dialog. If it cannot install the
package, it starts the previous version again and writes the reason only to
`%LOCALAPPDATA%\velopack\velopack_BeFeast.Okilum.log`. The usual reason is that
`<install>\current` cannot be renamed because another process still has it
open. Velopack stops only the processes whose executable is inside the install
folder. A process that just has `current` as its working directory is not
stopped. The rename is retried for about ten seconds, and then the old version
starts.

### Working directory of programs Okilum starts

Okilum itself runs with `current` as its working directory, because GPUI
compiles the packaged `gpui-shaders` relative to it. On Windows every program
Okilum starts that can outlive it begins in the user's profile folder
(`okilum_shell_platform::child_dir`):

- Open in terminal (the PowerShell console and Windows Terminal routes).
- Open in an editor, external block editing, and log source editors.
- Okilum PDF.
- Open with default app and the Explorer fallback of Reveal (ShellExecuteW
  with an explicit directory).

PowerShell's `Set-Location` does not change the process working directory, so
before this an open Okilum terminal blocked every update until it was closed.
Relative paths in a custom editor, terminal or log-editor command now resolve
from the profile folder, not from the install folder. The built-in routes pass
absolute targets.

Remaining exception: GPUI's own `open_url` (links, URLs and other default-app
calls that go through GPUI) calls ShellExecuteW without a directory. A handler
that is newly started that way can inherit `current`. Changing that needs a
`gpui-pre-windows` patch, which needs Oleg's approval.

### Launches during unpacking (#4586)

After the old Reader exits, Update.exe may spend several seconds unpacking
before it replaces `current`. It can stop any copy started from that folder
during this interval. An ordinary launch checks for a fresh restart record
whose installation identity matches its own and a running update helper.
Both are required. When Windows hides the executable path, the process name
alone counts only for the first 60 seconds after the attempt. After that,
only this installation's Update.exe can defer launches. Failure reporting
still treats an unreadable Update.exe path as a running helper, so a manual
start leaves the record for an elevated installer that is still working.
Outside an update, a failed reservation disables auto-apply and lets normal
startup continue.

- A plain activation leaves the saved links alone. After five seconds it
  shows that Okilum is updating. A standalone `--query` or `--index-dir`
  asks the user to retry the command after the update.
- A launch with a target briefly holds the profile lock while appending to
  `update-restart-requests.json` by atomic replacement. It never publishes
  an endpoint or opens a Reader window. Concurrent launches append in lock
  order. A malformed batch moves to a unique `.claimed-<uuid>` sibling before
  a fresh queue is written. If the queue is busy or the write fails, a system
  message asks the user to open the link again after the update.
- A session-local named mutex allows one update-in-progress or retry dialog
  at a time. Other launches skip the dialog. The launch exits on dismissal
  or after ten seconds, so an unattended dialog cannot keep `current` in use.
- A tagged relaunch waiting for the profile holds a separate OS lock.
  Later senders wait for its endpoint instead of taking the profile ahead
  of it. A crash releases the lock automatically.
- If the new Reader already owns the profile, it receives the request by
  IPC. The existing ten-second IPC deadline bounds contention per request.
- The tagged relaunch and Velopack hooks skip the helper check. Only the
  Reader that owns the profile consumes the batch and asks for link consent.
  When the helper exits without relaunching, the next ordinary start takes
  the same batch even during the reporting grace period.

### Reporting a failed install

Each Restart now creates a random alphanumeric attempt id. The record is kept
in the Reader state directory of the session that chose Restart now, as
`windows-update-restart-<id>` (plain text, version 4). It contains both versions,
the arming process id, the attempt id, the installation identity, the time and the length of
Velopack's log at that moment. The id goes first into Velopack's restart
arguments as `--update-restart-attempt <id>`. The Reader command line parser
extracts it with the same rules that consume restore operands, so a restored
file named `--` or `--update-restart-attempt` cannot hide it, and it is never
opened as a vault or file.

1. It is written under a temporary name and renamed into place only after
   Update.exe has started, so a crash or a failed launch reports nothing.
   Temporary leftovers older than 15 minutes are removed at the next arming.
2. Only the start whose arguments carry the attempt id claims that id's file,
   which is Velopack's relaunch. An Okilum opened by hand while Velopack is
   still retrying leaves the record alone. The claim renames the file to a
   name unique to the claiming process, then reads and deletes it. Only one
   start can claim it, and a failed delete cannot report it twice. If the
   relaunch is forwarded to an already running Okilum, nobody claims the
   record and it expires.
3. A start without its own record removes every record that it read as older
   than 15 minutes, or dated more than a minute in the future. It logs one
   `expired` event and shows nothing. A newer attempt has another file name,
   so cleanup never touches it. Leftovers of any kind older than 15 minutes
   are also removed at the next arming.
4. Off the UI thread, the start logs an `update_restart` diagnostic event:
   - `installed`: the new version is running.
   - `not_installed`: the previous version is running. A message box says the
     update was not installed. When Velopack reported the folder in use, it asks
     the person to close the programs Okilum opened before choosing Restart now
     again.
   - `unrelated`: another version is running.

For `not_installed`, the start reads at most 256 KiB of Velopack's log written
after arming. It looks for the Update.exe session whose lines carry one
`[update:<pid>]` prefix and that logged `Command: Apply` with
`WaitPid(<arming pid>)`. Velopack starts the old app before it writes its final
error, so the start re-reads for up to two seconds until that line appears.

- Only that session's WARN/ERROR lines are kept. Every drive, UNC or verbatim
  path, including Rust-escaped `\\` forms, is replaced by `<path>`. Inside a
  Debug string (opened by `"`) the path ends at the closing `"`, with `\`
  escapes skipped. Any other path hides the rest of the line, because `'`,
  `` ` `` and spaces are valid in Windows names. Lines are then cut to
  400 characters, and at most 12 lines are kept.
- When the log is missing, shorter than at arming (rotated), not UTF-8 text
  (UTF-16 is not parsed), or has no matching session, no lines are attached.
