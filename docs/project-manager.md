# Project Manager chat

macOS and Linux now share the native T3 session (#2516 / #2522). See
[Mac native Manager](macos-native-manager.md) for pairing, parity, timing and
acceptance. Older platform-specific sections below describe earlier slices.


## Linux Manager workspace (#2098, #2104)

With Agents enabled, macOS and Linux open a native conversation over T3 WebSocket v2.
The panel shows only `binding.manager.thread_id` for the current project
(#2203, 1 November scope override). Its ordinary title, transcript, composer,
model selection and runtime actions all belong to that configured Manager.
Other conversations and new threads are opened in T3 through **Open in T3**;
there is no embedded thread dropdown, search, New thread or return control.
The separate Okilum project picker still switches projects and their Managers.
The native connection, history, questions, approvals, Stop, attachments and
per-origin/project/thread durable drafts retain their existing contracts.

The chat header shows the current model in a compact dropdown and a one-word
connection/run status. Selecting a model requires **Apply** and a confirmed
server readback. Model options do not resize the history or composer. Messages
and run state arrive through the retained subscription without reloading;
scrolling away preserves position and **Jump to latest** resumes following.
Thread IDs, credential details and scheduler limitations are available only
through **… → Diagnostics**, outside the conversation.

The Linux composer starts with three visible lines, grows up to ten, and then
scrolls within the draft. Enter sends once; Shift+Enter adds a newline. Pasting
multiline text and confirming an active IME composition do not send a message.
The configured Manager supplies the conversation title once. Scrolling
up automatically loads earlier server pages while preserving the retained
history and read anchor. A failed page offers an explicit retry instead of
retrying during every repaint. New messages follow the bottom only while the
reader remains there; **Jump to latest** resumes following after reading above.

Model loading reads a bounded snapshot of the selected thread and the server's
provider catalog. It verifies the project/thread binding before offering any
change; unrelated threads are not loaded to discover one model selection.
Disconnect clears the loading state, and replies from a replaced connection
cannot overwrite the newer request. Existing provider-specific model options
are retained when reselecting the current model.

**Pair** first restores the origin-bound native session from OS credential
storage. A device enrollment already registered there can be exchanged once
and removed after the resulting session is saved. This does not convert MCP
credentials or expand their audience. A fresh device without enrollment still
needs native enrollment; generic browser-native authorization is not provided
by this client. The existing manual recovery is confined to Diagnostics.

Closing Manager, changing server or disabling Agents cancels subscriptions and
revokes the corresponding network lease. Reopening requires a fresh synchronized
thread response before any send is enabled. Reconnect never resends an
unconfirmed command automatically. macOS shares the native Manager (#2522).

The sections below describe the earlier MCP-compatible surfaces and their
incremental history; this Linux workspace supersedes their primary chat UI.

### Open in T3 desktop (#2122)

Linux's **Open in T3** hands the selected thread to the registered desktop
handler using `t3code://threads/<environmentId>/<threadId>`. The environment ID
comes from the authenticated server's `server.getConfig` response and is cached
for that connection; a local environment alias or HTTP origin is not a thread
destination. Failed identity discovery leaves the conversation intact and does
not open a browser. T3's single-instance handler reveals its existing window or
handles the same URI on startup. Machines using a separate T3 profile must
register that profile's launcher as their `t3code` handler.

On sway, Electron can navigate without transferring compositor focus. Okilum
supplements the handoff with bounded, off-thread IPC when exactly one T3 app
window is present. Multiple windows/profiles are left to T3's registered handler;
no title-based choice is made. See the [Linux handoff and parity audit](research/2122-linux-manager-handoff.md)
for warm/cold evidence, the upstream limitation and remaining #2122 scope.

The 22 October [project navigation contract](project-navigation.md) supersedes
the current-note Project button and adds manager-only bindings for minimal
projects. The native transport and chat behavior below remain the fallback.

The approved Linux native-client work (#1787) is incremental. Its
[WS v2 transport boundary](manager-stream-transport.md) is separate from the
current MCP connection; feed projection and Tier 1 actions follow separately.

The Project control in a vault Reader window opens the manager of the area
containing the current note. It reuses the existing `okilum-t3` OAuth MCP
`ManagerGateway` and the implementation from closed, unmerged PR1427. The approved
contract is the vault spec `specs/2026-10-18-okilum-t3-managers.md`, including its
18 October decision24 limitation. Okilum remains a remote control; the manager
and its executors run in T3. Ordinary notes remain available when Project closes.

The nearest area's `ops/project.toml` (legacy `ops/project.yaml` while TOML is absent) must already contain the explicit version1
`t3` binding with environment alias, manager project/thread and executor project.
An absent binding displays “not connected”; Okilum neither creates T3 resources
nor guesses a newer manager. A changed binding gets a separate view. Drafts for
an unchanged binding survive note navigation and closing/reopening Project.

Settings → Agents and T3 owns the app-wide sign-in (#1758), described in the
[connection contract](project-navigation.md#one-authenticated-connection-per-app-1758).
It checks and reuses the origin-bound OS credential, offers authorization and
retains callback recovery after timeout. Mac sign-in shares the Manager panel's
app-specific WebKit store; other platforms use the system browser. Only origins
are saved in application state, and explicit project server overrides stay separate. Polling loads history and refreshes growing
replies by item ID, including text chunks. Before enabling Send, the server must
confirm that the manager belongs to the manifest's project. Expired/revoked
credentials stop polling and disable sends with a reconnect explanation. An
unreachable server preserves the previous history and retained messages while
polling retries; other failures are shown explicitly.

A send persists its operation identity outside the rebuildable index before
network dispatch. An interrupted response leaves an unconfirmed operation;
explicit Retry reuses that identity, including after restart. An acknowledged
operation is not resent. If preparing a new intent fails, its composer text is
kept even when an older operation has identical text. A receipt means accepted
or queued, not that the manager completed the task. Questions stay in T3, with an
Open in T3 action using the server's actual environment identity.

This slice adds the production Manager view in the default application. The
existing non-publishing `project-ui-harness` remains a test-only fake gateway;
its historical frames do not certify OAuth, send or reconnect against a live
server. Current runtime/human acceptance is pending. No production manager,
vault, token or T3 resource is migrated by this change.

Executor launch/model UI (#1420), isolated onboarding and integrated
acceptance (#1421–1422) remain open. Scheduled-task model following is unsupported;
a thread model change must not imply that task models followed it. The active
manager must not migrate before the agreed T3 scheduler fix and acceptance.

## Executors (#1419)

The Executors segment reads the area’s existing `ops/thread-ids.md` current
registry and projects statuses from its bound executor T3 project. It supports
one `## Current threads` or `## Текущие threads` section (a dated suffix is fine),
one table beginning `Role | Thread` or `Роль | Thread`, and one inline
backtick-quoted `mcp:` ID per row. The sole Manager row must match the explicit
manifest manager. History sections are ignored; duplicate/ambiguous IDs, missing
manager, unsupported format, registries over256KiB or over128 executors fail
visibly instead of selecting a partial registry or guessing ownership.

Registered executors remain under the manager even when T3’s `parentThreadId`
is null. Each matching row shows run status, item count, all linked PRs, pending
question count and Open in T3 with the actual server identity. A registry entry
missing from the bound T3 project is shown as missing. Other T3 threads appear
in an explicit unregistered group with ownership/question status not established.
A failed question read is unknown, never zero. PR actions accept HTTP(S) web
URLs without embedded credentials.

The existing serial manager poll refreshes this segment while it is selected.
**Refresh** also reloads the registry and executor status immediately through the
current authenticated connection, without changing the Manager or starting sign-in.
The separate **Reconnect** action in connection settings is named explicitly and
has no refresh icon. Closing Project deactivates the poller. Metadata/registry errors retain the last
executor projection and manager draft with an error. No area registry, manager
binding, T3 resource or provider setting is written by this read-only slice.
Runtime/live OAuth acceptance and ordinary human UI QA remain pending.

Registry diagnostics name the actual file, physical line and role, including
link-only IDs and a Manager that differs from the project binding. The Thread cell
must begin with one inline ID in backticks, for example `mcp:<id>`; a descriptive
Markdown link may follow it. The existing project-discovery diagnostic (#2068)
and the executor-status parser both explain that repair.

An optional **Kind** column distinguishes `executor` from `reference`. Manager may
use `manager` or a blank Kind; every other row in a typed table must specify its
Kind explicitly. References such as decision conversations do not establish
executor ownership, query pending questions, or appear as unregistered executors.
Without Kind, existing free-form executor roles remain compatible; the reserved
roles `decision-thread`, `Decision thread` and `Decisions` identify references.
Unknown Kind values fail with a file/line diagnostic instead of guessing. No
existing registry is rewritten or migrated. Example:

```markdown
| Role | Thread | Kind |
|---|---|---|
| Manager | `mcp:manager` | manager |
| Editing | `mcp:editing` | executor |
| Architecture decisions | `mcp:decisions` | reference |
```

Scheduler model help uses plain language in Diagnostics only. Executor requests
no longer repeat the internal scheduler/migration notice.

### Thread model controls (#1420, next production slice)

The Manager header and registered, matched executor rows offer **Model**. Opening
it reads the live T3 catalog and the exact thread configuration. Selecting a model
is local; **Apply** rechecks the thread's bound project and current
catalog before calling T3, then shows the configuration read back from T3. A queued
or successful mutation acknowledgement alone is not confirmation. A mismatched
readback, permission error, revoked token or failed request is visible without
changing the manager draft or automatically retrying the mutation. **Refresh** explicitly reads the current configuration after an uncertain result.
Unregistered or missing executor rows do not offer mutation controls.

Reselecting the current provider/model preserves its option overrides. Selecting
a different model clears those overrides and requests T3 defaults. The UI does
not edit model options in this slice; strict readback differences remain explicit.
The header displays the model from the last successful read, which does not
assert that another client cannot change the thread afterwards.

**Scheduled tasks do not follow this model change.** Manager migration and
scheduler acceptance remain blocked under decision24. These implementation
limitations are available in explicit connection diagnostics, rather than in the
ordinary chat layout (#2104). Launch requests through
the manager are the next part of #1420; this slice does not create T3 resources.
Real OAuth/model mutation and human UI acceptance remain unverified by these tests.

### Executor requests through the manager (#1420)

**Request executor** collects a role, a UTF-8 brief file relative to the selected
vault area, an absolute worktree path on the Unix T3 server, a branch, and either
the bound repo project's live default model or an explicit live-catalog override.
The actual bound T3 project's title/root is shown. Local device paths are never
used to open/create remote worktrees. Briefs are limited to 64 KiB; missing,
invalid, escaping or oversized briefs and changed area bindings reject the request
without truncation. Inputs and the independent manager chat draft are retained.

Before sending, Okilum rechecks the manager's project, the bound executor project,
current model catalog and on-disk area binding. It captures the complete brief and
request identity in the existing durable message journal outside the index, then
queues the request to the manager. Okilum does not call `t3_thread_launch` directly.
An unconfirmed send blocks a second intent; use the retained message's **Retry**
in Manager, which keeps the original clientRequestId and complete request payload.
After confirmed delivery a separate new request requires an explicit user action.

A delivered message means **launch requested**, not manager acceptance or a
running executor. The UI says so. The manager is instructed to reconcile ambiguous
launch responses, register the actual thread and report its lifecycle in chat;
the registered executor list shows actual T3 states. Automatic correlation of a
request to manager acceptance and its resulting thread is not implemented in this
slice, and must not be inferred from queue receipts, titles or parentThreadId.
Scheduled-task model following, manager migration and live integrated acceptance
remain pending/blocked as described above. #1420 is not closed by request queuing.

## MCP compatibility (#1759)

Each authenticated MCP connection discovers its scoped `tools/list` catalog once
(with bounded pagination). The catalog is reused by polling and refreshed after
reconnection or a dropped session. Missing `t3_environment_read`, `t3_thread_read`
or `t3_thread_send` gives a compatibility error naming the required tool before
any feature call. Missing optional tools disable only their feature with a named
explanation; no request is sent to a tool absent from that catalog.

Pending questions use `t3_pending_request` with `action: list`. An unavailable
question listing is shown as unavailable, never as a confirmed zero, while
manager history, project verification and message sending remain available.
Model reads use `t3_thread_configure` with only `threadId`; explicit model changes
still require confirmation and separate configuration readback. Brain-local
`t3_target_*` operations are unrelated to MCP tool names and remain unchanged.

The checked-in 27 October input-schema fixture comes from the live manager agent
catalog, not an Okilum OAuth `tools/list` capture. OAuth scopes can filter tools;
real connection and response-shape acceptance remain pending until verified with
an authorized paired client. Fixture tests do not claim live OAuth acceptance.

## Reconnect and token expiry (#1773)

The Manager **↻** control reads the saved credential for the entered origin and
reconnects with initialize and tools/list while that token is valid, including
the final three days. It does not start OAuth or replace the keychain entry after
a successful reconnect. Expired or missing credentials, or a 401 explicitly
reporting `invalid_mcp_credential`, start authorization after this explicit user
action. Network errors, generic 401 responses and missing tools remain visible
errors; they never silently start another pairing flow or discard the credential.
Changing the T3 origin cannot reuse or transmit the previous server's token.

**Sign in again** explicitly authorizes a new connection. The panel shows the
stored token's expiry in UTC; within three days this action is labelled **Renew**.
There is no refresh grant or automatic renewal. A successful new authorization
is saved before subsequent polling, so a later network error does not lose it.
Re-entering a project continues to reuse stored credentials without opening a
browser. Keychain errors remain visible; explicit sign-in can replace a damaged
credential after successful authorization.

When browser approval needs sign-in, the panel explains that a browser sign-in
lasts 30 days and offers **Open T3 in browser** for the entered origin. An already
signed-in browser can approve without a pairing code. The existing 180-second
OAuth callback path and paste-back follow-up (#1758) are separate work.

## Linux virtualized feed (#1787, slice 1)

The 27 October decision explicitly permits a Linux native T3 client for Tier 1.
This first slice keeps the existing MCP gateway, authorization, durable send
journal and question link. WebSocket v2 transport and native turn controls are
later slices. The macOS embedded T3 webview is unchanged.

On Linux the message history uses the vendored MessageScroller virtual list.
Only viewport rows and its fixed overdraw are rendered, including for thousands
of loaded messages. It follows the latest reply until the reader scrolls away;
new messages preserve that choice, and Jump to latest resumes tail following.
Growing replies invalidate only their affected row measurements. Retained send
receipts disappear when their message is projected; unconfirmed operations keep
their original Retry identity.

Poll workers receive the cursor and growing item identities instead of cloning
the loaded conversation. Successful reads apply only unequal items and notify
the panel only when displayed data or connection status changes. The composer
owns its input notifications, and the cached history entity stays independent
of keystrokes. Tests exercise a 5,000-message thread with bounded row rendering,
scroll and streaming behavior, unchanged polling, and real composer input; these
are regression evidence, not live Linux/Hyprland acceptance.

Vendor patch 0095 preserves selection registrations through GPUI cached paint
using an element-state lease that expires on unmount. It also makes clearing an
already-empty selection silent. This prevents selection cleanup from repeatedly
invalidating the cached feed while preserving selectable Markdown and Copy.

## Linux native list appearance and rendering (#1783)

Oleg's 30 October decision retains the native Linux Manager list and **Open in
T3**; embedded-webview R&D is out of scope. User and Manager messages use distinct
neutral surfaces and spacing from the Reader palette. Tool events use a short
plain-text preview and an explicit disclosure instead of eagerly laying out their
Markdown detail. Native WS summaries retain their existing transport/presentation
bounds; this does not claim to expose full remote tool logs. MCP fallback retains
its received detail for expansion. Questions, errors and notices remain visible.

History stays virtualized. Changes only to hidden reasoning or tool detail do not
notify/remeasure the feed when the visible preview and status are unchanged. A
changed preview, status, expanded body or row order still updates normally.
Pairing, sending, approvals and other Tier 1 action authority are unchanged.


## Compact native chat (#2104)

The normal Manager view reserves its space for history and the message composer.
Connection status is one word, Connected or Offline. Connection settings expose
the server and diagnostic details on explicit request. The header model control
opens a bounded, scrollable popover anchored to its button; it never inserts a
form into the chat layout. Model names are left aligned and the current selection
is marked. Esc or clicking outside dismisses the popover without discarding the
draft or confirmed model. Thread IDs, runtime credential modes and scheduler
migration diagnostics do not appear in the ordinary model picker. Applying still
requires explicit confirmation and the same project verification and T3 readback.


## Scoped conversations and retained drafts (#2134)

**Scope override #2203 (1 November):** embedded conversation navigation and
creation are superseded. The panel always uses the configured Manager; other
threads belong to T3. The draft storage contract below remains in force, and
existing drafts are neither migrated nor deleted by the navigation change.

Composer drafts live in application state, outside the rebuildable index and
vault. Their identity is the normalized server origin, project and thread;
server aliases intentionally share a draft. Text changes are serialized to disk
off the UI thread, and application quit waits for pending writes, including
writers from already closed windows. Reconnection and project/Manager switching
retain independent drafts. A prepared send clears only the exact unchanged draft that
was handed to durable message preparation, including its attachment metadata.

The attachment adapter retains display metadata and confirmed asset references,
not credentials, signed URLs, bytes or open file handles. Restart preserves each
row: an unconfirmed upload needs file reselection, and a completed asset may be
reused only for the same confirmed server environment. Slice 4 owns upload/tray
integration; this storage contract does not claim that upload is implemented.
A storage failure is visible and preserves the existing saved record; the user
is told to retain/copy unsaved text before closing. Concurrent writers use
revision checks rather than overwriting another window's saved draft.


## Readable native messages and activity (#2135)

Messages, retained messages and expanded activity share the Reader's selectable
Markdown style and exact code-block Copy action. External HTTP(S) links open in
the system browser. Local file links resolve against the linked local project,
with explicit notices for missing, ambiguous or outside-project destinations;
they never inherit the currently open Reader note's directory. A valid local
note link opens through the Reader, including a heading or `#L<number>` landing.

Tool activity stays collapsed by default. Its bounded input/path/tool preview is
independent of the complete available detail. Disclosure loads omitted output
with `orchestration.getTurnItem` using the original source thread/item and
revision, including inherited activity. A late response cannot replace another
row or conversation. A missing/unsupported/abbreviated response stays explicitly
incomplete; Open in T3 is not treated as completed in-panel parity. Live output
may be refreshed, and terminal revisions replace stale live detail. Proposed
plans preserve all Markdown, and todo lists retain every step and its status.


### Manager visual composition (2026-11-01)

The mounted panel names its identity **Manager** once. Section navigation uses **Chat**, **Rules** and **Skills**; the conversation tab must not repeat the identity heading (#2463). Identity, section tabs, status, options and Open in T3 share one 40 px header row above every section (#2748). When the panel is too narrow for all of them, the row degrades in a fixed order: the status label collapses to its colored dot (label on hover), the Manager title is dropped, Open in T3 moves to the top of the options menu, the tabs shrink, and at the narrowest the three tabs become one button naming the current section whose menu lists Chat, Rules and Skills. Section navigation, the status dot and the options menu are always visible, nothing overlaps or clips down to the minimum panel width, and the tabs and actions stay in keyboard tab order.

### Local instruction Rules (#1590)

Rules lists local ancestor instruction files and their imports in discovery
order. A repeated canonical source remains a reference to its first occurrence,
with no second source payload, byte/token charge or duplicate-text flag. Cycles
and unavailable imports retain visible diagnostics. Provider-specific candidates
remain visible with unknown precedence; their bytes are separate from the unique
instruction totals. This inventory cannot establish what a remote agent loaded.

Exact duplicate lines and similar wording across distinct instruction sources
are flagged separately. Similarity uses normalized word overlap and a bounded
heading edit comparison; each hint names the peer file and line. These are
review hints, not semantic-equivalence or contradiction verdicts. Analysis limits
produce a visible partial-analysis message without truncating source snapshots
or changing their totals.

The list scrolls within the project panel while the Manager header stays fixed.
Open read only shows the discovered snapshot; returning to layers retains the
list position. Rules never writes the instruction files.

The generated [workspace concept](https://pomoi.co/f/88b2efbd-aae4-4eea-ad8a-ae015cb393f0/01-workspace.png) and [model-selector concept](https://pomoi.co/f/c0a007cd-f9cd-45c7-85b5-dc1d1ef825aa/02-model-selector.png) guide the native composition. They are design references, not product screenshots or acceptance evidence. Their synthetic avatars, tasks and model metadata are not app features.

Manager shares one typography and spacing scale across its compact identity header, readable message history and single message surface. Active status/current request and the exact run-scoped Stop action belong above text entry inside that surface. Attachments, the real model control and Send/mode disclosure belong to its wrapping toolbar. Composer observes its owning ProjectView for confirmed model/catalog state; ordinary keystrokes remain local to Composer and do not invalidate history.

The window-bounded model selector separates readable provider/account identities and virtualized model discovery from the current model's supported descriptor options. Existing authenticated warmup, zero RPC on open/close, favorites, keyboard mapping and confirmation semantics remain authoritative. Colors use the live app palette, not the generated illustration's invented branding.

Source, Linux headless regressions, published beta and actual native rendering are separate evidence. The stopped native harness is not resumed by this composition change; visual acceptance remains open until actual product rendering is available.

Screenshot feedback #2236 fixes the selector to one window-relative size and origin; provider, Favorites, query, loading and descriptor changes only update its finite scrolling content. Settings begin with their supported section labels. Account suffixes sit beside original artwork. The empty composer starts at one line and grows with text; Send is an icon-only control with explicit enabled/disabled colors, tooltip/accessible mode meaning, and a subordinate disclosure. Generated and headless evidence still do not imply native visual acceptance.


### Model selector polish (2026-11-05)

The selector keeps its viewport-stable surface while placing its title, search,
refresh and close actions in one compact row. Search is a rounded neutral filled
field, capped at 320px, with a subtle focus ring. The 208px named provider rail uses the same full-width content row
and 18px icon slot for Favorites, accounts and Selected model; normal account
names such as “Claude → Astra” fit beside their account suffix. Longer account
names wrap within their row instead of being ellipsized. Small windows
retain the compact rail and stacked settings.

Settings use the exact selected instance/model's `optionDescriptors` and their
advertised values, with no provider-wide reasoning ladder. Empty select controls
are hidden. Draft-only values appear only when their semantics are implemented:
Claude's explicitly advertised `ultrathink` edits the visible draft; an advertised
ordinary `ultracode` remains an ordinary option. Unknown prompt instructions are
hidden rather than treated as Ultrathink. Model changes rebuild the settings,
including removing Reasoning when the new model has no such descriptor. Muted
section labels, a compact Default tag and a checkmark distinguish defaults from
the selected value. Existing keyboard mapping, favorites and confirmation remain.

The second screenshot pass removes the duplicate model identity/settings header:
the confirmed selection remains in the model list and settings start with their
section labels. Tight 28px choice rows leave seven reasoning levels and Fast Mode
visible together at the default dialog size. Longer descriptors and smaller
windows scroll independently, with a settings scrollbar; the final choice remains
reachable. Provider and model rows share a 44px minimum rhythm, the Selected model
action aligns with the provider rail, and shortcuts use quiet secondary text.
The normal model count/settings-available status line is omitted; loading,
connection and error messages still appear when relevant. The outer surface keeps
its viewport-relative geometry across those states. GPUI geometry regressions do
not establish native visual acceptance.
