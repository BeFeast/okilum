# Scratch drafts of another type (#3474)

A scratch draft is Markdown by default. It can also be plain text, JavaScript,
JSON, Python, Shell, YAML and the other code formats the code viewer
highlights (`reader_untitled/types.rs` lists them).

## Chosen option

Oleg left the choice open («не знаю»): the simplest option that covers both
uses. Both in-app entry points share one picker:

- **New draft of type…** (`Alt+Shift+N` on Linux, `Alt+T` on Windows,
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
The `document` field in `draft.json` names the file. Drafts with older
metadata use `Untitled.md`. When the named document is missing, Recent,
Save, Discard and Archive leave the folder alone. Other recognized filenames
in the same folder remain attachments.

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

1. Only one type change can run for a draft in the app. Each editor of the
   draft in this process saves and lets go. A failed save or a conflict keeps
   the draft open.
2. The worker opens the draft directory before verifying its document and
   metadata. It saves any newer crash journal through the ordinary editor.
   It holds the old and new names' editor claims through the move and checks
   the directory and source identity again. An existing destination or
   recognized sibling blocks the move.
3. The worker records the intended destination and source identity in
   `draft.json` before the rename. After an interruption, the old name
   remains authoritative if it is still present alone. The destination
   becomes authoritative if it is alone and has the recorded identity.
   An ambiguous folder stays intact. Opening a resolved draft finalizes
   its metadata before the editor can save another revision.
4. Linux and macOS rename within the opened directory using an atomic
   no-replace operation. Unix renames by name, so an outside process can
   still replace a directory entry between the last identity check and the
   syscall. A post-move identity mismatch preserves the files and leaves the
   intent unresolved. On Windows, the source rename uses the verified file
   handle, and open handles deny renames of the destination's ancestors.
5. Completion navigates only if the same pane, document and navigation
   generation are still active. A failed move can reopen an existing draft.
   A missing draft keeps the retained buffer and the deleted-note handling.

Acceptance is in `acceptance/draft-type.yaml`. The Rust tests cover
overlapping requests, missing files and legacy attachments, swapped source
files and folders, and resuming after a directory flush failure.
