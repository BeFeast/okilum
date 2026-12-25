# Control plane on the Пульт: per-topic conversation with agents (design, phase 1)

Status: approved by Oleg on 2026-12-04 (all four questions answered A, see
Decisions). Phase 2 is tracked in epic #3576 (slices #3577–#3582).

## Decisions (Oleg, 2026-12-04)

1. The control plane lives in the Пульт of the Grove project and Oleg answers
   there. There is no new "Inbox" entity and no separate `@views/` view.
2. Data comes from the overseer's log in the vault. T3 is used only for live
   questions and for sending answers.
3. An answer in a topic goes straight to that topic's agent; the Assistant
   gets a copy.
4. After acceptance, the Assistant thread gets only blocking items, at most
   one batch per 20 minutes, each with a link to its topic.

## Problem

Every project manager and supervisor reports into one T3 chat, the Assistant
thread. On 2026-12-04 it held 4,735 items from about 15 projects. A question
gets buried under later reports. A decision is asked again because nobody finds
the earlier answer: on 2026-12-04 an `OLEG-OK` was requested again for PR #3500
only because its head moved after a no-conflict merge. A correction ("the 14
closed issues were not checked on real songs") lands far from the report it
corrects.

## Where it lives: the existing Пульт, no new entity

The Projects dashboard («Пульт», #3393 / #3428, variant A approved 01.12;
`docs/projects-picker.md`) already opens when a T3 project is selected. It shows
the stage goal, builds, four cards (Waiting for you, Running now, Done today,
Notes) and the Manager on the right with a composer. The T3 project whose
workspace root is the vault root (Grove; Brain in the old vault, the «Brain»
group in the picker) gets the same Пульт. That Пульт becomes the control plane:

- **Grove Пульт** (vault root): the cards cover all projects. The Manager pane
  on the right is the Assistant thread.
- **Project Пульт**: the same cards for that project only, with its own
  manager on the right.
- **Topic column**: clicking a card row opens the topic in the dashboard's
  existing centered reading column (where a thread opens today), with the
  topic's item history and inline answers.

Alternative considered: a `type: view` note in `@views/`. Views are read-only,
with a closed action list (`check`, `set`, `open: thread`). They have no T3
answer path, no live T3 overlay and no composer, so all of that would have to
be added to the view engine. The Пульт already has the T3 connection, the
pending-question replies with a retained send journal (`dashboard/replies.rs`),
the Manager composer and a vault worker that reads `ops/oleg-questions.md` and
`@views/out/now.json`. Extending the Пульт is the smaller change.

## Model

- **Project.** The key in `state/dev/portfolio/goals.yaml`, equal to the
  `ops/project.toml` slug. If neither exists, the T3 project title slug.
- **Topic.** One line of work inside a project. The topic holds the history.
  The overseer assigns `topic.id`; the first rule that matches wins:
  1. a `[topic:<id> item:<id> op:<operation_id>]` tag in Oleg's message;
  2. `TOPIC: <slug>` in the agent's final message;
  3. exactly one issue or PR in the turn → `<project>/issue-<n>`;
  4. otherwise the top-level thread → `<project>/t-<title slug>`.
- **Item.** One thing addressed to Oleg, short Russian text.
  - `kind`: `result` (done, with what was verified), `question` (needs his
    answer), `decision` (a recorded answer or rule), `incident` (something broke
    or stalled).
  - `status`: `open`, `answered`, `resolved`, `superseded`, `withdrawn`.
  - `blocking: true`: work waits on Oleg. Only these page Telegram (ok-gobot
    pager), and only these count as urgent. Every open blocking item also goes
    to the Assistant thread, at most one batch per 20 minutes.
  - `links`: the «Где посмотреть» list. Each link says whether the agent opened
    it (`verified`).
  - `answer`: stored inline: text, time, channel, operation id. The overseer
    also writes it into the project's decisions log.
  - `dedupe_key` = `<project>/<normalized title slug>`. A matching item within
    30 days updates the existing item instead of opening a new one. The Пульт
    shows the earlier answer above a repeated question.
  - `supersedes`: a correction links to the item it corrects. The old item stays
    in the topic, struck through, with the correction under it.

## Source: files for history, T3 for live state and answers

| Need | Vault file contract | T3 connector only |
|---|---|---|
| Offline (M4 away from the LAN) | full history, already synced | nothing without the server |
| Okilum Sync to M4 | same path as every note | needs the LAN-only T3 origin |
| Rebuildable | fold of append-only logs | scan of 4,700+ item threads |
| Latency | turn end → write → Sync, ~10–60 s | ~1 s |
| 200 projects | one small rollup + lazy logs | hundreds of thread reads per refresh |

The overseer is the only writer of `<project folder>/ops/items/YYYY-MM.jsonl`,
one line per full item revision, where the last `rev` for an `id` wins. It
rebuilds `@views/out/control-plane.json` (counts per project and topic) after
every append. These names replace the overseer's first draft (`ops/inbox/`,
`@views/out/inbox.json`), so they do not clash with Okilum's Inbox; the rename
was sent to the overseer on 2026-12-04. Okilum never writes these
files. Its topic index is derived and deletable.

T3 stays the live layer. The Пульт already reads pending questions and waiting
threads from T3, so a new question shows before Sync delivers its log line.
Answers always leave through T3.

## Answering and asking per topic

1. **Answer an item.** Oleg picks an option or types in the item. The Пульт
   records the send in its retained journal with an `operation_id` before
   dispatch (durable intent outside the index, `docs/ai-brain-contracts.md`):
   - `reply.kind: t3_pending_request`: respond to `request_id`/`question_ids`,
     as Waiting for you does today;
   - `reply.kind: t3_thread`: `t3_thread_send` to `reply.thread_id` (usually the
     project manager), prefixed `[topic:<topic.id> item:<id> op:<operation_id>]`,
     with the question title and the answer.
   Offline, the intent waits and is sent on reconnect. It is never resent after
   an acknowledgement. The overseer appends `status: answered` with
   `answer.operation_id`; every Пульт on every machine shows it after Sync.
2. **Ask in a topic.** «Спросить в теме» fills the right-hand Manager composer
   (the Assistant on Grove, the project manager elsewhere) with the same tag
   and the topic's last five open items. The overseer files the reply into that
   topic by the tag, without classifying it again. The draft is
   `[topic:<topic.id> item:— op:<uuid>]`, then `Open items in <topic>:` with
   up to five open, not superseded items (`- <kind>[, blocking]: <title>
   (item:<id>)`, oldest first) and `My question:`. Okilum only fills the
   draft: it sends nothing, never replaces a draft already in the composer,
   and the composer's own send journal handles Send and retries.
3. **Assistant thread** stays as the fallback and carries the blocking batches.

## Scale to 200 projects (Grove Пульт)

- **Waiting for you**: blocking items first, then questions, grouped
  project → topic, oldest first. Header counts: urgent / to answer.
- **Running now**: per project, running lanes and the last progress time.
  Stalls are shown as incidents.
- **Done today**: results grouped by project. Corrections replace the item
  they correct.
- **Projects** (replaces Notes on Grove): one row per project with urgent, to
  answer and new results. Sorted by oldest blocking item. Projects with all
  counts at zero are listed by title under «Простой · N» (#3582), so idle
  projects stay visible.
- **Hidden by default**: resolved and superseded items, read results older than
  48 h, topics idle for 14 days.
- **Filters**: kind, blocking only, area, project, text. «Пройти вопросы» walks
  every open question one card at a time, like the T3 question tool.
- **Budget**: the Grove Пульт reads only the rollup (target ≤ 300 KB for 200
  projects). A project's logs load when its topic or Пульт opens. Render does
  no file IO.

### Grove dashboard on launch

Set `start.dashboard` to `true` in the vault's `.okilum/vault.json`, keeping the
other fields already present in that file. For a descriptor without a
`start` object, add:

```json
"start": { "dashboard": true }
```

With Agents enabled, the root Пульт is the default on the first open of a vault.
A session restore reopens the last view that was active when the session was
saved — Files, the vault Dashboard, or a project (#3648, #4061). A lone vault
window reopens the note saved with its layout. Multiple windows on the same
vault each keep their own recorded note. Direct opens of a note or deep link
keep their destination. The root can show vault data before T3 connects. When
the T3 entry for that root arrives it supplies the live snapshot and Manager
pane. Set `start.dashboard` to `false` or remove the key to disable the root
dashboard default. Okilum only reads this setting.

### Back to the Пульт (#3582)

When the vault has `start.dashboard`, the Пульт is one action away from any
note or project: the «Пульт» button in the title bar, OpenVaultDashboard
(⇧⌘D on macOS, Ctrl+Shift+D on Linux, Alt+D on Windows), «Пульт <vault>» at
the top of Projects, «Пульт» in Quick Open, and the `okilum://dashboard` link
(the most recent window whose vault has a Пульт).

The Projects card names a project by the rollup's `title` (`Sonereli
(Karaoke)` for `karaoke`). Every row opens something: the project's T3 entry
(the one bound to the rollup `folder`, then one whose manager runs, then the
local one), else its latest topic, else the folder's `@index.md` or the
folder in Files. A project that T3 has on more than one computer names the
computer (`OK Player (macOS · local-manager)` and `OK Player (<linked
label>)`), so a Mac and a server project are never shown as one. A linked
computer is named by its T3 label; Okilum does not know its OS.

### S5-min delivery

The first three Grove cards group the item fold and live T3 threads by project,
then by topic or thread. The «Ждёт тебя» header counts urgent topics and rows
to answer («N срочно · M к ответу»). The Projects card reads only the existing v1 rollup
for its counts and order. v1 provides `blocking` and `open`; it does not publish
separate question and new-result counts or an oldest-blocking timestamp. The
card shows the available counts and orders blocking projects by the earliest
last-activity timestamp of a blocking topic. Zero-count projects in the
rollup are listed by title under «Простой».

The rollup loads independently on a background worker and refreshes if the
overseer replaces or edits it. The first three cards load the fold on a
background worker after entering the dashboard, because v1 has no item
statuses, kinds, or result titles. The 300 KB target applies to the rollup.
Resolved and superseded items remain in topic history. The question
walkthrough, filters and 48-hour read state are outside S5-min.

## Schema `control-plane-items/v1` (one log line)

```yaml
schema: control-plane-items/v1
id: 01JEX4Q8T7MZ1W5C0QF4H2N9RA     # ULID, stable across revisions
rev: 2
at: 2026-12-04T11:16:41Z
project: toroid
topic: {id: toroid/t-acceptance-real-songs, title: "Приёмка на песнях Олега"}
kind: question                      # result | question | decision | incident
status: open                        # open | answered | resolved | superseded | withdrawn
blocking: false
title: "Послушать SD3 с реальным drum MIDI из backtrack"
body_md: "17 ms измерено на одиночных ударах snare…"
options: [{key: a, label: "Проверю сегодня", recommended: true}, {key: b, label: "Позже"}]
links: [{label: "daily Toroid 04.12", url: "https://…", verified: true}]
dedupe_key: toroid/sd3-live-drum-midi
supersedes: null
source: {env: "<t3 env>", thread_id: "<thread>", item_id: null}
reply: {kind: t3_thread, env: "<t3 env>", thread_id: "<manager thread>"}
# or {kind: t3_pending_request, env, thread_id, request_id, question_ids}
answer: null    # {text, at, via: okilum|assistant|telegram|t3|overseer-policy, operation_id}
                # operation_id is null unless the answer was sent from Okilum
```

Rollup, as the overseer writes it (`control-plane-rollup/v1`): `{schema,
generated, generator, open, blocking, projects: {<project>: {open, blocking,
last_at, topics: {<topic id>: {title, open, blocking, last_at}}}}}`. It covers
open items and everything touched in the last 7 days. The fields this note
first proposed (`area`, `new_results`, `running`, `oldest_blocking_at`) are not
written yet; slice 5 asks for them when the Projects card needs them.

### Reader (#3577)

`okilum_core::control_plane::load` walks the vault (no symlinks, depth ≤ 7,
hidden folders skipped) for `…/ops/items/YYYY-MM.jsonl`, reads each file up to
8 MiB and folds it: per `id` the highest `rev` wins (on a tie the later line,
and a differing tie is reported). Items group by their `project` field, not by
folder, since the overseer files unmapped projects into a shared folder. Topics
are ordered by last activity and items by `at`, oldest first; `supersedes`
is kept and mirrored as `superseded_by`. Each bad line (not UTF-8, not JSON,
another schema, a non-ULID id, an unknown kind, status or reply channel,
a non-RFC 3339 `at`) is reported with its file and line, and the rest of the
file still loads. An answer is read leniently, because a dropped answered
revision would bring its open revision back to «Ждёт тебя»: `via` may be any
string or missing (unknown channels are kept as written), `operation_id` may
be `null` or missing (the overseer writes `null` for answers that did not
come from Okilum), and other answer fields are ignored. A dangling
`supersedes` is reported too.

Options are read leniently too (#4146: the overseer wrote options without
`key` on 2026-12, and each such line hid its item, among them an open
blocking question). An option without a `key` gets its position key (`a`,
`b`, …; answers name an option by position, the key is only shown), and the
line reads as usual. When the options cannot be keyed safely (a position key
equals a written one, an option has no label or is not an object, the
options are not a list), the item is still shown, read-only, with the reason
(`options_problem` in the `okilum cored control-plane` output); its answer goes through T3.
A bad line keeps the item `id` when it can be read (`item_id`). The Пульт
names unreadable lines in one line at the top of «Нужно от меня» / «Waiting
for you» (how many, and the first file and line). The fold is rebuilt on every load; there is no index on disk to delete. Check it with:

```sh
okilum cored control-plane --vault <vault> [--project <slug>] --format json
```

### Topic column (#3578)

The Пульт's vault worker loads the fold with the other dashboard blocks and
reloads it when any `ops/items/` log changes.

A card of the vault-root Пульт says that there is nothing only after its
sources (item logs, T3 sessions, and Launch's queue for «В работе») were read
without rows (#4233). Until then it shows «Загрузка…»; an unreadable source is
named («Не удалось прочитать …»). The cards of a project's own Пульт follow the
same rule in English, with `ops/oleg-questions.md` as one more source of
«Waiting for you».

T3 sessions have one rule for both (`t3_picker/reading.rs`, #4266–#4268):

| State | When | Card |
|---|---|---|
| Loading | The current connection has not read a source yet: T3 itself, or a linked computer that is new or answers again | Known rows and «Загрузка…» |
| Failed | T3, the discovery of linked computers, one computer or the threads of one project failed | Known rows and the failure; the vault names each project or computer |
| Complete | Every source was read, or there is none: no T3 connection is chosen, T3 has no environment links | Rows, or that there is nothing |

The vault counts every project and computer; a project counts its own computer
and itself. A reconnect to the same server is a new read that keeps the known
rows; another server drops them.

A refresh keeps the rows already read from the vault until the new read
arrives, and a read that fails as a whole keeps them next to the error. While
the Пульт is open, a failed read (item logs, questions, Launch's queue, the
rollup) is tried again after 4, 8, 16 … 60 seconds, and Retry for T3 reads the
vault again too (#4269). A closed Пульт reads nothing and has
no timer; shown again, it reads at once what is still unread (#4316).

Choices made here (the simplest that fits the PRD):

- **Which projects a Пульт shows.** The folder's own name plus every
  `project` written into the folder's own `ops/items/` logs (so
  `state/dev/scribe-service` shows `scribe`). Items filed in a shared folder
  follow their `project` field. The vault-root Пульт (Grove) shows every
  project. `ops/project.toml` slugs and `goals.yaml` keys are not read yet.
- **Waiting for you.** One row per topic with an open item that is blocking
  or is a question, decision or incident; blocking topics first, then the
  oldest. The row shows the newest waiting item. Live T3 pending questions
  and waiting threads stay below it unchanged, so a new question shows before
  its log line arrives.
- **Done today.** One row per topic with results written today (local
  date), superseded and withdrawn results left out (a `resolved` result is
  listed: the overseer writes outcomes resolved, #4147); settled threads stay
  below. The Grove card uses the same rule. A question or decision written
  `resolved` today without an answer is inconsistent (both kinds wait for
  Oleg's answer): its topic row is marked «без ответа» / «closed unanswered»
  with that item's title. Its status is kept as written; it is not moved to
  «Нужно от меня».
- **Topics** replaces Notes when the folder's projects have items; every
  topic, last activity first. Notes stays for projects without logs.
- **Topic column.** A row opens the topic in the dashboard's centered
  reading column (where a thread opens). Items are in order of their winning
  revision. Each shows kind, status, a `blocking` marker (red while open),
  time, title, body (Markdown shown as text), options and answer. A
  superseded item (status `superseded` or named by another item's
  `supersedes`) is struck through with its body muted, and its
  corrections follow under it; a correction in the same topic is shown only
  there, one in another topic says which topic. A question with a
  `dedupe_key` shows the latest earlier answered item with that key above it.
- **«Где посмотреть».** Each link shows `opened by agent` (`verified: true`)
  or `not opened`. `okilum://` links and the overseer's
  `https://oklb.uk/okl/v/…` note redirects open in Okilum (as `okilum://v/…`),
  `t3-thread://v2/<env>/<thread>` opens the thread in the reading column when
  it belongs to this project or another loaded T3 project (switching to that
  project when needed), everything else opens in the browser.
- **Topic link.** `okilum://control-plane?v=1&topic=<percent-encoded
  topic.id>` (the overseer's «тема в Пульте») opens the topic in the most
  recently used vault window. The Пульт is the active one if its fold has the
  topic, otherwise the T3 project whose vault folder is named like the topic's
  project key (`apertune/issue-2` → `…/apertune`), otherwise the vault-root
  project. A link that arrives before the T3 project list waits for it. Another
  `v`, no topic or two topics are refused with a message.

### Earlier on a project Пульт (#3582)

Oleg, 18.12 evening: about two thirds of the Okilum Пульт were old
messages, so current items sat below them. On the live data, «Waiting for
you» carried seven `ops/oleg-questions.md` lines that the manager had already
marked `**ANSWERED …**` or `**CLOSED …**` in place (long paragraphs), «Topics»
listed all 53 topics (50 of them settled), and the 89-item manager topic
opened on its 13.12 history. The simplest rule that fits decision 4 (only
what blocks reaches the first screen):

- **Current**: an open item that no correction replaced, of any age, and
  anything written today (local date). Everything else is **Earlier**.
- «Waiting for you»: a `## Open` line with a bold `ANSWERED`, `CLOSED`,
  `RESOLVED` or `WITHDRAWN` marker (or the Russian equivalents) is not a
  question any more; such lines sit behind one «Earlier · N answered
  questions ▸» line, muted, without Reply. Plain words («the 14 closed
  issues») do not count. The file itself is not changed.
- «Topics»: topics with a current item or activity today, last activity
  first; the rest behind «Earlier · N topics ▸».
- Topic column: open blocking items, then the other open items, then today's
  settled items, each newest first, a correction staying under the item it
  corrects; older history behind «Earlier · N items ▸», oldest first as
  before. The overseer chains a topic's day through `supersedes` (18.12: one
  chain of 26 items under a struck-through head of 00:53), so in the current
  part the corrections run newest first and the live item sits right under
  the head. Only corrections in the same topic make an entry current; a live
  correction filed elsewhere is current in its own topic. A topic with
  nothing current (opened from a link) shows its whole history in order.
- Each Earlier line expands in place and stays expanded for the session.
  Nothing is resolved, dropped or written; the overseer's files and format
  are unchanged. The Grove first screen keeps its 48-hour rule (#4022).

### Inline answers (S3-min, #3579)

Open questions and decisions with a T3 reply route show recommended options
first. Choosing an option fills the answer field. Send retains that text and
an immutable native T3 command in the dashboard journal, scoped to the vault
and T3 origin. The UUID in its command ID is the operation ID. Thread messages
also include the operation ID in the topic tag. The answer field belongs to
one item revision: when the overseer revises the item, the field starts empty.

A pending request is answered inline only when it asks exactly one question;
a request with several questions shows «Answer in T3» and no Send, because one
field cannot answer them. Send reads the thread from T3 first and builds the
response from the live question: a chosen option sends its exact `value`, a
multi-select question receives a one-element array, and custom text is sent
only where the question allows it. A request that T3 no longer holds, that
asks other questions, or that refuses the answer is not retained.

The operation ID is derived from vault-shared data only: the item's project,
topic, ID and revision (SHA-256, formatted as a version-8 UUID). The thread
message ID is `okilum-<operation ID>` too. Two devices that share the vault and
answer the same revision therefore send the same T3 command, and T3's command
receipts apply it once. A device never retains a second text for a revision it
already holds. When a second device sent a different text for the same
revision, T3 still accepts only the first; the overseer's `answered` revision
then carries the shared operation ID with the other text, and the losing device
shows `conflict` with that text instead of `answered`.

On the matching paired T3 connection, the dashboard flushes queued replies
when the live directory connects. Answers are delivered one at a time, and the
vault's item logs are reloaded right before each dispatch. Only answers whose
retained revision is still the open, unsuperseded revision with the same reply
target are sent. While a line that may be the item's newer revision is
unreadable, its answer is not sent: a bad line of the same item `id`, or a
line, file or folder whose item cannot be told in the `ops/items` folder of
the item's winning revision (#4146). A bad line of another item, or in
another project's folder, does not hold the answer. The topic shows
why the answer is held, and the next flush or «Retry answer» checks again. A
queued pending-request response is also checked against T3's live request
right before dispatch. An item that was answered elsewhere (another
operation), revised, or is missing from the logs keeps its answer unsent; the
topic shows it as `superseded` with a «Discard answer» button, unless its
dispatch had started (see the state machine below). An answer whose
operation the overseer already recorded shows `answered` and is not sent
again. An acknowledgement marks the reply `sent` locally and prevents further
dispatch of that command. Only a later `answered` revision with the same
operation ID confirms that reply in the topic. The legacy
`ops/oleg-questions.md` reply path remains available.

#### Answer journal state machine

One retained answer is one journal record for one item revision, keyed by
its command ID (`okilum-<operation ID>`). Records are also grouped by item
ID: while any record of an item is unacknowledged and not discarded, no
answer to any revision of that item can be retained. The record's state comes
from durable fields only (`dispatch_started`, `rejected`, `sequence`,
`discarded`); in-memory errors never widen what the user may do.

| State | Fields | Meaning |
|---|---|---|
| `queued` | not started | Retained, never handed to T3 |
| `unconfirmed` | started, no sequence, not rejected | T3 may hold a receipt for the command ID |
| `refused` | started, `rejected` | T3 explicitly refused the command (non-success exit) |
| `sent` | sequence | T3 acknowledged it |
| `discarded` | started, `discarded` | Tombstone: never sent again, reserves the command ID |
| (removed) | no file | Discarded before dispatch started |

The topic shows these against the item's latest folded revision: `queued`
becomes `superseded` and `unconfirmed` stays `unconfirmed` (with «the item
changed») when the retained revision is no longer the open, unsuperseded
revision with the same reply target. `sent` becomes `answered` or `conflict`
when the overseer records the operation.

Events, and what each state does with them:

| Event | `queued` | `unconfirmed` | `refused` | `sent` / `discarded` |
|---|---|---|---|---|
| Flush or Retry, same revision open | guard, then marker, then RPC | guard, then RPC with the same command | not dispatched | not dispatched |
| Guard finds a newer revision, a changed status or an incomplete fold | aborts before the marker: stays `queued`, held, the new revision shown | not dispatched, stays `unconfirmed` | — | — |
| New revision (Sync) | `superseded`: never dispatched, Discard offered | stays `unconfirmed`: no automatic dispatch, no Discard, no new answer for the item; «Resend answer» only by explicit click against the revision shown | Discard offered | no change |
| «Resend answer» on revision N | — | guard requires the latest revision to still be N and open, then RPC with the original command | — | — |
| Acknowledgement | `sent` | `sent` (T3 returns the original receipt for a known command ID) | `sent` | — |
| Lost acknowledgement, transport error, HTTP 401/5xx, pairing error | `unconfirmed` (the marker is durable) | stays `unconfirmed` | — | — |
| Explicit T3 rejection (non-success exit) | `refused` | `refused` | stays | — |
| Live request check refuses (pending requests, before the marker) | stays `queued`, error shown, Discard offered | not checked: retried as is | — | — |
| Crash before the marker | stays `queued` | — | — | — |
| Crash after the marker, before the acknowledgement is saved | `unconfirmed` | stays `unconfirmed` | — | — |
| Discard | file removed | refused by the journal under its lock | tombstone `discarded` | refused / no change |
| New answer for the same item | refused: discard first | refused: resend it or answer in T3 | refused: discard first | allowed for a later revision only |

The guard runs inside the journal lock, after the disk record is re-read and
immediately before the dispatch-started marker is written. It reloads the
vault's item logs and requires a complete fold whose latest revision of the
item is still the one the send was for. A guard failure writes nothing, so an
aborted send never looks as if it might have reached T3. Between the guard and
the RPC there is only the marker's fsync.

A pending request's response to a question with options names the chosen
option by its index in the item's options and takes the exact `value` of the
live T3 option at that index. The live request must have the same number of
options and the same label at that index; otherwise the answer is refused and
must be given in T3. Typed text that equals any live option's label or value is
refused too: the option button must be used, so a label that equals another
option's value can never select the wrong option.

T3 reports a command it refused with a non-success exit. Okilum treats that as
an explicit rejection and persists `rejected`: T3's receipt for that command ID
is then rejected, so a retry cannot deliver it. A discarded refused answer stays
as a tombstone, because T3 would report the earlier rejection for any text sent
under the same command ID; that revision must be answered in T3.

## Phase 2 slices (Linux on idunn and Mac M4 are both P0)

1. **Contract reader (#3577).** `okilum-core` folds the logs and the rollup, reports
   bad lines per line, and `okilum cored control-plane` prints the fold for checks.
2. **Topic column (#3578).** Card rows group by topic and open the topic history in
   the Пульт's reading column, with corrections and «Где посмотреть».
3. **Inline answer (#3579).** Options and text in the topic column through the
   existing retained journal; `t3_thread` replies with the tag; `answered`
   state after the overseer's revision.
4. **Ask in a topic (#3580).** The composer on the right takes the tag and the topic
   context; the reply appears in the topic.
5. **Grove Пульт at scale (#3581).** The Projects card, counts, filters, hidden-by-default
   rules and «Пройти вопросы»; read state stays local to each machine.
6. **Cutover (#3582).** The overseer writes for all projects; the Assistant thread keeps
   only the blocking batches with topic links.

## Acceptance (rule of 2026-12-04)

Oleg runs one real working day through the Пульт on idunn and on the M4, with
live projects and real agents. It passes when, for that day:

- every Oleg-facing item the overseer produced appears in its topic on both
  machines within 2 minutes of the agent's turn (on the LAN);
- every answer he gives in Okilum reaches its agent: the item turns `answered`
  and the agent's next turn refers to it; none is lost or sent twice;
- he does not scroll the Assistant thread to find a question, an answer or a
  result;
- at the end of the day he says it works for him.

Unit tests, synthetic fixtures and a generated 200-project rollup are
development checks, not acceptance.
