# Inline PDF viewer (#477, slice 1)

Selecting a PDF in the reader shows its pages inline instead of the file card.
Engine choice and the slice plan are in
[the inline PDF research note](https://git.oklabs.uk/BeFeast/okilum/src/commit/43abc7c1040b76d3ab9608e2390bd0897c42f808/docs/research/477-inline-pdf.md); this note records the
decisions slice 1 made.

## Shape

- `crates/okilum-pdf` (re-exported by `crates/okilum-shell-platform/src/pdf_engine.rs`)
  opens documents, reads page sizes and renders BGRA bitmaps through PDFium.
- `crates/okilum-shell-viewers/src/reader_pdf.rs` is the GPUI viewer:
  - every page slot is sized from the page dimensions as soon as the document
    opens, so the scrollbar is right before any bitmap exists;
  - one worker per open viewer requests the visible pages first, then
    one page of margin on each side. Its queue is replaced on every frame that
    changes what is wanted, so a fast scroll never builds a backlog;
  - bitmaps live in a least-recently-used cache of 128 MB (CPU bytes; the GPU
    atlas mirrors them). Pages the viewport needs are never evicted. Every
    evicted bitmap is removed from the GPU atlas with `Window::drop_image`, and
    leaving the PDF drops the worker and all atlas entries;
  - the file is read into memory, not memory-mapped: a file truncated under a
    map would crash the process. Files over 512 MB are not opened.
  - when the vault watcher reports changes, the viewer compares the file's size
    and modification time and reopens it if it changed. Failed opens retain the
    attempted revision too, so an incomplete or missing file can recover when it
    changes. Each open result rechecks the revision to catch writes that finished
    while the worker was opening the file.

## Reading

- Fit to width: the widest page fills the pane minus 24 px a side; all pages
  share one scale so mixed page sizes keep their proportions.
- Zoom steps from 50% to 300% of fit width: ⌘/Ctrl +, ⌘/Ctrl −, ⌘/Ctrl 0, and
  the same as glyph buttons in the document header. Bitmaps are capped at
  4096 device pixels a side; beyond that a page is scaled up, not re-rendered
  (tiles are slice 5).
- The page and zoom of each PDF are kept for the session, so returning to a
  document lands where reading stopped.

## Not verified here

The tests run headless on Linux. Native GUI behaviour, frame pacing during a
fast scroll and the acceptance timings belong to the owner's Mac and the 24
linked PDFs (research doc, "Acceptance gates for slice 1").

## PDFium and protected files (#3368)

The viewer and Tree Quick Look use the same PDFium engine. All native PDF
handles stay on one worker thread. The reader keeps its visible-page-first
queue and bounded bitmap cache. Opening and reading PDFium text never adds
the PDF body to the vault index.

An encrypted PDF opens inline after entering its user or owner password.
Okilum keeps the successful password in zeroizing viewer memory so it can
reopen the current file on change. Reopening after leaving the viewer or
restarting Okilum requires the password again. The tested AES-256 revision 6
file with a nonempty user password and an empty owner password prompts for
the user password, as PDFium 8125 rejects an implicit empty credential.

Owner-only files with an empty user password open immediately. The pane
shows the applicable restrictions. **Use owner password** lets an owner grant
the viewer full permissions for the current session. **Open with default
app** hands the original file path to the OS.

Open **Find** in the pane or press Command/Ctrl+F. The viewer highlights
matches and supports Previous, Next, Enter and Shift+Enter. Drag across text
on a page to select it. **Copy** and Command/Ctrl+C honor the PDF copy flag.
The PDFium worker returns only bounding boxes for restricted documents,
so their text never reaches the selection clipboard code.

The pinned PDFium binaries live in `Contents/Frameworks` on macOS,
`usr/lib` in the AppImage, `usr/lib/okilum` in the Arch package and next to
the executable on Windows. Standalone test binaries load the same library
from their Cargo profile directory. Stage it using
`scripts/pdfium-setup.py <platform> <profile-dir> <notices-dir>` before
running the PDF unit tests. If a runner relocates the test binary, set
`OKILUM_PDFIUM_TEST_LIBRARY` to the absolute path of the staged library
for the test process. The encrypted matrix is generated at test time
from a synthetic three-page document with pikepdf.

Okilum wipes its password entry, retained credential, and temporary C string.
The upstream PDFium parser retains its own password bytes while the native
document is open and does not guarantee that its allocator wipes them on
release.
