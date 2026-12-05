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
and undated projects.

## Vault portfolio

When the open vault has `state/dev/portfolio/goals.yaml`, Groups shows
**Сейчас** for `hot` projects and **Активные** for `daily` projects after
Pinned. Priority groups can include local and linked T3 projects. They use
the same newest-first activity order as **By activity**. Weekly projects
remain in their ordinary sections. Parked projects are searchable in Groups.

A `projects` entry can name explicit T3 IDs in `t3` and scope them to an
environment with `env`. The next match is a workspace inside its declared
`vault` folder, preferring the closest folder, followed by a repository
or workspace folder whose name matches the entry key. Explicit IDs can bind
several T3 projects; a fallback binds only when one T3 project ranks strictly
best. Equally ranked fallbacks, such as two repositories with the entry's
name, stay in their ordinary sections whatever their activity, and the entry
keeps its folder-only row until `t3` names one. `title` supplies the
display name when set. An entry with a local vault folder can open that folder's
dashboard even when it has no T3 project. When an entry omits `vault`, a sibling
area named after the project key can supply the folder. A matched T3 project
without a vault folder takes the entry's folder only when its vault is
unresolved: a linked project with no local copy or several local copies keeps
that status and receives only the priority.

Workspaces in read-only or archived vaults and workspaces under a
`qa-evidence` or `fixture-*` path component appear only in search with an
`archived` tag. The same applies to an entry's folder-only row. A linked workspace can use lifecycle metadata from its
resolved local vault copy. T3's own archive and delete flags still apply.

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
section line with T3's reason.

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
sends through the same retained journal as dashboard answers.

«Open in T3» opens the T3 desktop app with `t3code://threads/<env>/<thread>`
(the Manager, else the newest top-level thread). The web page is only the
fallback where no desktop handler is registered.

A thread opened from the dashboard is one centered reading column. Tool
calls, checkpoints and subagents fold into one «Worked for …» line per run,
as in the Manager panel. Images in messages load inline through the
dashboard's own T3 client; Open and Save… work there too.

`scripts/verify t3-pult-mockup` rebuilds the mockup with its own data.
