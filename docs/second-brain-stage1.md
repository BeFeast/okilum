# Second brain, stage 1: Areas, area home, «where am I», one search field

Status: plan, approved for slicing on 2026-12-06. Slice 1 (#3662) is on main since 2026-12-06; the other slices are in progress.

**Update 2026-12-07 (#3723):** on owner feedback the Areas sidebar (with its
Areas | Files tabs and Now / Inbox rows) and the «where am I» / Purpose line
above the note toolbar were removed from the Reader. The file tree is again
the only sidebar. Sections below describe the retired design.
The owner approved the stage-1 design on 2026-12-06. Its principle is
**one store, two faces**. Files stay where the lifecycle layout puts them
(`inbox / sources / knowledge / state / log`). The person sees areas and
projects: a view over the same files. No file moves in this stage.

Stage 1 delivers four things:

1. The default sidebar is **Areas**: area → project/context → **Now /
   Knowledge / Journal / Sources** of that area. The file tree is the second tab.
2. Each area and context has a **home page**: what is waiting, what is active
   today, key knowledge, and what changed in 7 days.
3. Every note header shows **where am I** (area › project › layer) and a
   **purpose** line.
4. **One search field** ranked by the vault's BM25 profile (`brain-search`).

The app still starts on the **Now** feed (the A2 feed approved on 2026-11-28).
The selected sidebar tab is remembered across search, Reveal, Files and restart.

UI labels are English, as in the rest of the app: Areas / Now / Knowledge /
Journal / Sources (owner decision 2026-12-06).

## Invariants

- **Fast viewer.** Single-file mode (`--single-file`, a file opened outside any
  vault) gets nothing new: no layout read, no Areas, no where-am-i line, no
  search index. Every slice adds a negative step to
  `acceptance/single-file-inside-vault.yaml`.
- **Cold start no worse than before.** Nothing in this stage runs before the
  first frame. Layout parsing, the Areas projection, home-block parsing and
  the search index run on the background executor after the first frame. They
  are measured, not assumed (see [Cold start](#cold-start)).
- **Derived data is rebuildable.** The Areas projection and the search index
  are derived from canonical files. The index lives in Okilum's per-vault cache
  directory (`reader_open::cache_path_for`), never in the vault.
- **Okilum runs no services.** The contract with the vault's maintainer
  (Gardener) is the file format: the `layout` block, home-note frontmatter and
  the generated home block. Okilum reads; it never writes them.
- **Vaults without a `layout` block are unchanged.** They keep the Tree / Now
  tabs as today.
- **The toolbar changes only in its own slice** (#3669, option B «Path»,
  approved 2026-12-06). Slices #3662–#3665 change no toolbar control. #3666
  backs the existing search entry points (search button, ⌘K / ⌘⇧F) with
  `brain-search`; #3669 then places the single search field on the trailing
  side of the toolbar.

## What exists on main

- `LeftMode { Now, Areas, Tree }` (`okilum-shell-kit/src/reader_sidebar.rs`).
  Areas is a built-in projection of `layout.domains`. Each domain expands into
  its folder on disk, plus «All files»
  (`okilum-shell/src/sidebar_view_tree.rs::build_builtin_tree`). Clicking a
  domain opens the built-in `@views/domain.md` view in the pane.
- Areas is session-local: `read_saved_left_mode` maps a saved `areas` to
  `Tree`. Search, Files and Reveal in Tree switch to Tree.
- #3648 (fixed by #3653) persists `WorkspaceView::Files { sidebar_tab:
  Option<LeftMode> }` in the window layout. Save currently writes only `Tree`
  (`okilum-shell/src/reader_ui_state.rs`, `save` path); restore applies any value.
  **Stage 1 extends this field. It does not wait for a new one.**
- The Now feed (`reader_now_feed.rs`) renders **inside the sidebar** when
  `left_mode == Now` (`render_workbench`), from `@views/out/now.json`.
- `vault_descriptor::Layout::context(path)` resolves the state/log context
  of a path, and `area_for_path` its area. `records::layout::PathFields`
  projects `layer / area / context / kind` for every note.
- The palette (`quick_open.rs`) has file-name and full-text modes over
  `okilum-core::search` (tantivy 0.26, conjunctive query).

## Architecture

### 1. Now moves into the pane

«Start on Now» and «Areas by default» conflict today, because the feed
occupies the sidebar. The feed moves into the main pane as the vault's
**start page**. It is the same renderer and data (`now_feed::load_presentation`),
hosted where a note or domain view is shown. The sidebar then holds Areas or
Files.

- Areas gets a fixed first row **Now** (with the feed's urgent count), and
  then **Inbox** (count of `inbox/`). Clicking Now shows the feed in the pane.
- Start rule. With Agents enabled and a vault `start.dashboard` configured,
  that dashboard opens first, as today. Otherwise a vault opened without a
  saved workspace shows Now. A restart restores what
  was showing: the feed if the feed was showing, otherwise the note (#3648).
  An explicit note open or a deep link keeps its destination. The F-20
  protocol returns to Now before every question, so R1 does not depend on
  this rule.
- A saved `left_mode: now` migrates to Areas + Now in the pane (layout vaults)
  or Tree + Now in the pane (other vaults with Now enabled).
- The Tree | Now tab pair becomes **Areas | Files** on layout vaults.
  Non-layout vaults keep **Tree | Now**, with Now showing in the pane.

### 2. The Areas projection

The projection is built off-thread from the vault inventory and
`PathFields`, and cached by inventory generation:

```
Now                                  feed in the pane (start page)
Inbox  5                             inbox/
▾ Health                             click: area home in the pane
   ▾ current                         click: context home in the pane
      Now        state/health/current/*        (expanded by default)
      Journal 31 log/health/current/**         newest first
      Knowledge 4  key knowledge + related_to  (see below)
   ▸ reference
   ▸ More (3 parked/done)
   Knowledge 27                      knowledge/** with area: Health
   Sources 12                        sources/** with area: Health
▸ Dev
…
```

- **Areas** are `layout.domains`, in declared order.
- **Contexts** are the union of `state/<domain>/<context>/` and
  `log/<domain>/<context>/` (a log-only context is shown too). Order: the
  home note's `status` (active, then parked, then done), then name.
  Parked/done contexts sit under «More (N)».
- One click on an area or context row both expands it and opens its home
  page in the pane (the disclosure triangle only expands).
- **Now** of a context lists its state files, with the home note first and
  subfolders as folders. It is expanded the first time a context opens, so a
  state note directly in a context is three clicks from the start screen:
  area → context → note. Of the 13 state answers in F-20, 10 are such notes,
  2 are context home notes (two clicks) and 1 sits in a subfolder (search).
- **Journal** lists `log/<domain>/<context>/**`, newest first by the
  projected `date`, grouped by kind (decisions, reports, handovers…)
  when there are more than 20 entries.
- **Knowledge** of a context lists (a) the links in the home note's
  «## Ключевые знания» block and (b) knowledge notes whose `related_to`
  points at that home note. Knowledge of an area lists every knowledge note
  with that area. Paths are never guessed (agreed with Gardener 2026-12-06).
- **Sources** are listed only at area level (sources carry no context).
- A layer row with nothing in it is not shown.
- Domain-root notes (`state/<domain>/*.md`) show under the area's own Now
  row, above the contexts.
- «All files» is dropped from Areas, because the Files tab is the full tree.
  Anything outside a domain stays reachable there and through search.
- Expansion state keeps using the #3499 store (`areas-expansion-persist`).
- A vault-authored sidebar view (`@views/` sidebar definition) still wins
  over the built-in projection, as today.

Counts come from the projection. Rendering does no file IO.

### 3. The selected tab is remembered

- Save writes `WorkspaceView::Files { sidebar_tab: Some(left_mode) }` for
  `Areas` as well as `Tree`. The per-vault sidebar `State` stops mapping
  `areas` to `Tree` in `read_saved_left_mode`.
- Search no longer switches the sidebar: the one search field is the palette.
- Reveal from Areas reveals the note in the Areas projection when the note
  is in it, and otherwise in Files. Files and Reveal in Files (⌘⇧L) show
  Files **temporarily**: the saved tab stays the user's last explicit choice.
- Default: a layout vault with no saved tab opens Areas. Other vaults keep
  Tree.
- Migration: saved layouts from before #3653 have no `sidebar_tab`. They take
  the per-vault sidebar state, then the default.

### 4. Area and context home pages

A click on an area or context row opens its home note
(`state/<domain>/@index.md`, `state/<domain>/<context>/@index.md`) in the
pane as a **home page**. It has four sections, in the agreed order:

| Section | Source, when the home block exists | Live fallback |
|---|---|---|
| Waiting | «## Ждёт» in the home block | open tasks and `needs-decision`/`due` items of the context (domain view `open_tasks`) |
| Today | «## Сегодня» | items with `due`/`next_check` today in the context |
| Key knowledge | «## Ключевые знания» (3–7 links) | the context's Knowledge list, newest 5 |
| Changed in 7 days | «## Изменилось за 7 дней» (≤10) | state and log notes of the context with `updated`/`date` in the last 7 days, newest 10 |

The **home block** is the Gardener-generated region right after the H1,
between `<!-- okilum:home:start -->` and `<!-- okilum:home:end -->`.
The older `<!-- waiting:start -->` block stays valid as the Waiting section.
When the block is missing, the four sections are computed live from the
same data the built-in domain view uses. Gardener's stage 4 writes the block
for every context. Until then the fallback covers the contexts without one.
The rest of the home note renders below, unchanged. Home pages are
read-only, like the reader.

### 5. Where am I and purpose

Every vault note shows one line above the title:

```
Health › current › Now          Purpose: what is happening in Health right now
```

- **Area** comes from `PathFields.area`, falling back to the note's
  `area:` frontmatter (knowledge and sources). **Context** comes from
  `Layout::context`. **Layer** is the Areas row name: state = Now,
  knowledge = Knowledge, log = Journal, sources = Sources, inbox = Inbox.
- Each segment is a link. Area and context open the home page. The layer
  reveals the note in Areas.
- **Purpose** comes from the first non-template value of: the note's own
  `short_description` / `summary` / `purpose` / `description`, then its
  context home note's `short_description`, then nothing. Template strings
  generated before Gardener's lane 4c count as absent. Gardener is replacing
  them with real one-line purposes (≤120 characters) in every home note, and
  the nightly gardener maintains them.
- Notes outside a domain show only the layer. Non-layout vaults and
  single-file windows show nothing new.
- The line is computed off-thread with the projection. Rendering only reads
  it.

### 6. One search field

**Measured on the real vault (2026-12-06, 20 F-20 questions with answer
paths, top-3 hits):**

| Engine | top-3 | top-10 | Latency | Index |
|---|---:|---:|---|---|
| Okilum `okilum-core::search` (palette full text) | 4/20 | 6/20 | n/a | 178 MB, built in 136 s, 434 MB RSS |
| Same, query rewritten with OR + field boosts | 3–4/20 | n/a | n/a | n/a |
| `brain-search` at `480bb42` | 9/20 (10/20 with the current key) | 12/20 | ~64 ms warm | 22 MB, 9.3 s cold build |
| `brain-search` at `4fc81b6` (Gardener's measurement) | **16/20** | n/a | p95 47 ms without sync | n/a |

The difference is the query profile: dismax over title/path/headings/tags/body
with OR semantics, the `ru_en` analyzer (ё→е, Russian stemming), bilingual term
groups and an evidence-based abstain threshold. The gateway `/search` endpoint
is waiting on a root-level change and, as an HTTP service, is not something
the desktop should depend on anyway.

**Interim path: embed the `brain-search` crate in-process.**

- It is a library crate in the brain-gardener repository (MIT, public), with
  tantivy 0.26 (same as `okilum-core`), rust-stemmers 1.2, serde_yaml 0.9,
  sha2 0.10 and walkdir 2. Every dependency is already in `Cargo.lock`. The
  only new code is the crate itself (~1.7 k lines).
- Pin: a cargo git dependency at an exact `rev` (`4fc81b6`, PR #55), recorded in
  `Cargo.lock`. No tracking of main.
- Contract (agreed with Gardener 2026-12-06): `SearchIndex::{open, sync,
  search}`, `SearchOptions`, `SearchResponse` and the hit JSON shape are
  stable from `480bb42`. Breaking changes are announced before merge and tagged
  «search-api». Additive fields can appear, so deserialize leniently.
  Ranking and abstain thresholds are **not** part of the contract. Neither
  are `search_hybrid`/the hybrid socket (not used) or `default_index_dir()` (not
  used: Okilum passes its own directory).
- Side effects (audited by Gardener): `open()` creates the index directory;
  `sync()`/`search()` write only inside it. `sync()` reads Markdown under the
  vault root and `@Schema/opaque-roots.json` (exclusions). No other config, no
  environment, no network.
- Index directory: `<vault cache>/brain-search/`. It is opened lazily,
  after the first frame. `sync()` runs on the background executor at vault
  open and debounced after file events. While the first sync runs, the field
  shows file-name hits plus «Indexing…».
- Only layout vaults use it. Other vaults keep the current palette search.
- The field. The palette opened by the search button / ⌘K / ⌘⇧F shows, as you
  type, file-name matches for short queries and ranked `brain-search` hits,
  each with its where-am-i line and excerpt. Enter opens the top hit. There
  is no separate full-text mode, no submit step, and no scope switch in
  stage 1. When the engine abstains, the field says «No confident match» and
  still lists the closest hits below.

**Limits.**

- Each device builds its own index (22 MB, ~9 s on the main Linux host; the
  M4 time is measured in slice 5). Desktop and agents can briefly disagree
  until both have synced.
- Ranking changes arrive only by bumping the pin, in a PR that re-runs the
  F-20 search check.
- 16/20 top-3 is Gardener's measurement on one host. Slice 5 re-measures it
  through the palette, and the human run (R1) is the judge.
- Search over all vaults is not provided. The field searches the open vault.
- When the gateway exists, the desktop keeps the in-process crate. The
  gateway serves agents and the phone. The desktop would switch only if an
  owner decision asks for one shared index.

Alternative considered: port the scoring into `okilum-core::search`. It is
rejected for stage 1, because two copies of the ranking would drift and every
stage-2 gain would need a port.

## Data from Gardener (agreed 2026-12-06)

| Item | Where | State |
|---|---|---|
| `layout` block (schema_version 1, `managed_by: gardener`, contract `@Schema/layout.yaml`, roots, `@views`, 9 domains) | `.okilum/vault.json` | live; regenerated by stage 4 |
| Home-note frontmatter: `area`, `context`, `layer: state`, `kind: area\|context`, `status`, `short_description`, `updated` | every `state/<domain>[/<context>]/@index.md` | live in 207 home notes; purposes being rewritten (lane 4c) |
| Home block `okilum:home` with Ждёт / Сегодня / Ключевые знания (3–7) / Изменилось за 7 дней (≤10) | after the H1 of home notes | partial; fallback computed live |
| `brain-search` crate API + pin | brain-gardener `crates/brain-search` | `4fc81b6` |
| F-20 set (`id, question, answer_paths, area`) and protocol | the vault's second-brain area | 20 questions frozen 2026-12-06 |

## Acceptance scenarios

Outlines. The exact coordinates and OCR regions are set when each scenario is
written, and each scenario is first run red on the parent commit (AGENTS.md).

**`acceptance/areas-default.yaml`** (new, slice 2):

```yaml
# A layout vault with no saved state opens Areas, with Now in the pane.
vault: tests/fixtures/lifecycle-vault   # extended with two contexts + home notes
ready_text: Now                          # feed heading in the pane
steps:
  - id: areas-is-default
    region: <sidebar>
    text: Health                         # area row
    text_absent: All files
  - id: open-area
    click: <Health row>
    region: <pane>
    text: Waiting                        # area home page section
  - id: open-context
    click: <sleep row>
    region: <sidebar>
    text: Journal                        # layer rows under the context
  - id: three-clicks-to-note
    click: <state note row>
    region: <pane>
    text: <state note heading>
```

**`acceptance/sidebar-mode-persist.yaml`** (extended, slice 1): add the
same sequence for Areas: select Areas → restart → Areas; search → open a hit
→ restart → Areas; Reveal (⌘⇧L) → Files shown → restart → Areas;
Files button → restart → Areas.

**`acceptance/restore-last-workspace.yaml`** (extended, slice 1): a layout
vault in Files with Areas selected restores `sidebar_tab: areas`. The old
saved layout without `sidebar_tab` still restores.

**`acceptance/now-feed-pane.yaml`** (new, slice 1), plus a region update of
`now-feed-*.yaml`: the feed renders in the pane. The sidebar shows Areas
(layout fixture) or Tree (plain fixture). Restart with the feed showing
restores the feed. Restart with a note showing restores the note.

**`acceptance/area-home.yaml`** (new, slice 3): one context with an
`okilum:home` block shows its four sections from the block. A second context
without the block shows the four live sections, one item each. A note dated
8 days ago is absent from «Changed in 7 days» (`mtime:`).

**`acceptance/where-am-i.yaml`** (new, slice 4): a state note shows
`Health › sleep › Now` and its own purpose. A log note shows
`… › Journal` and the context's purpose. A knowledge note shows its area and
`Knowledge`. A template `short_description` shows no purpose. Clicking the
context crumb opens the home page.

**`acceptance/search-one-field.yaml`** (new, slice 5): ⌘K, type a Russian
query whose answer note contains the stemmed English/Russian form only in a
heading → the hit is first with its where-am-i line → Enter opens it (3
actions). An unrelated query shows «No confident match». A timed step
(`max_ms`) covers the first hit after typing on a warm index.

**`acceptance/single-file-inside-vault.yaml`** (extended, every slice): the
single-file window shows no Areas, no `›` line and no «Indexing…».
`acceptance/areas-without-sidebar.yaml`, `view-domain.yaml` and
`areas-expansion-persist.yaml` are updated where the projection changed.

## F-20 and R5 run

The procedure is the agreed protocol in the vault's second-brain area
(«Протокол F-20 в Okilum»). This document does not restate it. In short:

- **Cold start first.** On each device, 5 launches; record the median next to
  R1, plus the build and the active sidebar tab.
- **The home screen** is the Now feed with the Areas sidebar visible. The
  selection and search are cleared before each question.
- **Actions.** Opening search is 1 action, typing is 1, and Enter or a click on
  a hit is 1, because results appear while typing.
- **Targets.** R1 ≥16/20 within ≤3 actions and ≤30 s, median ≤15 s, on the M4
  and on the Linux desktop, with screen recordings. Kept private, never in
  this repository.
- **R5 in the same session.** 10 seeded random notes from `state/`,
  `knowledge/` and `log/`. Area and purpose are said aloud within ≤5 s, and all
  10 must be correct.

Action budget by design (from the start screen):

| Answer kind | Path | Actions |
|---|---|---:|
| State note directly in a context (10/20 answers) | area → context (Now expanded) → note | 3 |
| Context home note (2/20) | area → context | 2 |
| Recent log note | area → context (home page) → «Changed in 7 days» entry | 3 |
| Older log note | search: ⌘K → type → Enter/click | 3 |
| Any | search | 3 |

R1 therefore rests on search for log answers. If R1 stays below 16/20, the
stop rule applies: compare the current layout with physical by-area layout
(candidate C) on a copy of the vault, using the same F-20 set.

## Cold start

The stage-1 code runs after the first frame, but it is proven per slice:

1. The existing **stable-speed** run (`gh workflow run stable-speed.yml -f
   source=<sha>`) on the slice head, compared with its parent on the same
   runner type. This covers the tiny-note launch.
2. A new **layout-vault cold start** probe (slice 6): the same collector
   launching a generated 5,000-note layout vault (9 domains, 200 contexts,
   home notes, `now.json`) to the first painted frame of the Now feed with
   Areas selected. Six interleaved rounds alternate parent and head binaries
   on one runner. Pass: median difference ≤ max(10 ms, 3%), and the hosted
   ceiling (1100 ms) holds.
3. On the M4 and the Linux desktop, the protocol's 5-launch median before
   stage 1 (current Stable) and after (stage-1 build), on the same device and
   in the same session.

| Where | Build | Cold start median / p90 | Budget | Verdict |
|---|---|---|---|---|
| Hosted runner, stable-speed (tiny note) | main `4ad0156c4` (pre-stage-1) | 320.0 / 323.5 ms | product 300 ✗, ceiling 1100 ✓ | baseline |
| Hosted runner, stable-speed | each slice head | to fill | ≤ baseline + max(10 ms, 3%) | per slice |
| Hosted runner, layout-vault probe (#3667, Now feed beside Tree: #3723 removed Areas) | parent `7c4ad2e94` (+ probe diagnostic) vs head `6484f15f9`, same product source, run 48719808440 | 521.5 / 552.2 vs 522.4 / 534.6 ms (+1.0 ms) | +15.6 ms allowed, ceiling 1100 ✓ | PASS (noise floor; per later slice) |
| M4, 5 launches | Stable before / stage-1 build | to fill | after ≤ before | F-20 day |
| Linux desktop, 5 launches | Stable before / stage-1 build | to fill | after ≤ before | F-20 day |

Single-file launches are covered by the stable-speed tiny-note metric. No
slice may change the single-file path.

## Slices (build order)

1. #3662 **Now in the pane, and the sidebar tab remembered.** The feed moves to the
   pane as the start page. The Areas | Files tabs replace Tree | Now on layout
   vaults. `sidebar_tab` saves Areas, and search/Reveal/Files no longer
   overwrite it. Extends the #3653 field.
2. #3663 **Areas projection: area → context → Now / Knowledge / Journal / Sources.**
   Areas becomes the default on layout vaults.
3. #3664 **Area and context home pages**, from the `okilum:home` block with the live
   fallback.
4. #3665 **Where am I and purpose line** in every vault note header.
5. #3666 **One search field on `brain-search`**, pinned at `4fc81b6`.
6. #3667 **Stage-1 acceptance**: the layout-vault cold-start probe, then the F-20/R5
   run on the M4 and the Linux desktop.

7. #3669 **Toolbar B «Path»** (approved 2026-12-06), after #3662; independent of
   #3663–#3665. It moves the search field to the trailing side.

## Toolbar and navigation concept

The toolbar has been reordered three times in two weeks, each time for a
single complaint and never by a rule. Three options were mocked
(1366×768, light and dark, every control labelled by level); the owner chose
B on 2026-12-06. The mockups are kept outside this repository.

**Rule (owner, 2026-12-06):** the toolbar reads left to right from general to
specific. It goes from what spans everything (recent across all vaults,
global search), to the open vault or project, to what is inside it (areas,
pinned, recent in this vault). The concept also answers four questions:
where am I, where can I go, what do I keep at hand, and how do Files and
Project modes fit.

**Two kinds of Recent (#3434).** *Recent everywhere* covers files from every
vault, files opened on their own, and drafts. *Recent in this vault* covers this
vault's notes. Today the first is the toolbar «Recent files» button (its
tooltip says «all vaults»). The second hides in the sidebar header's vault
menu, and both open the same gallery.

| | A · Ladder | B · Path (chosen) | C · Sidebar holds the inside |
|---|---|---|---|
| Left to right | ① Everywhere ▾, search · ② Vault ▾, Projects ▾ · ③ Recent in vault ▾, Pinned ▾ | ① Everywhere ▾ · ② ⌂ Vault › ◆ Project ▾ · ③ Pinned ▾ … search (scope ②) on the trailing side | ‹ › · ① Everywhere ▾ · ② Vault › Project ▾ · title · search; ③ moves to an «At hand» section on top of the sidebar |
| Recent in this vault | own toolbar button | first section of the vault menu (and ⌘K) | sidebar rows |
| Drafts | first section of Everywhere | first section of Everywhere; the sidebar «Open / Drafts» section stays | same as B |
| Files ↔ Project | path segment | path segment (no separate Files button) | path segment |
| Cost | six controls, two clocks; overflows sooner | the vault name moves into the toolbar | reverses «sidebar = only the tree»; crowds Areas |

Grounding:

- macOS HIG Toolbars: navigation on the leading edge, title area, search on
  the trailing side; avoid overcrowding.
- HIG Search fields: put a search field at the trailing side.
- HIG Sidebars: hierarchy with disclosure; let people customise.
- Xcode's jump bar: a path answers «where am I» and doubles as navigation.
- Linear: workspace-level items sit under the workspace name.
- VS Code: File › Open Recent spans everywhere; Quick Open is per workspace.
- Finder and Things: places spanning everything above areas and projects
  in the sidebar.

**Decision (owner, 2026-12-06): B.** One Recent in the toolbar, first, spanning everything.
The vault's own recent list sits on the button that names the vault, so the
two cannot be confused again. Search goes on the trailing side, against the
literal order, for two reasons: the HIG puts it there, and its scope is the
open vault (level ②). There is no cross-vault full-text index, and placing it
at level ① would promise one.

What B keeps and reverses:

- Kept: Recent and Pinned in the toolbar (#1474/#1508). «Projects ▾» / «◆
  project ▾» (#1519), now the last path segment. Recent first (#3434). One
  vault menu (#3588).
- Reversed: «the vault name lives only in the sidebar header» (24.10). It
  becomes the first path segment, and the vault menu moves from the sidebar
  header to the toolbar.
- Replaced: the separate Files button in a project (fbc59f085/1bcdb50ca), now
  the vault segment of the path.
- Renamed: «Recent files» becomes «Everywhere».

## Decisions (2026-12-06)

1. **Toolbar: B «Path».** Built as its own slice after slice 1.
2. **Label language: English**, as in the rest of the UI. Home-block headings
   stay as authored in the notes.
3. **Start vs restore.** One rule: with Agents enabled and a vault
   `start.dashboard` configured, that dashboard opens first; otherwise a vault
   opened without a saved workspace shows Now. A restart restores what was
   showing. The sidebar defaults to Areas with Files as the second tab.
4. **F-20.** The findability set has 20 questions, including the owner's ten.
   The acceptance run (#3667) uses all 20; the earlier preliminary
   10-question denominator is retired.
