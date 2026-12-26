# Now feed and vault sidebar

Now opens in the main pane when a vault has no saved workspace. A restart
restores the open feed or note. Explicit file opens and deep links keep their
destinations. With Agents enabled, a configured `start.dashboard` takes
precedence over the default Now page. Single-file windows keep their existing
document-only experience.

Without a feed snapshot Now lists projects, changes and pins. After a restart
these rows first come from the source bank the last session saved; on a first
start they come from the finished scan, before the search data. Until the vault
is accepted the toolbar says `Updating…`, and Now never says that there is no
activity. The accepted rows then replace them, and a scrolled project list keeps
its place. Opening a row whose note was deleted meanwhile fails with the
usual message, as from any other list. A refresh keeps the shown rows; if a read fails they stay, marked
`Not updated`. The diagnostic event `now_rows_drawn` records the first frame
with such rows (`current: false`) and the first with accepted ones
(`current: true`) (#4107).

The sidebar is the file tree, with **Tree | Now** controls in its header; the
tree stays visible alongside the feed. Switching preserves the tree's expanded
folders, cursor and scroll.

A vault with a lifecycle layout opens on its **areas** instead, without tabs
above them, whatever tab was saved:

- An area opens in place, one at a time, and opens by itself for the note that
  is open. Its topics join `state/<area>/<topic>` and `log/<area>/<topic>`, the
  most recently edited first. The count is the number of entries in the Waiting
  section of the area's home note; clicking it opens that note.
- A topic opens its page. It ends with **All notes**: the topic's state and log
  notes and the knowledge related to it. Notes that `scope.exclude` in
  `@Schema/fields.yaml` keeps out of views are not listed; a caption under the
  heading says how many of the topic's notes that is, for example
  `3 notes hidden by @Schema/fields.yaml`. Nothing is shown when none are hidden.
  Before the vault's index is ready the page already shows the sections its note
  holds, and **All notes** says that the list is being prepared. The full page
  then replaces it in one step and keeps the block being read, the focus and the
  current Find match. It waits while text is selected or while Find is open and
  the page is scrolled away from the current match.
  Back, Forward, a relaunch and a split pane return to the same block of the page.
  A generated block is saved by its section and number, with the nearest block of
  the note as the fallback. If the index is not ready yet, the page goes to the
  saved block when its lists arrive, unless it was scrolled in the meantime.
- **All files** at the bottom switches to the tree and is remembered. **Areas**
  under the tree switches back. Files and revealing a folder show the tree only
  until the window closes. **Now** is a row there when Now is enabled.
- The areas are saved with the sidebar state for the first frame of the next
  start. They are not used after an area or the log root changed in the layout.
  The first launch lists topics from the file inventory; dates and counts
  follow with the index.

A saved `left_mode: now` opens the feed in the pane beside the tree. Older window layouts without
`sidebar_tab` fall back to the per-vault preference and then the default.
Vaults may still show the remembered contextual offer after opening a note
directly. The Vault settings switch opens or closes Now without clearing its
section state.

`start.note` in `.okilum/vault.json` belongs to the older sidebar Now and is
kept only for vaults whose sidebar state still has that `left_mode: now`.
Opening such a vault by its root, without a requested note, puts the start note
in the pane under the feed instead of the last note; selecting **Tree** shows
it. A restart does the same for a vault window without a note of its own in the
saved layout, as when the vault had several windows. Selecting **Tree** also
replaces the saved value, and selecting **Now** does not write it again, so from
then on, as in every other vault, `start.note` has no effect. A missing or
invalid target is ignored. Okilum never changes the field (#4362).

Now keeps the In progress, Changes and Pinned section headers visible, with
counts and collapse controls. In a vault with a lifecycle layout summary in
`.okilum/vault.json`, In progress groups compact context rows by the
typed record's area, kind and status. Each group initially shows four contexts
and an expandable +N preview. The current context stays in that compact set and
is highlighted. Rows use short names, a status dot, note activity or recency,
and M for a bound manager. Context declarations use a typed project or area
note, a project manifest, or an index explicitly declaring a legacy project.

The older 14-day tail starts collapsed. Changes are grouped by day and then by
the same three fields on each note. Both sections display `—` for each missing
field. Changes includes notes under any ordinary folder, even when their
records have no lifecycle fields. Shims, hidden dot-directories, resource
forks, schema and operational bookkeeping stay outside activity. Fifty or more
edits within ten minutes in the same context or parent folder become a batch
row in their group. Each day initially shows at most eight groups.

Pinned uses the existing pin list. A fixed footer shows the file count and a
Tree shortcut. Freshness says `live · snapshot HH:MM` for local vaults and
`NFS · snapshot HH:MM` for network vaults. Both offer Rescan and an actions
menu. A terminal context stays in Changes when recent, and leaves In progress.
A vault without a layout summary keeps its original domain and place groups.

The projection uses accepted source snapshots on background workers. Incremental
batches update its input rows; publication is debounced for 500 ms and guarded
by root, watcher generation and request sequence. Render and mode switching
perform no filesystem IO. Projection and navigation state is derived or application-local. Network roots explicitly show their snapshot time and
Rescan instead of claiming live updates.

Acceptance includes preserved Tree behavior, real-corpus counts and projection
timings (full build <=150 ms; 20-file batch <=10 ms on maestro and M4), and
beta delivery. Tree remains the default unless explicitly changed. Delivery
alone does not prove human acceptance.

## Waiting for me (#2346)

**Waiting for me** sits above In progress. Its rows are the pending questions
T3 reports for each discovered project's bound manager thread
(`t3_pending_request`), never file times or activity. Each row keeps the exact
source: project folder, T3 environment, manager project, manager thread and
pending request ID (shown in the tooltip). At most 20 rows per thread are listed;
the rest is one explicit `+N more` row. The text of each listed question is
read with `t3_pending_request` `read` from the same thread; the row states that
question (the first one, with `(+N more)` when a request asks several), then its
project and freshness. A question whose text cannot be read stays a row titled
*Question · text unavailable*; a failed text read keeps the confirmed text, and a
withdrawn question drops it. T3's pending-request list does not include
approvals, so approvals are not rows. A row opens its project; entering the
project opens that manager thread, where the question is answered.
A row opens only while its question and manager binding are still current; a
rebound or removed manager never keeps the old thread's questions.

A read runs on project discovery, Rescan and when Now is shown, never per frame
and never from Tree. A failed read keeps the last confirmed rows, marked stale
with their confirmation time; an unreachable environment or an incomplete
manifest is its own warning row, and the status line says how many sources are
unavailable. Replies are accepted only for the vault root and read generation
that dispatched them, so a reply for a previous vault, a superseded read, or one
arriving after Now was disabled is discarded. Disabling Now (or Agents) revokes
the in-flight network permission before the next request, forgets the rows and
writes nothing to the vault.

P0 badges are not part of this slice and are not inferred from activity. Unread
state, origin filters, review queues, project Now mode, right-panel changes and
Collections belong to later slices.

## Inline actions (#3297)

When a vault publishes `@views/out/now.json`, Now shows the unified feed.
Reply includes live T3 questions from the exact project manager binding.
A single keyed question can offer quick options and a custom reply when the
server permits it. A request with several keyed questions can accept a reply
for each. The row also opens the manager for legacy requests and answer modes
that require the full T3 composer. An accepted response refreshes the pending
list. A response that never reached T3 leaves the form and its text available.

Each answer is dispatched at most once (#2344). T3's `t3_pending_request`
`respond` takes no caller-chosen command ID, so repeating it is not a safe retry.
Okilum reads the request again right before sending; one that was answered,
withdrawn or reworded gets nothing. It then records the exact question (T3
environment, project, thread, request ID and question payload, no answer text)
in `t3-question-answers` in the app state directory, outside the rebuildable
index. A timeout, an unreadable reply or an unknown T3 failure keeps that
record, also across restarts: while T3 still lists the question, its row says
*answer sent, not confirmed* and opens the manager thread instead of offering
the form. The same request ID with a changed question is a new question.
The tool reports neither the run attempt nor the native answers, so Okilum never
claims delivery, and a replacement between the last read and the send can only be
refused by T3.

A pending list that calls itself incomplete (`hasMore`, a next cursor,
`truncated`) counts as a failed read: known rows stay, marked stale, and the
source is shown as unavailable.

A snapshot question with `answer_target: {kind: t3_manager}` (an open item of a
project's `ops/oleg-questions.md`) and no `act` response has a reply field when
Agents are on and the project folder holding its `source_path` has a bound
manager (#3492). Send queues one message to that manager thread: the question
title, its source path and the answer. An accepted send hides the row for the
rest of the session and shows a confirmation; the manager, not Okilum, edits
`oleg-questions.md`. A failed send keeps the text. Showing Now discovers the
vault's project manifests once if no picker has, so Waiting and these replies
work from launch.

A case response with a case answer target offers an inline decision. It sets
`case_status: active` and `updated`, then puts the decision at the top of History.
`+ Intention` in Available appends a dated bullet to the Intentions section of a
selected `state/<area>/@index.md`. Both use the Asia/Jerusalem date, and decisions
read the owner label from `@Schema/people.yaml`. Each write checks the target
revision captured when Now loaded, uses the same write admission and source
editor as explicit saves, and offers Undo while the saved revision matches.
Now reflects confirmed edits immediately. Its snapshot remains generator-owned.

## Ideas (#3353)

Ideas opens from the Now toolbar and reads `@views/out/ideas-ranked.json`
version 1. The list is sorted by descending score. Expand an idea to see its
score breakdown and answer each proposed action. Missing, empty and invalid
snapshots have their own states.

A choice uses the inline decision editor and Undo described above. The
destination is the published `source_path`, which must be a `type: idea`
Markdown note in the current vault. The answer is the text of the usual
dated History bullet, for example
`- 29.11 20:05 — Coordinator: deep-research (Research demand): later`.
Okilum adds a History heading when needed and preserves the idea's frontmatter.
The latest matching answer stays visible when Ideas reloads. Later can be
followed by Yes or No. The generator owns the snapshot and Gardener/Launch
handles any follow-up.
