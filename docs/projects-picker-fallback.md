# Automatic portfolio matching in Projects (#3593)

Explicit `t3:` IDs (rules A1–A3 in `docs/projects-picker.md`) stay the main
way to bind a T3 project to a portfolio goal. This note adds one fallback
rule (A4) and nothing else.

**A4.** A T3 workspace binds to a goal automatically only when it is on this
machine and exactly one eligible goal folder contains it. Any other case
leaves the workspace in its ordinary section with its T3 title. Each goal
that binds nothing keeps its folder-only row, so the ambiguity stays visible.

There is no matching by folder name, repository name or title. The previous
attempts (#3590 rounds 1–8, #3597) needed name matching for remote
workspaces. Each round found another way a name or a coincident local path
could pick the wrong goal. A remote workspace that should be promoted needs
an explicit `t3:` ID.

## Workspace origin

The picker knows where a row comes from. Only rows from this machine can
match.

| Origin | How the picker knows | Data A4 may use | Result |
|---|---|---|---|
| This machine | The primary T3 connection (Settings → Agents and T3) has a loopback host: `localhost`, `127.0.0.0/8` or `::1` | The reported `workspaceRoot`, made canonical on this machine. It must be absolute and an existing directory. Lifecycle descriptors on the canonical path between the goal folder and the workspace | Binds when the A4 conditions below hold |
| Direct remote server | The primary connection has any other host, including a LAN address or name that happens to reach this machine | Nothing | Never binds automatically. Path, symlinks and lifecycle at the same spelling on this machine say nothing about the server |
| Linked machine | The row comes from a `t3_environment_links` peer | Nothing | Never binds automatically. A resolved local vault copy still serves the dashboard and files, as before |

A4 only changes the binding. Vault resolution, the Brain/Code group, the
logo, the dashboard folder and `source_checkout` are unchanged for every
origin. The review of #3597 (comment 106436) found that changing them
regressed direct remote connections.

A loopback address that forwards to another machine (an SSH port forward)
is treated as this machine. A4 can then bind only if the server's
workspace path names an existing directory inside one goal folder of the
open vault on this machine. That happens when the vault is synced at the
same path on both machines. The local folder then holds the same content,
so the binding is the same one a local server would make.

## Conditions on this machine

A workspace `W` (canonical) binds to goal `G` when all of these hold:

1. The workspace is not archived (rule C2) and no goal lists it explicitly.
   An explicit listing, including an A2 tie, decides alone.
2. `G` has an empty `t3:` list. A goal with explicit IDs never collects
   other workspaces.
3. `G` is not scratch or archived (C1), its folder exists inside the vault
   (C4), and its `env:` (if set) is the primary connection's environment
   (C3). Scratch names are checked on the declared `vault:` path and on the
   canonical folder's path inside the vault, so a plain-named symlink to a
   `qa-evidence` folder is still scratch.
4. `W` equals `G`'s canonical folder or lies inside it, compared by whole
   path components. The goal folder is the one its `vault:` resolves to,
   through symlinks.
5. Between `G`'s folder and `W`, no path component is `qa-evidence` or
   `fixture-*`, and no folder is archived or read-only.
6. No other goal satisfies 2–5 for `W`. Nested goal folders therefore leave
   the workspace unbound.

## When the evidence is read

The picker reads the workspace evidence in its background snapshot work,
never on the UI thread: the canonical workspace path and, for every folder
from the workspace up to the vault root, whether it is scratch, archived or
read-only. Projection and Manager resolution compare that evidence with the
goal folders resolved when the portfolio was loaded (also in the background)
and read no file. Both therefore see the same binding.

An unchanged T3 row reuses its cached path work for up to 30 seconds, but
the workspace path is resolved again on every snapshot. When the directory
is gone, or it now resolves elsewhere (a retargeted symlink), the cached
evidence is dropped or rebuilt before matching. A lifecycle change on an
unchanged path is seen when the cache expires, as for the `archived` flag.

Several workspaces can bind to one goal, as several explicit IDs can (A1).
A bound workspace keeps its own vault folder (B1); it always has one, since
it lies inside the vault.

## Cases that stay unbound and visible

| Case | Why |
|---|---|
| Two goal folders contain the workspace (nested goals) | Tie (6) |
| The workspace is a symlink inside a goal folder pointing outside the vault | The canonical path is outside every goal (4) |
| The workspace lies under `qa-evidence`, `fixture-*` or an archived folder inside the goal | Scratch or archived (5, C2) |
| The workspace directory is missing on this machine, also when it was removed after an earlier snapshot | No canonical path |
| The workspace symlink was retargeted outside the vault after an earlier snapshot | Resolved again on every snapshot (4) |
| The goal's `vault:` is a symlink to a `qa-evidence` or `fixture-*` folder | Scratch by its canonical path (C1) |
| The goal folder is missing, unsynced, scratch or archived | C1, C4 |
| The goal lists other T3 IDs | Explicit goal (2) |
| The goal's `env:` names another environment | C3 |
| A checkout outside the vault whose folder or repository is named like a goal | No name matching |
| Any direct remote or linked row | Origin |

A symlink outside the vault that points into a goal folder binds: on this
machine its files live in that folder.

The tests in
`crates/okilum-shell-project/src/reader_project_navigation/t3_picker/snapshot_tests/portfolio_fallback.rs`
have one case per row above and per origin. Each case builds the picker
entry with `path_work`, the function the picker uses for every T3 row.
