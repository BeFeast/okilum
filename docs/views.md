# Declarative views (#3262)

Okilum supports declarative, read-only query views stored as ordinary Markdown
notes in a vault. The app owns the renderer and the closed set of displays and
actions; view definitions execute no code and never modify canonical notes on
their own. Bases (`.base` files) remain deferred.

## Format

- A view is a Markdown note under `@views/` with `type: view` in frontmatter.
  `view: query` is optional: Okilum ships a built-in `view → query` type
  mapping that user preferences can override.
- Each top-level fenced `view` block is one section. The heading immediately
  above the block supplies the section title. Prose between blocks is rendered
  as Markdown and follows normal Reader link rules (wikilinks, relative
  Markdown links, external `http(s)` links). `$param` placeholders in headings
  and prose are substituted as escaped text. Blocks nested inside lists,
  blockquotes or outer fences are ignored.
- Frontmatter keys: `params`, `extends` + `args` (single-level template
  instantiation; the instance has no blocks and its prose appears above the
  template's), `materialize`, `budget` (`Nkb`), and `sidebar`.
- Block keys: `id`, `from`, `where`, `match`, `near`, `links`, `let`, `agg`,
  `group`, `sort`, `limit`, `show`, `cols`, `at`, `levels`, `order`,
  `node_view`, `actions`.
- The schema contract is validated against `@Schema/view.schema.json` (mirrored
  in [view.schema.json](../crates/okilum-core/tests/fixtures/views/@Schema/view.schema.json))
  and `@Schema/fields.yaml` (mirrored in
  [fields.yaml](../crates/okilum-core/tests/fixtures/views/@Schema/fields.yaml)).
- `@views/out/**`, `@Schema/**`, and `ignore_globs` from
  `frontmatter-schema.yaml` are excluded from every row source so snapshots
  never feed back into views.
- Project records (Decisions, Reports, Handovers) are built-in view templates
  that a vault `@views/project-<tab>.md` can override (see
  [project-records.md](project-records.md)).

## Query grammar and execution

- `where` uses the LogView query grammar in
  [okilum-core/src/log/query.rs](../crates/okilum-core/src/log/query.rs) with
  the view-dialect parser flag (`level`, `msg`, `message`, `logger`, `@time`,
  and `@source` are plain keys rather than log roles).
- Parameters (`$name`) and relative dates (`today`, `today±N(d|w|m)`, `now`,
  `now±N(h|d)`) bind on the AST after parsing, never by text substitution.
  Quoted `"$x"` and `"today"` stay plain text. Relative dates resolve against
  `as_of` in the schema's timezone (`fields.yaml#timezone`); date comparisons
  against datetimes (`mtime`, JSONL `ts`) use local midnight.
- `match` uses Okilum's Tantivy search syntax; `links: {to|from, depth ≤ 2}`
  follows resolved links only; `near` requires an external `NearProvider` (see
  [Snapshots](#snapshots)).
- `let` allows only `days`, `day`, `week`, `month`, `coalesce`, `if`, `len`,
  `lower`. `agg` allows only `count()`, `sum`, `min`, `max`, `avg`.
- Sections execute in document order: bind → `from` (projection or vault-local
  JSONL capped at 4 MiB / 64k rows, no symlinks) → `links` ∧ `match` ∧ `near` →
  `let` → `where` → `group` / `agg` → `sort` (missing values last; ties break
  by `path`, `line`) → record `total`, apply `limit` and `budget` → project
  output fields.
- Errors stay scoped to their section (`status: error` with line number and
  message); other sections still run. A view falls back to plain Markdown only
  when frontmatter cannot be read or the file has no `view` blocks.

## Displays

`show` changes presentation only (the underlying row model stays the same,
except `sections` adds `markdown` and `tree` adds `nodes`):

- `table`, `list`, `sections`, `log`: rendered through the Reader's Markdown
  surface; row entries open their source note, heading anchor, line, or task.
- `cards`, `board`, `timeline`, `graph`: native GPUI blocks inside the view.
- `tree`: the Reader shows the first grouping level with counts. Click a
  branch to expand or collapse it, or click a leaf to open its source. Missing
  values are grouped under `(none)`. Expansion stays in memory for the view.
  A single-block tree with `sidebar: true` also appears as the **Areas** tab,
  where clicking a bound node opens `node_view` with the node's path bindings.
- When `limit` cuts rows, the Reader displays `Showing N of M` in muted text
  under the section; when `budget` truncates rows, it displays
  `Output budget reached.`. No notice is shown when all matching rows are
  displayed.

## Actions

Actions are a closed list and run only in Okilum on an explicit click. CLI and
MCP never write.

- `check` (`from: tasks` only): toggles the checkbox and sets or clears the
  inline completion date through the revision-bound `task_edit` + `FileEditor`
  path with Undo.
- `set: <field>` (`from: notes` only): updates one scalar frontmatter field
  marked `writable_by_actions: true` in `@Schema/fields.yaml` (`status`,
  `owner`, `due`) through the revision-bound `frontmatter_edit` + `FileEditor`
  path with Undo.
- `open: thread`: navigation-only control opening the row's (or note's) T3
  thread; hidden when no thread is present.

## CLI and MCP

Both surfaces are read-only and share `view_api: 0` JSON output (see
[PROTOCOL.md](PROTOCOL.md#declarative-views)):

- **CLI:** `okilum-cored view <file> [--arg k=v]... [--as-of RFC3339] [--format json|md] [--all-fields]`
  and `okilum-cored view --validate <file|dir> [--coverage]`. Exit codes: `0`
  ok, `1` error findings, `2` usage or I/O error.
- **MCP:** `run_view {path, args?, as_of?, all_fields?}` and
  `validate_view {path}`.

## Snapshots

- Materialized snapshots live under `@views/out/<name>.md` and
  `@views/out/<name>.json`, written by external automation (never by Okilum)
  and excluded from all view queries.
- `near` sections without a live `NearProvider` read the matching section from
  `@views/out/<name>.json` (`source: snapshot`, shown with `snapshot HH:MM`).
  When no snapshot exists, the section is `status: degraded` (`Unavailable`),
  never silently replaced by lexical search.
