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

An entry (a goal) can name explicit T3 IDs in `t3`, scope them to an
environment with `env`, declare a `vault` folder and set `title`. When an
entry omits `vault`, a sibling area named after the project key can supply the
folder. An entry with a local vault folder can open that folder's dashboard
even when it has no T3 project.

### Assignment rule

`portfolio::assign` implements this table in one function; the unit test
`assignment_rule_table` has one case per row and runs each case with the
input order and the activity dates reversed.

**Precondition: local filesystem.** Every input the rules read from a
workspace path is built in one place, `portfolio::WorkspacePaths::resolve`,
which the picker's catalog work (`path_work`) calls. A workspace's path is
looked up on this machine's filesystem only when the workspace is local: it is
on the main T3 connection and that server runs on this machine (loopback
address). Any other workspace, on the main connection to a server on another
machine or on a linked machine, is looked up only as a resolved local copy of a
known vault, matched by vault directory name and path inside it. Without that
copy it has no workspace vault folder (no T2), no lifecycle metadata (C2 sees
only the `qa-evidence`/`fixture-*` path components) and no real path: T1 uses
the path its server reports. Something at the same path on this machine (a
directory, a symlink, an ancestor's vault descriptor) is never consulted.

**Classification comes first.**

| Row | Condition | Effect |
|---|---|---|
| C1 | The goal's declared folder is scratch: a `qa-evidence` or `fixture-*` component in its vault-relative path, or an archived or read-only vault. Classified from the declared path, so it holds after the folder is deleted or before it syncs | The goal promotes no T3 project, whatever the match. It neither binds nor blocks. Its folder-only row appears only in search, tagged `archived` |
| C4 | Goal folder missing: `vault:` names a folder that does not resolve to a directory inside the vault (deleted, not synced yet, or escaping the vault) | Same as C1: the goal promotes nothing, neither binds nor blocks, and has no folder-only row. A missing folder is never treated as clean. A goal without `vault:` whose default `state/dev/<key>` folder is absent simply has no folder |
| C2 | The T3 project is archived (T3's flag, or a scratch or archived workspace; lifecycle metadata only under the precondition) | It neither binds nor blocks |
| C3 | The goal sets `env` | Only T3 projects in that environment are candidates |

**Match tiers** for one goal and one T3 project, strongest first:

| Tier | Match | Within the tier |
|---|---|---|
| T3 | The project ID (or its executor project) is listed in `t3` | — |
| T2 | The workspace's real path, as the catalog resolves it (the canonical workspace root, or a linked project's resolved local vault folder), is inside the goal's real folder | The deeper folder wins |
| T1 | The repository name, repository or the folder name of the workspace path equals the key. Which path: a workspace whose T3 server runs on this machine (loopback address) uses its real path, resolved as for T2, and a root that does not resolve has no folder name to match; any other workspace (the main connection to a server on another machine, or a linked project) uses the path its server reports | — |
| tie-break | In any tier, a project that also matches the key by name ranks above one that does not | |

A vault folder the project only tracks does not count as a T2 match.

| Row | Case | Result |
|---|---|---|
| T2-S | Symlinked workspace: the workspace root is a path inside the goal folder that links to a checkout outside the vault | No T2 match; the checkout is matched where its target lives. It receives no vault folder, and the goal keeps its folder-only row |
| T2-R | The workspace root does not resolve (missing, dangling link) | No T2 match |
| T1-S | Workspace opened through a symlink whose link name matches a goal but whose real path does not | On a server on this machine: no T1 match by the link name; it can match only by its real folder name or repository |
| T1-R | Main connection to a T3 server on another machine; the workspace path exists only on that server and its folder name is the only match | T1 match by the reported folder name; the project binds to the goal and the goal has no folder-only row |
| P-C2 | Main connection to a T3 server on another machine; the reported path is absent here, and a local ancestor of that path holds an unrelated read-only vault descriptor | Not archived: the descriptor is not read. T1 match by the reported folder name; the project binds and the goal has no folder-only row |
| P-T2 | Main connection to a T3 server on another machine; the reported path exists here as a symlink into another goal's folder | No T2 match: the symlink is not followed. The project binds by T1 to the goal named like its folder; the other goal keeps its folder-only row |

**Assignment** (activity and list order take no part):

| Row | Situation | Result |
|---|---|---|
| A1 | A project's strongest match is one goal | It is a clear candidate for that goal |
| A1 | A project ranks equally for two or more goals | It binds none of them and blocks each of them as an unclear candidate |
| A2 | The goal's strongest candidate is T3 | Every clear T3 candidate binds; one goal can name several projects. A project listed equally by two goals binds neither |
| A3 | The goal's strongest candidate is T2 or T1 | It binds only when exactly one candidate has that rank and the candidate is clear |
| A3 | Two candidates share the goal's strongest rank, or the strongest is unclear | Nobody binds; the goal keeps its folder-only row until `t3` names a project |
| A3 | A clear candidate outranks an unclear one | The clear candidate binds |
| A4 | A project is unclear between two goals and one of them is bound to another project | The project is not reassigned to the remaining goal; there is no second pass |

**Effects.**

| Row | Case | Result |
|---|---|---|
| B1 | A bound project | Takes the goal's cadence and `title`. It takes the goal's folder only when it has no vault folder of its own and no linked-vault issue. A project with its own folder keeps it; a linked project with no local copy or several local copies keeps that issue visible and gets no folder |
| B2 | A goal with a folder and no bound project | One folder-only row with the goal's cadence, archived under C1 |
| B3 | Every unbound project | Stays `weekly` in its ordinary section |

Workspaces in read-only or archived vaults and workspaces under a
`qa-evidence` or `fixture-*` path component appear only in search with an
`archived` tag. A workspace that is not local takes lifecycle metadata only
from its resolved local vault copy (see the precondition). T3's own archive and delete flags still apply.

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
