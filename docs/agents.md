# Agent access without MCP

Shell agents (Claude Code, Codex, Cursor CLI) can use a Okilum vault through **`okilum-cored`** subcommands. The same operations exist as MCP tools when the desktop app exposes MCP; the CLI does not require a running GUI.

## Commands

| Subcommand | Role |
|------------|------|
| `search <query>` | Full-text search (`--limit`, default 30) |
| `read <path>` | Lossless `read_source` (revision + bytes) |
| `outline <path>` | Headings and `^id` blocks with stable addresses |
| `fragment <address>` | Section or block by `Note#Heading` / `Note#^id` |
| `backlinks <path>` | Incoming links |
| `resolve <target>` | Wikilink resolution (`--from` for relative) |
| `propose` | Store a reviewable edit (`propose_edit`) |
| `proposals` | List proposals (`list_proposals`) |
| `write` | Revision-checked direct write (`write_source`) |
| `skill install` | Install bundled `SKILL.md` for your agent environment |

Global flags: `--vault`, `--index-dir`, `--state-dir`. **`--vault`** defaults to the configured active vault (Reader default, else most recent), or **`OKILUM_VAULT`**.

Output is **JSON on stdout** (`{"ok": true, …}` or `{"ok": false, "error": …}`). Usage text goes to stderr (exit **2**).

### Exit codes

| Code | When |
|------|------|
| 10 | `not_found` |
| 11 | `forbidden` — direct `write` outside **Settings → Agents** allowed folders |
| 12 | `conflict` — stale `expected_revision` |

## Revision workflow

1. `read` → note `revision`.
2. For edits outside allowed folders, `propose` with that revision (note unchanged until the user accepts in Okilum).
3. For allowed folders only, `write` with the same revision and a unique `--operation-id` (idempotent retries).

## Fragment addresses

Use `outline` to discover `address` values. Fragments follow wikilink rules: `Note#Heading`, `Note#^block-id`, with `--from` when resolving from another note’s context.

## Skill file

Run `okilum-cored skill install` to copy the repository skill to:

- Cursor: `~/.cursor/skills/okilum/SKILL.md`
- Codex / other: `~/.agents/skills/okilum/SKILL.md`
- Claude Code: `~/.claude/skills/okilum/SKILL.md` (copy manually or use `--dest`)

The desktop **Settings → Agents** screen lists the same destination paths for allowed-folder direct writes.