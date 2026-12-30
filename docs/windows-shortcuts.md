# Windows shortcuts (`.lnk`) in a vault

Issue #4164. Slice 1, chosen by the manager as the smallest safe behaviour.

## Behaviour

A `.lnk` file stays an ordinary vault file. It is listed in the tree and in
Quick open under its own name (for example `Plan shortcut.lnk`). It is not a
note, not a symlink alias, and its target is not indexed or searched through it.
Symlinked notes (#3729) work the same way in the tree: they are listed under the
link's own name with no extra marker. The shortcut view's card says
"Windows shortcut".

Opening a `.lnk` shows a card with the shortcut name, its target and a status line:

| Target | What Okilum does |
|---|---|
| Markdown note (`.md`) | Shows the note's text read-only below the card ("Opened through a Windows shortcut. Read-only."). Edit (Ctrl+E) does nothing; there is no editor, save, write-through or alias identity. Links in the shown note are inert. A **Reveal target** button shows the file in Explorer/Files. |
| Folder | Message only, plus **Reveal target**. Not opened. |
| Any other file (including programs) | Message only, plus **Reveal target**. Never opened or run. |
| Network location (`\\server\share\…`) | Message only. No file-system access to the share. |
| Missing target | "This shortcut's target is missing." (the card shows the stored path) |
| Damaged or not a shortcut | "This shortcut couldn't be read: …" |

Okilum never launches a `.lnk` itself. "Open with default app" refuses `.lnk`
files with a visible error, and the platform helper refuses them too, because a
shortcut can point at an executable.

## Target resolution

`okilum_core::shell_link` parses the MS-SHLLINK binary format in pure Rust
(no COM, no new dependency): the header and CLSID, the skipped LinkTargetIDList,
LinkInfo (`LocalBasePath` + `CommonPathSuffix`, Unicode variants when present,
`CommonNetworkRelativeLink` net name), and StringData (`RELATIVE_PATH`,
`WORKING_DIR`). ExtraData blocks (environment-variable paths, known folders) are
not read.

Candidates, in order:

1. The absolute local path, only where it is absolute on this OS (a `C:\…` path is
   skipped on Linux and macOS).
2. The relative path, joined to the `.lnk` file's folder (`\` becomes `/` outside
   Windows). An absolute "relative" path is ignored.

The first candidate that exists decides the target. When the only target is a
UNC path or a share, the result is "network location" without any `stat`.
Parsing, `stat` and reading the note all run on a background thread, so a slow
mapped drive cannot block the UI. At most 1 MiB of shortcut and 8 MiB of target
note is read.

ANSI strings are decoded as Latin-1. A non-ASCII path stored only in ANSI may
not resolve, and then the relative path is tried.

## Out of scope for slice 1

- Editing through a shortcut (a one-way door for data, like write-through symlinks).
- Treating a shortcut as a note in search, backlinks or wikilinks.
- Following shortcuts to folders as vault folders.
- ExtraData-only targets (known-folder or environment-variable paths).

## Tests

- Unit: `crates/okilum-core/src/shell_link_tests.rs` (local + relative,
  relative-only, broken, program, folder, UNC, truncated and foreign bytes) and
  `crates/okilum-shell-viewers/src/reader_shortcut.rs`.
- Fixtures: `python3 scripts/fixtures/make-shell-links.py` writes every committed
  `.lnk` deterministically; `git diff --exit-code` after running it proves the
  committed bytes match the generator.
- Acceptance: `scripts/verify shell-link-shortcut`.
