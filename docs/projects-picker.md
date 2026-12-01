# Projects picker (#1520, #3394)

The Projects page, title-bar switcher and command palette share the
`okilum_shell_kit::projects_picker` component and its picker model. The
directory belongs to the window's vault and uses the app's T3 connection.

- **Pinned** contains projects pinned in T3.
- **Brain** contains the other projects whose workspace root is inside the open vault.
- **Code** contains the remaining projects. Archived and deleted projects are excluded.
- **Recent** shows up to five successfully opened projects from this vault's history.

The row shows T3's title and icon, the repository display name and the vault
folder. Brain projects use their workspace root in the vault. Code projects use
the first tracked folder available in the vault. A project with no folder shows **без vault**
and opens by its T3 project ID. Opening it creates no folder. Search matches
the title, repository, vault path and group. Search reveals matching rows
inside collapsed groups.

The initial listing comes from the T3 project gateway. The authenticated
`orchestration.subscribeShell` snapshot and its project and thread events keep
the listing current while the picker is open. The activity dot and count cover
running, waiting and failed threads from the same environment. The subscription
rejects events older than its applied sequence. A connection failure leaves the
last project list visible, clears the live counts and shows a muted reason.
Rendering and selection use the in-memory directory.

Vault manifests and Board files remain local records. A manifest whose project
is absent from T3 does not appear in the picker.

Run `scripts/verify t3-projects-picker` for the isolated loopback T3 scenario.
It exercises the real project and WebSocket transports with synthetic records.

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
open vault.
