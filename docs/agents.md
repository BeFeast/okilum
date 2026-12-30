# Agent access without MCP

Shell agents (Claude Code, Codex, Cursor CLI) can use an Okilum vault through **`okilum cored`**, a subcommand of the installed app. It opens no window and works whether or not Okilum is running. `okilum cored mcp --vault <path>` serves the same operations as MCP tools over stdio, for a client you connect yourself.

## Where the command is

| Installation | Full command |
|--------------|--------------|
| Linux, AppImage | `~/.local/bin/okilum cored …` (created by the first ordinary start) |
| Linux, Arch package | `/usr/bin/okilum cored …` |
| macOS | `/Applications/Okilum.app/Contents/MacOS/okilum cored …`, or the same path under `~/Applications`. The first start also creates `~/.local/bin/okilum` |
| Windows, PowerShell | `& "$env:LOCALAPPDATA\BeFeast.Okilum\current\cli\okilum.exe" cored …`. The installer adds this `cli` folder to the user's `PATH` |

- On Windows `current\okilum.exe` is the window program: it prints nothing in a console. Use the one in `cli`.
- On Linux the AppImage launcher runs before the command. While it is applying or recovering an update it can show its own notice and exit with 1 and a message on stderr; run the command again after the update.
- An Okilum build from before this subcommand prints its own usage text and exits with 2.
- A source build also has a separate executable, `okilum-cored`, with the same commands and the AI Brain service ([building](building.md)). No package contains it.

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

Global flags: `--vault`, `--index-dir`, `--state-dir`. **`--vault`** defaults to **`OKILUM_VAULT`**, else the vault chosen in the app (Reader default, else most recent). The current folder is not used: pass `--vault .` when you work in the vault.

Output is **JSON on stdout** (`{"ok": true, …}` or `{"ok": false, "error": …}`). Usage text goes to stderr (exit **2**), as does the message for a vault folder that does not exist (exit **1**).

### Exit codes

| Code | When |
|------|------|
| 10 | `not_found` |
| 11 | `forbidden` — direct `write` outside **Settings → Agents and T3** allowed folders |
| 12 | `conflict` — stale `expected_revision` |

## Revision workflow

1. `read` → note `revision`.
2. For edits outside allowed folders, `propose` with that revision (note unchanged until the user accepts in Okilum).
3. For allowed folders only, `write` with the same revision and a unique `--operation-id` (idempotent retries).

## Agent edit queue

In the desktop app, **Agent: Queue edit** collects up to 10 selections of a note, each with a short instruction. **Send batch** opens one new T3 session in the T3 project whose workspace is the vault, and sends it the note path, `expected_revision` and every item's byte range, quote and instruction. The session answers with one `propose_edit` per item.

- The T3 server is the one named by the nearest project above the note (`t3.environment`), otherwise the app's connection. If several T3 projects use the vault, that project's `t3.manager.project_id` decides; without it nothing is sent.
- A selection made in Read mode is queued as the exact place in the saved note, also when its text repeats. If that place cannot be told (for example the text comes from an embed), nothing is queued and the app asks to select it in Edit mode. On an area or topic page the same holds for the text of its note. A selection with text that Okilum added to the page, or with text of an embedded note, is refused with that reason.
- If the note changed since the text was queued, **Send batch** follows the change to the same place in the saved note. For text that occurs more than once, the line with it must also be unchanged. When a repeat still makes the place uncertain, nothing is sent and the app asks to queue the text again.
- The queue is cleared only after T3 acknowledges the message; after an error the items stay. *Not sent* means that T3 has none of the edits. *Not confirmed* means that T3 may already have them, and names the session; the unchanged batch sent again resumes that session. After a change of the note or the queue, **Send batch** names it again and starts a new session only if you choose so.
- The proposals of one batch can be accepted in any order. After an Accept, every pending proposal of the same note revision whose byte ranges do not overlap the accepted ones moves to the new revision, so its `expected_revision` and diff change. Overlapping edits, two insertions at one point, proposals sent as whole content or stored by an earlier Okilum, and any other change of the note keep the conflict.
- **Accept** writes only the diff on screen. If that proposal moved meanwhile (for example, another window accepted one), nothing is written and the updated diff is shown for another look. There is no **Accept** while the note is not the version the edit was made for, or cannot be read as text; it returns by itself when the note does. The banner says how many diff lines it leaves out and names line endings that change.
- Proposals are stored in the Okilum state of the machine where the session runs. With T3 on another machine they do not appear in this app.

## Fragment addresses

Use `outline` to discover `address` values. Fragments follow wikilink rules: `Note#Heading`, `Note#^block-id`, with `--from` when resolving from another note’s context.

## Skill file

Run `okilum cored skill install` to copy the repository skill to:

- Cursor: `~/.cursor/skills/okilum/SKILL.md`
- Codex / other: `~/.agents/skills/okilum/SKILL.md`
- Claude Code: `~/.claude/skills/okilum/SKILL.md` (copy manually or use `--dest`)

The desktop **Settings → Agents and T3** screen lists the same destination paths for allowed-folder direct writes.