# Projects picker (#1520, #3394)

The Projects page, title-bar switcher and command palette share the
`okilum_shell_kit::projects_picker` component and its picker model. The
directory belongs to the window's vault and uses the app's T3 connection.

- **Pinned** contains projects pinned in T3.
- **Brain** contains the other projects whose workspace root is inside the open vault.
- **Code** contains the remaining projects. Archived and deleted projects are excluded.
- **Groups / By activity** (#3428, #3435): the second order lists projects by
  their latest T3 thread update or settle time, newest first. Settled threads
  contribute to the order. Project names break ties and order the rows under
  «No activity date». Live status badges remain visible on their rows.
  Switching tabs returns to the top and selects the first project in the new order.

**Groups** shows labelled sections in this order: Pinned, Сейчас and Активные
(when present), Brain, Code, then linked environments by name. Ordinary
sections sort projects by case-insensitive T3 name, with project ID breaking
ties. The two priority sections sort by most recent activity.

The row (two lines, 01.12 mockup) shows T3's icon and title, under it the
repository display name and the vault folder, and at the right edge the live
status: a dot with «running», «waiting for you» or «failed» and the count when
above one. The switcher's foot offers «Open in T3 ↗» for the active project. Brain projects use their workspace root in the vault. Code projects use
the first tracked folder available in the vault. A project with no folder shows **без vault**
and opens by its T3 project ID. Opening it creates no folder. Search matches
the title, repository, vault path and group. Search reveals matching rows
inside collapsed groups.

The initial listing comes from the T3 project gateway. The authenticated
`orchestration.subscribeShell` snapshot and its project and thread events keep
the listing current while the picker is open. The activity dot and count cover
running, waiting and failed threads from the same environment. The subscription
rejects events older than its applied sequence. A connection failure keeps the
last project list and activity dates, clears the live counts and shows a muted reason.
Rendering and selection use the in-memory directory.

Vault manifests and Board files remain local records. A manifest whose project
is absent from T3 does not appear in the picker.

Run `scripts/verify t3-projects-picker` for the isolated loopback T3 scenario.
It exercises the real project and WebSocket transports with synthetic records.
Run `scripts/verify t3-projects-picker-activity` to check the order with dated
and undated projects. Run `scripts/verify t3-projects-picker-tab-scroll` to check
the section headers and the top entries after switching tabs in either direction.

## Vault portfolio

When the open vault has `state/dev/portfolio/goals.yaml`, Groups shows
**Сейчас** for `hot` projects and **Активные** for `daily` projects after
Pinned. Priority groups can include local and linked T3 projects. They use
the same newest-first activity order as **By activity**. Weekly projects
remain in their ordinary sections, which keep the order they have without a
portfolio: a goal's `title` relabels the row but the T3 name keeps sorting it.
Parked projects are searchable in Groups.

An entry (a goal) names the T3 projects it promotes in `t3` (project IDs),
can scope them to an environment with `env`, declare a `vault` folder and set
`title`. When an entry omits `vault`, a sibling area named after the project key
can supply the folder. An entry with a local vault folder can open that
folder's dashboard even when it has no T3 project.

### Assignment rule

Explicit `t3` IDs bind a T3 project to a goal. A workspace on this machine
inside exactly one goal folder binds to that goal (A4); the origins and
conditions are in `docs/projects-picker-fallback.md`. `portfolio::assign`
implements the table; the unit test `assignment_rule_table` has one case per
row and runs each case with the input order and the activity dates reversed.

| Row | Situation | Result |
|---|---|---|
| A1 | A goal's `t3` lists the project ID (or its executor project) | The project binds: it takes the goal's cadence and `title`. One goal can list several projects |
| A2 | Two or more goals list the same ID | The project binds to none of them and stays `weekly`; each goal keeps its folder-only row |
| A3 | No goal lists the project and A4 does not apply, even if its folder or repository is named like a goal | The project stays `weekly` in its ordinary section |
| A4 | No goal lists the project, it comes from a T3 server on this machine (loopback), and its canonical workspace lies inside exactly one goal folder whose goal has no `t3` list | The project binds as in A1. Direct remote and linked rows never bind this way |
| C1 | The goal's declared folder is scratch: a `qa-evidence` or `fixture-*` component in its vault-relative path, or archived or read-only lifecycle on the folder or an ancestor up to the vault root, along the declared path or the folder it resolves to (through a symlink) inside the vault | The goal binds nothing and does not count for A2. Its folder-only row appears only in search, tagged `archived` |
| C4 | `vault:` names a folder that does not resolve to a directory inside the vault (deleted, not synced yet, or escaping) | Same as C1, without a folder-only row |
| C2 | The T3 project is archived (T3's flag, a scratch path, or archived or read-only lifecycle in the vault the catalog resolved from its workspace root) | It binds to no goal |
| C3 | The goal sets `env` | Only projects in that environment bind |
| B1 | A bound project already has a vault folder, or a linked-vault issue | It keeps its own folder or the issue; otherwise it takes the goal's folder |
| B2 | A goal with a folder and no bound project | One folder-only row with the goal's cadence |

Workspaces under a `qa-evidence` or `fixture-*` path component, and those whose
resolved vault folder is archived or read-only, appear only in search with an
`archived` tag. T3's own archive and delete flags still apply.

Run `scripts/verify t3-projects-picker-portfolio` to exercise this projection
with a synthetic vault and T3 directory.

## Dashboard vault blocks (#3396)

The stage goal comes from the goal heading or goal line in the tracked
folder's `@index.md`. The first prose line is the fallback. A tracked
`state/<domain>/<context>` folder pairs with `log/<domain>/<context>`.
Beta build numbers come from the newest `YYYY-MM-DD.md` or
`YYYY-MM-DD-daily.md` in that log folder's `daily/`.

Waiting for you combines the Open list in `ops/oleg-questions.md`, waiting
T3 threads with pending user input, and project entries from the Now feed's
Ready to review section. Notes shows the three most recently modified
Markdown files in the project folders. All notes opens Files at the tracked
folder. The dashboard reads its vault sources on a background worker and
updates in response to the vault watcher.

## Linked T3 environments

The picker appends one section per linked machine after the connected T3's
Pinned, Brain and Code sections. Okilum uses its existing MCP sign-in for
`t3_environment_links` and the environment-scoped `t3_project_list`. Project and
thread IDs are scoped to their machine. A failed peer read leaves a muted
section line with T3's reason, next to the projects known before it.

The installed T3 protocol streams the local directory and can relay individual
linked conversations. It exposes linked catalogs through listing tools. Okilum
refreshes those lists while Projects, the project switcher, the command palette
or a linked dashboard is visible. Selecting a linked project opens its T3
dashboard. Files and vault blocks appear when the tracked folder exists in the
open vault. A linked project has an activity date when its thread list is
available to the picker.

## Dashboard layout (#3428)

The dashboard follows the approved 01.12 mockup (variant A): the header with
the project's pill links (repository ↗, vault folder → Files, Open in T3 ↗),
the stage goal as one muted line, beta builds as chips with a «daily ↗» chip,
then four cards in a 2×2 grid: Waiting for you, Running now, Done today, Notes.
Empty cards show «—». The Manager thread is listed under Running now and
answered in the Manager panel, which has a «Write to manager…» composer; it
sends through the same retained journal as dashboard answers for local threads.

### Manager conversation (#3608)

For a portfolio project, the Manager is the thread in
`projects.<slug>.manager_thread` of `state/dev/portfolio/goals.yaml`. The picker
resolves the portfolio goal by its T3 project ID and environment. A folder-only
goal without a `t3` list can bind its Manager by thread ID. Okilum looks for the
thread in the connected and linked T3 environments and uses its project's T3
activity while keeping the goal's vault folder open. If the same thread ID is
listed on more than one machine, set `env` on the goal to disambiguate it.
When the manifest and portfolio disagree, the Manager pane shows both pointers
and requires the conflict to be resolved before opening the conversation.

In a vault with a portfolio, choose an existing thread from the project or
create an idle Manager thread and save its binding. The new thread waits for
the first question in the composer. Binding a project without a portfolio
row adds a row scoped to its T3 environment and project ID.
Without a portfolio, Okilum checks the project manifest, then looks for a
unique open pinned or manager-named thread. If nothing matches, the panel
explains the portfolio requirement and offers **Open in T3**.

For linked threads the conversation uses the native relay and the composer
sends through T3 MCP. A lost response retains the original request ID, and
only an explicit retry resubmits it. An unavailable link keeps the draft.
When the MCP sign-in or peer link changes, the previous delivery must be
checked in T3 before deciding how to proceed.
**Discard** clears only the pending record: the composer keeps its draft,
edited or not, for editing or an explicit resend, and an empty composer gets
the discarded text back.

**Create manager thread** keeps its request until a reply binds the thread.
If the reply is lost and the sign-in or link then changes, the old request is
never retried and no second thread is launched. The panel lists the project's
threads (the one titled like the lost launch first) so the user can bind the
thread T3 made, or **Forget earlier attempt**; only a later Create launches
a new request.

«Open in T3» opens the T3 desktop app with `t3code://threads/<env>/<thread>`
(the Manager, else the newest top-level thread). The web page is only the
fallback where no desktop handler is registered.

A thread opened from the dashboard is one centered reading column. Tool
calls, checkpoints and subagents fold into one «Worked for …» line per run,
as in the Manager panel. Images in messages load inline through the
dashboard's own T3 client; Open and Save… work there too.

`scripts/verify t3-pult-mockup` rebuilds the mockup with its own data.
