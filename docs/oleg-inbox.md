# Oleg Inbox: talking to agents per topic (design, phase 1)

Status: design for review, 2026-12-04. No product code changes yet.

## Problem

Every project manager and supervisor reports into one T3 chat, the Assistant
thread. On 2026-12-04 it held 4,735 items. Questions, answers, results and
corrections from about 15 projects end up in one stream. A question gets
buried under later reports. A decision is asked again because nobody finds the
earlier answer: on 2026-12-04 an `OLEG-OK` was requested again for PR #3500
only because its head moved after a no-conflict merge. And a correction like
"the 14 closed issues were not checked on real songs" lands far from the
report it corrects.

Okilum already shows parts of this. Now has Reply and Urgent groups from
`@views/out/now.json`, Waiting answers live T3 questions inline (#2346, #3297),
and `oleg-questions.md` items reply to the bound manager (#3492). What is
missing is the conversation itself: grouping by topic, history, and Oleg's
answer kept next to the question.

## Model

- **Project.** The `slug` from `ops/project.toml`, plus non-dev areas later.
  The project owns a manager thread (`t3.manager` binding).
- **Topic.** One line of work inside a project: a goal, an issue or PR, a case,
  an incident, a lane. Topics are where history lives. The control plane assigns
  `topic.id` from the strongest key available: case path > issue/PR >
  goal id > lane thread. Items without a key go to `<project>/general`.
- **Item.** One thing addressed to Oleg, in short Russian text.
  - `kind`: `result` (done, with what was verified), `question` (needs his
    answer), `decision` (recorded answer or rule, reused later), `incident`
    (something broke or stalled).
  - `status`: `open`, `answered`, `resolved`, `superseded`, `withdrawn`.
    Results start `open` and become `resolved` when read or acknowledged.
  - `blocking: true` means work waits on Oleg. It is the only thing that pages
    Telegram and the only thing counted as urgent.
  - `links` is the «Где посмотреть» list. Each link says whether the agent
    opened it (`verified`).
  - `answer` is stored inline in the item: text, time, channel, operation id.
  - `dedupe_key` names the decision a question asks for. A new question with
    the key of an answered decision shows the earlier answer first and asks
    only about the difference.
  - `supersedes` links a correction to the item it corrects. The old item
    stays in the topic, struck through, with the correction under it.

## Source: files for truth, T3 for live state and replies

| Need | Vault file contract | T3 connector only |
|---|---|---|
| Offline (plane, M4 off LAN) | full history, already synced | nothing without the server |
| Okilum Sync to M4 | same path as every note | needs the LAN-only T3 origin |
| Rebuildable | fold of append-only logs | scan of 4,700+ item threads |
| Latency | turn end → write → Sync, ~10–60 s | ~1 s |
| 200 projects | one small rollup file + lazy logs | hundreds of thread reads per refresh |

The control plane is the single writer of
`state/<area>/<slug>/ops/inbox/YYYY-MM.jsonl`, one log per project and month.
Each line is a full revision of one item. The last `rev` for an `id` wins. It
also writes `@views/out/inbox.json`, a generator-owned rollup with counts per
project and topic, which the 200-project overview reads without opening the
logs. Okilum never writes either file. The rollup is rebuildable from the logs,
and Okilum's own topic index is derived and deletable.

T3 stays the live layer. Okilum overlays pending question-tool requests from the
bound manager (the existing Waiting read) so a fresh question shows before Sync
delivers its log line. Thread status (running, waiting) comes from the same
connector. Answers always leave through T3.

## Answering and asking per topic

1. **Answer an item.** Oleg types in the item or picks an option. Okilum stores
   a durable dispatch intent with an `operation_id` outside the index, as in
   `docs/ai-brain-contracts.md`, then sends it:
   - `reply.kind: t3_pending_request`: responds to that request, as Waiting does.
   - `reply.kind: t3_thread`: `t3_thread_send` to `reply.thread_id` (usually
     the project manager) with a header
     `[inbox topic:<topic.id> item:<id> op:<operation_id>]`, the question
     title, and the answer.
   Offline, the intent waits and is sent on reconnect; it is never resent after
   an acknowledgement. The control plane sees the send, appends a revision with
   `answer` and `status: answered`, and the item is closed in every Okilum
   window after Sync.
2. **Ask something new in a topic.** «Спросить» in a topic header sends to the
   Assistant thread with the same header and the topic's last five open items
   as context. The Assistant routes it or answers. The control plane files every
   turn that carries the header into that topic by the tag, without
   re-classifying it. Oleg sees the reply under his question, not at the end of
   one long chat.
3. **Assistant thread.** It stays as the fallback and for blocking items. Once
   the Inbox is accepted, it gets only blocking questions and incidents, each as
   one line with a link to its topic.

## Scale to 200 projects

- **Overview** (default): one row per project with three counts: urgent
  (blocking open questions + open incidents), to answer (non-blocking open
  questions), new results since Oleg last looked. Sorted by oldest blocking age,
  then by urgent count. Grouped by area (dev, homelab, music, …).
- **Hidden by default:** projects with all three counts at zero (one collapsed
  row, «N проектов без новостей»), resolved and superseded items, read results
  older than 48 h, and topics without activity for 14 days.
- **Filters:** kind, blocking only, area, project, «ждёт меня» vs FYI, text.
- **Answer run:** «Пройти вопросы» walks every open question in urgency order,
  one card at a time, the way the question tool does in T3 today.
- **Budget:** the overview reads only the rollup (target ≤ 300 KB for 200
  projects); a project's logs load when it is opened. Render does no file IO.

## Schema (one log line)

```yaml
schema: okilum-inbox/v1
id: 01JEX4Q8T7MZ1W5C0QF4H2N9RA     # ULID, stable across revisions
rev: 2
at: 2026-12-04T11:16:41Z
project: toroid
topic: {id: toroid/acceptance-real-songs, title: "Приёмка на песнях Олега"}
kind: question                      # result | question | decision | incident
status: open                        # open | answered | resolved | superseded | withdrawn
blocking: false
title: "Послушать SD3 с реальным drum MIDI из backtrack"
body_md: "17 ms на idunn+Hedva+Axe-Fx измерено на одиночных ударах snare…"
options: [{key: a, label: "Проверю сегодня", recommended: true}, {key: b, label: "Позже"}]
links: [{label: "daily Toroid 04.12", url: "https://…", verified: true}]
dedupe_key: toroid/sd3-live-drum-midi
supersedes: null
source: {env: "<t3 env>", thread_id: "<manager thread>", item_id: "turn-item:…"}
reply: {kind: t3_thread, env: "<t3 env>", thread_id: "<manager thread>"}
answer: null                        # {text, at, via: okilum|assistant|telegram, operation_id}
```

Rollup `@views/out/inbox.json`: `{version, generated_at, projects: [{project,
area, urgent, answer, new_results, oldest_blocking_at, topics: [{id, title,
open, last_at}]}]}`.

## Phase 2 slices (Linux on idunn and Mac M4 are both P0)

1. **Contract reader.** `okilum-core` parses the logs and the rollup and folds
   revisions; rejects bad lines visibly per line; `okilum-cored inbox` prints
   the fold for checks. A control plane emitter writes real logs for 3 projects.
2. **Inbox view, read-only.** Overview, topic list and topic thread in the Now
   area; corrections shown with `supersedes`; links open in Okilum or the
   browser. idunn and M4.
3. **Inline answer.** Durable intent, T3 send / pending respond, offline queue,
   `answered` state after the control plane's revision; replaces the
   `oleg-questions.md` reply path for projects that have logs.
4. **Ask in a topic.** Topic header compose to the Assistant with the routing
   header; the reply appears in the topic.
5. **200-project scale.** Counts, filters, hidden-by-default rules, answer run,
   app-local read state; measured on a generated 200-project rollup and on the
   real vault.
6. **Cutover.** The control plane emits for all projects; the Assistant thread
   carries only blocking items with topic links.

## Acceptance (rule of 2026-12-04)

Oleg runs one real working day through the Inbox on idunn and on the M4, with
live projects and real agents. It passes when, for that day:

- every Oleg-facing item the control plane produced appears in the right topic
  on both machines, within 2 minutes of the agent's turn on the LAN;
- every answer he gives in Okilum reaches its agent (the item turns `answered`
  and the agent's next turn refers to it); none is lost or sent twice;
- he does not have to scroll the Assistant thread to find a question, an
  answer or a result;
- at the end of the day he says the Inbox works for him.

Unit tests, synthetic fixtures and the generated 200-project rollup are
development checks, not acceptance.
