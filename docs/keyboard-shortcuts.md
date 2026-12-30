# User keyboard shortcuts (#2626)

Settings → **Keyboard Shortcuts** lists actions, their contexts and current
shortcuts, with Default / Modified labels. Search accepts an action name, context
or combination. Record captures the next key press without invoking its existing
action; modifiers alone are ignored. Esc cancels recording and keeps Settings
open. Confirm assigns the captured combination; it does not save automatically.
The recorder can use Global, ReadMode or Editor; existing specialized contexts
are retained unless another context is selected. An action can have several combinations. Clicking a combination disables it;
Reset restores that action/context, and Reset all removes the user overrides.

Assigning a combination already used in the same context offers **Reassign
shortcut** or Cancel. Reassign removes the old assignment in that context.
Resetting an action also asks before taking a default key from another modified
action. Overlapping broader/global contexts produce warnings; ReadMode and
Editor can use the same combination independently. Ctrl+Alt on Windows warns
about AltGr, and commonly reserved OS/window-manager combinations have a soft
warning. Okilum cannot capture a combination the OS never delivers.

## Quote formatting

**Quote (#2625):** Format → Quote, also in the editor's context menu, toggles
one outer blockquote level with Control+Shift+Q on every OS. It applies to the current line
or every line touched by a selection in Source and Live Preview; an ending at
the next line's start leaves that line alone. When every selected line already
has a `>` marker, it removes one level. Otherwise it adds `> ` to every selected
line, including blank lines and already quoted lines. Text, indentation, BOM
and line endings are retained. Each toggle is one Undo step and does not save
the file. Frontmatter and selections with boundaries inside fenced code are
left unchanged, matching the other formatting commands' source guards.
The `okilum::ToggleQuote` action uses the Editor context and can be rebound here.

## Reader sidebar navigation (#2988)

Reveal in Tree (Cmd+Shift+L on macOS, Ctrl+Shift+L on Linux/Windows) focuses
the sidebar cursor at the open document, without a mouse.

The Tree cursor (focus outline) and the open document are independent. Up/Down
move the cursor without opening a document. Right expands a folder or enters its
first child; Left collapses it or selects its parent. Arrow navigation replaces
a multiple selection. Typing a letter or digit in the focused Tree (or Now feed)
jumps to the next visible matching folder (or note/file if no folder matches),
wrapping around without opening notes or expanding folders; fast typing builds a
prefix and repeating the same letter cycles through matches (#4540). While the
Tree or Now feed has focus, `j` and `k` act as ordinary letters for type-ahead;
elsewhere in the Reader they keep `ListNext` / `ListPrev`, and `Ctrl+Up` /
`Ctrl+Down` keep working in the Tree. These keys leave focus in the Tree.

In Read mode, with focus on the page, Space scrolls one page down and
Shift+Space scrolls one page up (matching Page Down / Page Up) without taking
Space away from focused buttons, checkboxes, links, media players, Quick Look,
the Tree or text fields (#4541).

Space opens a read-only preview of an attachment. While that preview is open,
Up/Down follow the cursor without adding document history or changing the open
document. Space or Escape closes the preview and restores the document. macOS
prefers native Quick Look; if the system cannot provide a controller, the bounded
Reader preview takes over for that session. Its existing format/size limits and
explicit unsupported/decode messages still apply. Space on a note opens it; when the selected row is the currently open note in
Read mode, Space scrolls one page down and Shift+Space scrolls one page up
while keeping focus in the Tree (#4553). Space on a folder expands/collapses it
using ordinary folder activation.

Enter opens an attachment in the Reader, including formats that only have a
file card. Enter on a note/folder retains inline rename, as does F2; input fields
own Enter, Space and arrow keys while renaming. Cmd+Down on macOS, Ctrl+Down on
Linux/Windows, explicitly opens any selected row; for a folder this toggles it
and opens its index when expanding. These actions never launch an external app.
Ordinary activation leaves Tree focus available for the next key, except compact
window layouts that dismiss the sidebar after choosing a document. Mouse click,
double-click, modified selection and disclosure behavior remain the same.

## Show in Finder / folder / Explorer

**Reveal (#612, #3110, #3133):** Option+Command+R on macOS, Alt+Super+R on
Linux and Ctrl+Shift+U on Windows shows the open file, or the sidebar item under
the tree cursor, selected in the system file manager. Windows does not get
Win+Alt+R: the Xbox Game Bar starts a screen recording on it and the key never
reaches Okilum. It does not get Ctrl+Shift+S either, which Windows apps use for
Save All; Ctrl+Shift+E, the mnemonic choice, is Live Preview. When Explorer can
neither select the item nor open its folder, a toast says so instead of the
action doing nothing.

## Open in the default code editor

**Open in default code editor (#1400):** Option+Command+O on macOS and
Ctrl+Shift+A on Linux and Windows opens the open document in the default code
editor, the one the «Open in <Editor>» toolbar button names (the last editor
used, else the first installed). Command/Ctrl+O stays Open File, and
Ctrl+Shift+O Open Folder; Linux and Windows get no new Ctrl+Alt+letter (AltGr).
A dirty draft is saved first, and the caret line is passed where the editor
takes one. The action is `okilum::OpenInDefaultEditor` in the Reader context
and can be rebound here.

## Open in terminal

**Open in terminal (#2837, #3134):** Option+Command+T on macOS, Alt+Super+T on
Linux (next to Reveal, Option+Command+R) and Alt+C on Windows opens the
system terminal in the folder of the open file, or of the sidebar item under the
tree cursor; a folder opens itself. Windows does not get Win+Alt+T: the Xbox
Game Bar shows or hides its recording timer on it and the key never reaches
Okilum, Ctrl+Shift+U is Reveal and Ctrl+Shift+A is Open in default code editor
(#4333). The same item is in the sidebar row menu, the
file header's Open with menu, note Document actions and the palette
(type «terminal»); menus show the live key. The action is
`project_terminal::OpenInTerminal` in the Reader context and can be rebound
here. It is unrelated to Open terminal (Ctrl+J / Cmd+J), which opens the active
project's terminal (docs/project-terminal.md).

## Agent: Queue edit

**Queue edit (#3970, #4333):** Shift+Command+A on macOS and Alt+Q on Linux and
Windows adds the selected text to the note's agent edit queue (docs/agents.md),
in Read mode and in the editor. Ctrl+Shift+A is Open in default code editor
there. The action is `reader_agent_edit_queue::QueueAgentEdit` and can be
rebound here; the palette («Agent: Queue edit…») shows the live key. Escape
closes the prompt, queues nothing and returns the focus to the note (#4339).

## New scratch draft

**New scratch (#3436, #3458):** Option+Command+N (`⌥⌘N`) on macOS and `Alt+N` on
Linux and Windows opens a new untitled scratch draft from anywhere — a vault
window, a single-file window, another draft window, or the start screen. `Ctrl+F7`
(`⌘F7` on macOS) remains bound as a lower-precedence secondary shortcut.

Why not other `N` combinations:
- `Ctrl/Cmd+N` stays **New note** inside a vault and sibling file creation in a
  single-file window, while opening a new scratch draft on the start screen and
  inside draft windows.
- `Ctrl/Cmd+Shift+N` is already **New Window**.
- `Ctrl+Alt+N` is not used on Linux or Windows because Windows and European
  keyboard layouts send `Ctrl+Alt` for AltGr (for example `ń` on Polish layouts;
  #2813 forbids new `Ctrl+Alt+letter` defaults on Linux and Windows).
- `Option+N` is not used on macOS because it is the system tilde dead key (`˜`).

The primary shortcut is shown in the File menu, the window menu, the «New
scratch» button tooltip in Recent, the Keyboard shortcuts list, and on the start
screen alongside `Ctrl+N` / `⌘N`. The action is `okilum::NewUntitled` (Global
context) and can be rebound here.

**New scratch of type (#3474):** Option+Shift+Command+N (`⌥⇧⌘N`) on macOS,
`Alt+Shift+N` on Linux and `Alt+T` on Windows (Alt+Shift switches the input
language there, Ctrl+Shift+B/F are Microsoft Pinyin, Ctrl+Shift+N is New
Window, and Ctrl+Alt is AltGr; `Alt+T` pairs with `Alt+N`) open a small type picker in a vault,
single-file or draft window: recently chosen types first, typing filters by
extension, name or language (`js`, `javascript`, `.py`, `yml`), Enter opens a
new draft of that type. **Change scratch type** (`draft_type::ChangeDraftType`,
no default key; «Change type…» in a draft's ⋯ menu) opens the same picker for
the draft on screen and keeps its text. Both can be rebound here. Design:
`docs/scratch-draft-types.md`.

## Recent lists and drafts (#3457)

Okilum keeps each recent list distinctly named and groups scratch drafts under a
single **Drafts** section shown first wherever drafts appear: **Recent (all
vaults)** holds scratch drafts (under **Drafts**) followed by recently opened
notes and standalone files across all vaults, opened from the toolbar **Recent**
button, **File → Recent (all vaults)…**, or the window menu (`okilum::ShowRecentFiles`);
**Recent in `<vault>`** holds only the open vault's own recent notes with a
**Drafts & Recent (all vaults)…** pointer to open all-vault recents and drafts,
opened from the toolbar `<vault> ▾` menu (and shown on the empty vault page);
the **Start screen** groups scratch drafts under **Drafts** ahead of **Recent
vaults**, opened on launch or via **New Window**; **Recent in this window**
cycles notes and drafts opened in the current window via `Ctrl+Tab` /
`Ctrl+Shift+Tab`; and **Quick open → Recent** lists the current vault's recent
notes inside `Ctrl/Cmd+P`.

## File and precedence

`keymap.json` lives beside the other JSON preferences, under
`config_base()/okilum/`. **Open keymap file** opens it in the OS's configured
editor, creating the current overrides on the first explicit request if needed.

```json
{
  "version": 1,
  "bindings": [
    {
      "context": "Editor",
      "key": "ctrl-alt-v",
      "action": "input::Paste"
    },
    {
      "context": "Editor",
      "key": "shift-insert",
      "action": "input::Paste"
    },
    {
      "context": "ReadMode",
      "key": "ctrl-k",
      "action": null
    }
  ]
}
```

Use the exact action ID shown by Settings; IDs come from GPUI's action registry.
An optional `args` value supplies parameters for actions that require them.
Keys use GPUI notation, including platform-aware `secondary` and space-separated
chords. A missing context means Global. The aliases are:

| Context | GPUI predicate |
|---|---|
| Global | No predicate |
| ReadMode | `ReaderRead && !Input && !ReaderTree` |
| Editor | `ReaderSource > Input` |

Explicit GPUI predicates are also accepted and are listed beside their actions.
Overrides replace defaults for the exact context/key pair; null disables that
combination. Other defaults remain. More specific contexts follow GPUI's native
precedence. The file is checked once per second off the UI executor and updates
without restart. Removing it restores defaults. A stale background read cannot
replace a newer accepted configuration.

The complete file is validated before changing the active keymap. Invalid JSON,
unknown actions, bad keys/predicates, duplicate context/key pairs, unsupported
versions and oversized files show an error in Settings while the last working
bindings remain active. The file is not rewritten to hide errors. Settings saves
are serialized between Settings windows, use an atomic replacement and refuse to overwrite a file changed externally since
it was loaded. Fix/reload an invalid file before editing it through Settings.

Menus, the shortcut sheet and hints use the active GPUI keymap; native application
menus are refreshed after a change. There is no gpui core patch. Note content,
vault files, OS shortcuts and other applications' configuration are untouched.

## Verification

The `keymap_2626_` tests exercise actual GPUI binding resolution and recorded-key
dispatch, Cancel/Reassign, aliases, null and multiple bindings, independent
contexts/global warnings, last-good behavior, atomic save conflict refusal,
search/reset and same-session file reload. Native platform checks remain separate
from installed tester acceptance; delivery is recorded with the first containing
beta per OS in issue #2626.

## Code and data views (#2809)

In a read-only code/data viewer, Alt+1…4 selects Table, Tree, Formatted and Raw;
on macOS use Control+1…4 to avoid the Option text-input layer. A view the file
does not offer is a no-op. Ctrl+Shift+[ / ] folds/unfolds the active view without
switching views. Linux accepts both unshifted bracket+Shift and the reported
shifted character; macOS accepts Control+{ / } as reported by its event layer.
Ctrl+Shift+C copies a node in the read-only code context, not while the file is
edited (#4338); notes retain Copy as Markdown
on their existing platform shortcut. Alt/Option+PageUp and PageDown selects the
previous/next text part. All commands are listed and rebindable; hints use the
live keymap. macOS Mission Control priority requires installed-beta verification.

### Code/data Tree rows

In a read-only code/data file Ctrl/Cmd+F focuses the shared header field; in a
table (CSV, TSV, JSON array) the field reads «Find in loaded rows» and Enter and
Shift+Enter step through matching cells (#2812). Enter and
Shift+Enter step; Esc clears and leaves Find. Tree owns Up/Down, Right to expand
or enter a child, Left to collapse or select its parent, and Enter to show the
selected node in Raw. Copy node uses Ctrl+Shift+C on Linux, Windows **and Mac**;
Copy as Markdown keeps its existing note contexts. Row menus/tooltips resolve
these commands from the active keymap.

Tables add catalogued menu commands without default keys: First row is header,
Reset table sort, Open in DuckDB, Load more rows and Go to table error. Copy
selected table cells keeps Ctrl+C (Cmd+C on Mac) inside the grid. YAML, TOML and
XML use the same Alt+1…4 / Control+1…4 view keys and Tree keys (#2813). No new
default uses Ctrl+Alt+letter, which AltGr layouts produce for printable keys.
On Windows no default is Ctrl+Alt with a key that can type a character
(letters, digits, punctuation, Space): Ctrl+Alt is AltGr there, with or without
Shift. The arrow keys type nothing with AltGr, so Ctrl+Alt+Left/Right (Focus
left/right pane) stay. No Windows default is Alt+Shift+key either (the
input-language switch). The defaults that would break these rules use
Ctrl+Shift there:

| Action | macOS | Linux | Windows |
|---|---|---|---|
| Copy as Rich Text | ⇧⌘H | Ctrl+Alt+C | Ctrl+Shift+H |
| Note width | ⌥⌘W | Ctrl+Alt+W | Ctrl+Shift+W |
| Projects | ⌥⌘P | Ctrl+Alt+P | Ctrl+Shift+P |
| Open code block externally | ⌥⌘E | Ctrl+Alt+E | Ctrl+Shift+D |
| Paste as Titled Link | ⌥⌘V | Ctrl+Alt+V | Ctrl+Shift+K |
| Maximize note | ⌥⌘F | Ctrl+Alt+F | Ctrl+Shift+Enter |
| Right panel (Contents / Linked from) | ⌥⌘\\ | Ctrl+Alt+\\ | Ctrl+Shift+Y |
| Paragraph | ⌥⌘0 | Ctrl+Alt+0 | Ctrl+Shift+T |

The Windows column also avoids Ctrl+Shift+B and Ctrl+Shift+F, which
Microsoft Pinyin takes for its emoji panel and its Simplified/Traditional
switch.

⌥⌘C on macOS is Copy vault path, as Finder's Copy as Pathname; Copy as Rich
Text used it too and moved to ⇧⌘H (#4338).

The Mac Copy node binding intentionally follows parent manager default 17
(Ctrl+Shift+C), overriding #2810 Original item 14's Shift+Cmd+C wording. The
platform acceptance uses this recorded default and the live keymap.

## Recent document switcher (#3460)

Tap Ctrl+Tab to return to the previous Markdown note or draft in this
window. The same shortcut uses Control on macOS. Keep holding Control to see
documents in most-recently-used order, with note titles and folders and the
first text line of each draft (its Untitled name while empty). Press Tab to
move toward older documents or Shift+Tab to move toward newer ones. Release
Control to open the highlighted document, or press Escape to cancel. The
editor keeps plain Tab and Shift+Tab for indentation.

## Sidebar and split view (#773)

Oleg, 2026-11-17: the Notes sidebar toggles with ⇧⌘\\ (Ctrl+Shift+\\ on
Linux and Windows; Ctrl+| where the layout reports the bar itself). ⌘\\ /
Ctrl+\\ is reserved for split view. Now / Tree,
which used ⇧⌘\\ before, keeps its View menu item and toolbar button and has no
default shortcut; Settings → Shortcuts can assign one.

## File code operations

File Edit adds these defaults to the live shortcut catalog and Format split
menu. They also work with focus in the header Find field. Markdown fenced-code
controls keep their existing host and bindings.

| Action | Linux | Windows | macOS |
|---|---|---|---|
| Format code | Shift+Alt+F | Ctrl+Shift+G | Shift+Option+F |
| Validate code | Shift+Alt+V | Ctrl+Shift+J | Shift+Option+V |
| Repair code… | Shift+Alt+R | Ctrl+Shift+R | Shift+Option+R |

Repair from a code/data read view enters Edit before opening its lower preview.
Windows switches the input language on Alt+Shift, so it uses Ctrl+Shift there.
On Linux a desktop may also consume Alt+Shift for layout switching; Settings can
rebind each command.
