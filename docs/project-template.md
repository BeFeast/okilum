# Project template in the Пульт (#3993)

A templated project shows, inside the existing Пульт project view, two
persistent entries (`Manager`, `Bugs & Ideas`), optional direction owners
(`Mac`, `Linux` for the OK Player pilot), the decisions that need the person,
and collapsed «Исследования» / «Исполнение» sections with live counters.
The logic lives in `okilum_core::project_template`; the view in
`okilum-shell-project/.../t3_picker/dashboard/template.rs`.

## Opt-in

- A project uses the template when its area manifest (`project.toml`) has
  `[template] kind = "project-v1"`, or when it is a pilot (`ok-player`).
  No other project changes.
- The Grove root is a portfolio, never a templated project.

## Bindings: stable IDs only

| Role | Sources, in order |
|---|---|
| Manager | `[t3.manager] thread_id`, then the portfolio mapping `manager_thread` |
| Bugs & Ideas | `[template.bugs_ideas] thread_id`, then `bugs_ideas_thread` |
| Direction `<id>` | `[[template.directions]] thread_id`, then `directions.<id>.owner_thread` |

The portfolio mapping is `state/dev/portfolio/goals.yaml`, entry
`projects.<slug>`. Titles are never read.

- A binding may live in another T3 project (`t3_project_id`); routing needs
  only the thread ID.
- One session may serve the Manager and a direction (OK Player: Manager and
  Linux). Bugs & Ideas must be its own session.
- Rotation: the successor is the bound ID; `previous_thread_ids` lets a device
  that knew the predecessor follow the successor.
- Disagreeing sources, or a device ledger entry that differs from the
  manifest, are a visible conflict. A conflicting role does not route.
- Opening a project only resolves. It does not create, send or start a model.
- A missing binding stays unresolved, because the session may exist on another
  device. Only a project created with the template
  (`[template] create_missing = true`) offers «Создать недостающие сессии».
  That action creates empty T3 threads, never the Manager. The creation
  intent and its request ID are kept in the device state before T3 is called:
  a retry reuses the ID, and after a credential change nothing is created.

## Enter

| View | Enter |
|---|---|
| Overview | the Manager session |
| Direction | that direction's owner session |
| Bugs & Ideas | save the entry in the project's Bugs & Ideas store, then discuss it in the Bugs & Ideas session |

The view states the target («Enter: Manager», «Enter: Mac owner», …) before
anything is typed. No Enter route starts research or execution. Messages go
through the T3 message journal: a retry resends the retained client request
ID.

## «Исследовать» and «В работу»

- «Исследовать» on a Bugs & Ideas entry starts one research session for each
  `operation_id` (`research-<entry>`). The empty `t3_thread_launch` uses the
  operation ID as its `clientRequestId`, and the brief goes out with a derived
  fixed ID. The record is retained first, so a repeat resumes it.
- «В работу» writes one `launch-queue-request/v1` file,
  `state/dev/launch/ops/queue/requests/<operation_id>.json`, with
  `trigger: explicit_button`. The temporary file `.okilum-save-<op>.tmp` is
  hard-linked into place, so an existing request is never overwritten. A
  vault without a `state/dev/launch/ops` folder gets no queue. Launch owns
  pickup, stops (`<op>.stop`) and quotas.
- The Пульт merges local requests (`queued` until Launch reports them) with
  Launch's read-only `state.json`, one row per `operation_id`.
  `completed_no_result` stays open with its `next_step`, and `completed` with
  a result collapses under it. A row that needs the person (waiting, failed,
  or finished without a result) is also listed at the top.
