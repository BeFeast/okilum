# Optional features (#2091, #2092)

Okilum starts as a Markdown editor/viewer. Settings → Features contains Agents
(Projects/Board/Manager/T3), Second brain, Sync and Logs. A new profile starts with all
four off, including profiles with old connection records but no feature choices.
Logs (#3598) covers the remote log sources of the ⋯ → Logs section (Kibana, HTTPS
log files); with it off the ⋯ menu has no Logs entry, and turning it off while that
section is shown returns to the Reader. The section opens with Agents off.
Opening local log files stays core. Settings → Logs always shows file:line link
preferences and saved regex definitions. Turn on Logs in that pane reveals HTTPS
log files, Kibana sources, Discover import and source maps in place
(`acceptance/logs-settings-remote.yaml`). Saved sources, regexes and credentials
are kept (`acceptance/logs-feature-switch.yaml`).
Settings → Sync is always visible on Linux/macOS. Selecting it or the main menu’s
Share with another computer… entry enables only Sync on first use (#2419), with
the same failed-save boundary as the welcome action. Opening another Settings
pane does not enable it. During pairing, the journal/channel refreshes every
second without repeated full runtime inventory; ordinary paired refresh is 30 s.
Bundled startup shows “Setting up Sync on this computer…” until authenticated
REST is ready.
Enabling a module reveals its existing entry points immediately; connection/setup
stays at first use. On Linux/macOS, the welcome screen's explicit Get notes from
another computer action also enables Sync and opens its pairing step (#2368).
It does not enable other modules; a failed preferences save keeps Sync off.
Disabling hides module work surfaces (the Sync setup entry remains available) without deleting notes,
credentials, pairing records, project manifests, retained messages or drafts.

Second brain controls the existing managed Workspace on supported builds. Now is
not a module: it is an opt-in sidebar view chosen beside Tree and remembered per
vault in sidebar state, independent of the Second brain switch. Settings → Features
ends with a Now row that says so and names that route (#3513,
`acceptance/features-now-discovery.yaml`); it has no switch and writes nothing.
Modules not shipped on a platform have a disabled
switch and an availability explanation. Existing OS-managed Sync enrollment is
kept; this preference stops Okilum's controller/requests, not an independently
installed system service or another application's Syncthing process.

Choices live in `features.json` in application state, outside vault metadata.
Writes merge one flag under a file lock and replace the file atomically. An
unreadable profile fails closed and stays untouched. If saving an Off choice
fails, access is still revoked locally and the persistence error is shown.

## Lifecycle boundary

`reader_features::enabled`, `access` and the observable `Features` global are the
shared API. All production startup paths install off defaults before opening a
Reader or managed surface. Component fixtures explicitly enable the modules they exercise; profile tests
install the production store. Missing preferences always deny access.

Every enabled period owns a distinct revocable `NetworkAccess`. Clients retain
that permission, and executor futures carry it through thread-local scopes for
blocking descendants. Turning a module off revokes the old period; enabling it
again cannot revive stale work. HTTP/MCP, browser-session, native WS, OAuth,
managed-brain RPC and Sync requests check permission at the transport boundary.
Already issued IO may finish; subsequent requests/reconnects are refused. Reader
selection and editor/search work do not depend on module connectivity. Manager
sockets close, panel navigation is released, polling stops and late Sync results
are discarded. Ordinary update checks and explicit remote document/link actions
are independent core features and are unaffected.

Kibana history, background reconciliation, Discover lookups, and HTTPS file
polls use the Logs period. Turning Logs off stops the sessions and keeps the
rows already on screen with the status “Logs turned off”. After turning Logs
back on, explicitly Refresh or Apply in Kibana, or Start in HTTPS log files,
to connect with the new period. An already issued HTTPS file read may finish,
and its result is discarded.

Regressions cover default/persisted choices, malformed storage preservation,
failed-save local revocation, actual Settings clicks, lazy/disabled Projects with
an enabled positive control (#1521), retained HTTP/native/Sync clients, RPC
permission and scope restoration across executor threads.

## Contextual Agents offer (#2093, #3511, #3512)

With Agents off, an opened folder with a Git checkout (including worktree `.git`
files), a root project manifest, a code/build manifest or top-level source files
receives one inline “Enable Projects?” offer with Enable and Not now. A running local T3 Code
executable is also a relevance signal. Detection reads local filesystem/process
metadata on a worker; it does not start processes, inspect command lines or
credentials, probe ports, resolve hosts or contact T3. A plain notes folder with
no running T3 Code has no offer. Single-file windows have no offer.

A negative result is not final: when the window becomes active again, the same
local check runs once more on a worker, so returning to a plain folder after
starting T3 Code shows the offer. A positive, answered or still running check is
not repeated (`acceptance/agents-offer-t3-return.yaml`).

The offer occupies a fixed footer slot in the sidebar, so its arrival and dismissal
do not move the tree. “Not now” persists for the opened folder using its existing
sidebar state key; older snapshots cannot undo that answer. Settings → Features
remains available after declining.

“Enable” persists Agents on, reveals Projects in the title bar and keeps the
current note open. T3 setup is available when the user first opens Projects.
If the profile save fails, Agents stays off and a settings error appears.

## Contextual Logs offer (#3602)

With Logs off, a vault with saved Kibana or HTTPS file sources offers
“Turn on Logs?” in the same fixed sidebar footer as the Agents offer. If both
apply, the Agents offer appears first. Detection reads the vault's saved lists
on a worker without making network requests.

“Turn on” saves the feature choice and reveals ⋯ → Logs. “Not now” is remembered
in sidebar state for that vault. Vaults without saved sources have no Logs offer.

Opening an `okilum://logs` link (saved Kibana source or Discover link) while Logs is
off does not open the Logs view silently or fail (#3599): the window shows an inline
“Logs is off” offer with “Turn on Logs” and “Not now”. “Turn on Logs” saves Logs on
and opens the link's source with no other setup; “Not now” leaves the current note as
it was.

## Contextual Sync offer (#3550)

When Sync is off, a desktop Reader for a network or remote FUSE vault shows
“Keep a local copy?” in the sidebar. The offer uses the existing background
mount detection. Either response is saved for that vault in application sidebar state.
“Set up Sync” opens the existing Sync settings entry and gives it the same
first-use consent as choosing Sync from the Settings sidebar. The user still
chooses whether to pair and which vaults to share in the existing setup.

### Local destination for the copy (#3551)

“Choose folder…” in the same offer opens “Local copy of this vault”. The
person names a folder on this computer (default `~/Okilum/<vault folder>`;
`~` is expanded). Okilum checks it off the UI thread as it is typed, with the
rules in `okilum_core::local_copy`, and refuses:

- a path that is not absolute, or `..` below its existing part;
- the vault itself, a folder inside it (also through a symlink), or a folder
  that contains it;
- a folder on a network share or remote FUSE mount (the same detection the
  Reader uses for network vaults);
- a file, or an existing folder holding anything other than `.DS_Store`,
  `Thumbs.db` or `desktop.ini`, since it may contain the person's files.

An accepted folder enables Review, which shows “Copy from” and “Copy to”.
Review is read-only. **Create copy** starts the operation after checking the
paths again. The dialog reports files and bytes copied. **Cancel copy** stops
at the next available point, after any outstanding file operation returns.
A cancellation or source read error discards the staging files so **Retry copy**
can start from the same review once the share is available. A destination that
has changed can be reviewed again with **Back**.

The copy retains regular files (including vault settings and attachments) and
empty directories. It leaves behind OS litter and the source root's generated
index, Syncthing marker and version cache. A link or special file stops the
copy with its path so the user can resolve it. A new destination appears once
the staged copy is complete. An existing empty destination keeps its folder
and any OS litter. If something collides during publication into an existing
folder, any complete entries already published stay in place and the dialog
reports where to retry. Existing files are never replaced.

### Open the copy and set up Sync (#3553)

After the copy completes, **Open local copy** opens it in its own Reader
window. **Open and set up Sync** opens the same local vault and its regular Sync
settings. Both actions verify the published folder and the preserved link
identity on disk, so the network vault can already be offline. Closing the
dialog or Settings keeps the local files, and the copy can be reopened from
the vault switcher after its first open.

To connect the copy to a vault another computer already shares, choose
**I already have a pairing link**, complete pairing, then choose the copied
folder shown in the copy confirmation. The normal first-Sync review is required
for the non-empty folder. Previewing or leaving the review keeps both copies as
they were. The copy dialog does not pair a computer or share a folder.
