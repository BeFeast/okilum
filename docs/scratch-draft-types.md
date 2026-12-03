# Scratch drafts of another type (#3474)

A scratch draft is Markdown by default. It can also be plain text, JavaScript,
JSON, Python, Shell, YAML and the other code formats the code viewer
highlights (`reader_untitled/types.rs` lists them).

## Chosen option

Oleg left the choice open («не знаю»): the simplest option that covers both
uses. Both in-app entry points share one picker:

- **New draft of type…** (`Alt+Shift+N` on Linux, `Ctrl+Shift+B` on Windows,
  `⌥⇧⌘N` on macOS; also in the window menu) opens the picker and
  then a new draft of the chosen type.
- **Change type…** in an open draft's ⋯ menu opens the same picker for that
  draft. The text stays.

The picker lists recently chosen types first (`<state>/untitled-types`, five
entries), then the rest with Markdown first. Typing filters by extension, name
or language alias. Enter or a click picks a type. Esc closes the picker.

A second **system** shortcut (outside Okilum, like part 1's `--new-draft`,
#3473/#3475) is left for a follow-up once #3475 lands: it would pass a type to
`--new-draft` and needs no new storage.

## The type is the document's extension

A draft folder holds one document, `Untitled.<extension>`: `Untitled.md` as
before, `Untitled.js`, `Untitled.json` and so on. The extension is what every
viewer already reads, so highlighting, Format/Validate/Repair, the code view
and Save follow it, and no second setting can disagree with the file.
`reader_untitled::document(folder)` finds the document (`Untitled.md` first,
then the type list's order), and all draft code goes through it instead of
the old fixed name. Drafts created before this change are `Untitled.md` and
keep working unchanged.

A code or data draft opens in the code view (a file preview with its own
editor), titled by its file name (`Untitled.js`). Recent and Open lists show
its first line, or its numbered name with the extension (`Untitled 2.js`).
The draft checks (`current_draft`, the editor release) read the selected
file, which covers notes and file previews alike. Save proposes `<name>.<extension>`: a
Markdown or text draft is named after its first line as before, a code draft
after its draft name. A chosen name without an extension gets the draft's
own. Only Markdown drafts get the link rewriting Save does for attachments.
Other types are saved exactly as typed.

## Changing the type never loses text

Changing the type renames a file in Okilum's state folder, so it follows the
same rules as Discard:

1. Every editor of the draft in this process saves and lets go first
   (`release_draft_editor`). If one cannot (a conflict, a failed save), nothing
   happens and the draft stays as it is.
2. Off the UI thread: the draft is verified as a draft of this session. An
   unsaved crash journal is saved through the normal safe-save path. The
   editor lock is claimed and held through the rename.
3. The rename is a hard link to the new name followed by removing the old
   name, so one of the two names always holds the full text. An existing file
   is never replaced: a taken name refuses. If the old name cannot be removed,
   the new link is removed and the original stays. File systems without hard
   links fall back to a plain rename after checking the new name is free.
4. The window reopens the draft under its new name. On any failure it reopens
   the unchanged draft and shows why.

A crash between the link and the unlink leaves both names: `Untitled.md` wins
and the other file shows up as an attachment, with nothing lost. Tests:
`reader_untitled::types::tests` (rename failure keeps the original draft and
its text, a taken name is never replaced, journal-only text is saved first,
an open editor delays the change). Acceptance: `acceptance/draft-type.yaml`.
