# PDF tool: test fixtures and engine spikes (#3371)

Slice S1 of the PDF tool epic (#3369). The core crate is `crates/okilum-pdf`
(S0, #3370). This note records the test fixtures, the independent-reader
check and the spike results that later slices (page operations, unlock,
forms) build on.

## Fixture matrix

Fixtures are generated at test time; no PDF binaries are added to git. The
generators live in `okilum_pdf::fixture` behind the `fixture-matrix` feature,
which this crate's own tests always have. `lopdf`, `hayro` and
`jpeg-encoder` are optional dependencies enabled only by that feature (and
dev-dependencies), so they never ship in the app. `test-support` alone, which
the shell crates enable for their tests, does not pull them in.

| Generator | Contents |
|---|---|
| `forms(need_appearances)` | One page. Text `name`, multiline `notes`, read-only `id`, Cyrillic `ru`, Hebrew `he`; checkbox `agree`; radio group `color` (two widgets); combo `country`; list `langs`; `address` parent with inherited `/FT` and kids `street`, `city`. `need_appearances = true` sets `/NeedAppearances true` and writes no `/AP`; `false` writes an appearance stream for every widget. `FORM_FIELDS` lists names, kinds and widget counts. |
| `images()` | One page, `IMAGE_FIXTURE` lists placements: RGB JPEG (used twice), Adobe CMYK JPEG, Flate RGB, 1-bit gray, RGB with an `/SMask`, an inline image (`/AHx`), and an image inside a Form XObject. |
| `structure()` | Four pages: Letter, A4, 300×200 with `/Rotate 90`, Letter with `/Rotate 270`. Outlines `Introduction` → page 1 and `Глава 2` → page 3, an AcroForm with one text field, a URI link, a GoTo link and a `/Text` note. |
| `signed()` | One page with a `/Sig` field whose `/ByteRange` covers the whole file. `/Contents` is zero-filled: signed for detection and preservation tests, never valid for validation. |
| `pdf(pages)` | The S0 coloured-page generator, unchanged. |

The encrypted files a–f stay in `scripts/qa/make-pdf-fixture.py` (pikepdf).

Not generated:

- **JPX (JPEG 2000).** No encoder exists in the dependency tree. The vault PDFs
  on the pool host cover it.
- **A cryptographically valid signature.** Signing is v3 work (PAdES).

## Independent-reader check

`fixture::readable_everywhere(bytes) -> Result<Readback, String>` and its
panicking form `fixture::assert_readable_everywhere(bytes)` open a file in
three readers:

- PDFium, through `PdfDocument::open`, rendering every page 200 px wide;
- lopdf, `Document::load_mem`, resolving every page dictionary;
- hayro 0.8, a second, pure-Rust renderer, rendering every page about 200 px wide.

The check fails when a reader cannot open the file, when the page counts
differ, or when a page has no non-white pixel in either renderer. Every
fixture above passes it.

Negative controls (`truncated_and_reader_specific_files_fail_the_independent_reader_check`):

- the structure fixture cut to two thirds of its length fails;
- so do non-PDF bytes and a page with no marks.

Observed on Linux, 2026-12-01: the structure fixture is 2732 bytes. Cut to
1821 bytes, it is already rejected by PDFium (`Unreadable`), so lopdf and
hayro are not reached. The blank-page control fails in the ink step.

The image fixture also records each placement's centre colour in both
renderers. They agree within a few levels everywhere except the 1-bit
checkerboard (PDFium 101 grey, hayro black): at this scale PDFium smooths the
1-bit edges and hayro does not. The colour assertions therefore cover only the
solid images: Flate blue, the Form XObject orange, the inline magenta and the
CMYK cyan. Both engines render the CMYK JPEG as rgb(0, 174, 239) with
`/Decode [1 0 1 0 1 0 1 0]`.

## Spike results (PDFium chromium/8125, pdfium-render 0.9.6)

Each result is asserted by a test in `crates/okilum-pdf/src/spikes.rs`, so a
PDFium bump that changes the behaviour fails there first.

### 1. Does PDFium page import keep AcroForm and outlines?

**No.** `PdfPages::append` (`FPDF_ImportPages`) into a new document copies the
pages and their `/Annots`, but not the catalog's `/Outlines` or `/AcroForm`.

The structure fixture (4 pages) and the form fixture (1 page) were merged into
a new document. The output had:

- 5 pages;
- no `/Outlines`, no `/AcroForm`, 0 PDFium bookmarks, `form()` = `None`;
- all 13 widget annotations still on their pages, but orphaned: PDFium reports
  0 form fields;
- both link annotations on page 1.

The output still passes the independent-reader check.

Consequence for S3 (merge): to keep forms, the merge must rebuild `/AcroForm`
(`/Fields` from the imported widgets' top-level parents, plus `/DR`, `/DA`
and `/NeedAppearances`). To keep outlines, it must rebuild `/Outlines` with
destinations remapped to the new page objects, using lopdf. Until then, merge
says what it drops. Test: `spike_page_import_drops_acroform_and_outlines_but_keeps_widgets`.

Side finding: pdfium-render 0.9.6 `PdfPageLinks::get(i)` passes `i` as the
`FPDFLink_Enumerate` annotation cursor, not as a link index. When a non-link
annotation comes before a link, that link is returned twice. The structure
fixture's page 1 (a widget, then two links) enumerates three links. Count link
annotations with `annotations()` and `PdfPageAnnotationType::Link` instead.
The structure test pins this behaviour.

### 2. Is the `FPDF_REMOVE_SECURITY` output unencrypted?

**Yes.** Files a, c, d, e and f were each opened with the user password
through the zeroizing registry path:

- a: AES-256, R6;
- c: AES-128, R4;
- d: AES-256, R6, empty owner password;
- e: RC4-128, R3, damaged xref;
- f: AES-128, R4, junk before the header.

`FPDF_SaveAsCopy` with flag `FPDF_REMOVE_SECURITY` (4 in the 8125 bindings)
then wrote a copy that:

- has no `/Encrypt` (raw byte scan and lopdf agree);
- opens in PDFium with no password and reports no encryption;
- still finds "sample" on page 1;
- passes the independent-reader check with 3 pages.

Control: the same save with flags 0 keeps `/Encrypt` and needs the password.

The constant is not public in pdfium-render (its `bindgen` module is
private), so `spikes.rs` mirrors it with a comment. The deprecated value 3
must not be used.

**Owner-only file b, opened with no password:** the flag also strips the
restrictions and writes an unencrypted copy. PDFium enforces nothing here.
The core must enforce Oleg's 30.11 policy itself, before it calls
`FPDF_SaveAsCopy`: restrictions are dropped only with the owner password.

Test: `spike_remove_security_writes_an_unencrypted_copy`.

### 3. Does pdfium-render `set_value` regenerate appearances?

**No.** In the form fixture, `PdfFormTextField::set_value("WWWW…")` on
`name` (old value `Ada`, with an appearance stream) changed `/V`. It left the
`/AP /N` stream byte-identical: it still draws `(Ada) Tj`. A hayro render of
the field rectangle had the same ink before and after (716 pixels).

pdfium-render implements `set_value` as `FPDFAnnot_SetStringValue(annot, "V", …)`,
a plain dictionary write. Any reader that honours the existing appearance
shows the old value.

Consequence for S5 (forms): filling must regenerate appearances. Options:

- PDFium's form-fill path (`FORM_OnFocus`/`FORM_ReplaceSelection`, and
  `FORM_SetIndexSelected` for choices) on a loaded page with a form handle;
- or remove `/AP` and set `/NeedAppearances true`, which leaves the
  appearance to each reader and fails the hayro check;
- or write the appearance stream ourselves.

S5's acceptance ("visible in a hayro render") rules out the second option.

Test: `spike_set_value_does_not_regenerate_the_appearance`.

## Image extraction and image copy (S6, #3376)

`PdfDocument::extract_images()` (`crates/okilum-pdf/src/images.rs`) visits
every image object on every page, in drawing order, including images inside
Form XObjects (nested up to 32 levels) and inline images. It returns
`ExtractedImages` in memory and writes no files:

- **JPEG pass-through.** A single `/DCTDecode` filter (or the inline
  abbreviation `DCT`) with a grey, RGB, CalGray, CalRGB or ICCBased colour
  space, a JPEG frame of 1 or 3 components matching the image size, and no
  transparency is returned byte-identical as `.jpg`.
- **PNG for the rest.** Every other image is rendered by PDFium on its own
  (`FPDFImageObj_GetRenderedBitmap`) with its matrix temporarily set to its
  pixel size, so the output keeps the image's own resolution. The soft mask
  becomes the PNG alpha channel. CMYK, `/Decode`, indexed and 1-bit images
  come out as RGB. The original matrix is restored afterwards. The page is
  never regenerated, so the open document still renders the same.
- **Duplicates.** Outputs with identical format and bytes are kept once.
  `ExtractedImage::pages` lists every placement. Names are
  `page-<p>-image-<n>.<ext>` from the first placement.
- **Skipped placements stay visible.** Images over 2^26 pixels, and images
  PDFium cannot decode, are listed in `skipped` with a reason.
- **Copy permission.** Extracting is copying. A document whose copy bit is
  off, opened without the owner password, returns `CopyNotAllowed`.

Writing to disk goes through the `ImageSink` trait (`ExtractedImages::write_to`,
one call per distinct image). The S2 output writer implements it.

`copy_image(&ExtractedImage)` decodes the image to RGBA
(`clipboard_image`, unit-tested without a clipboard). It puts the image on
the system clipboard through `arboard`, the crate Okilum already uses for
rich copy. arboard's `image-data` feature is now on. The clipboard owner
lives for the whole process, because on X11 the offer disappears with its
owner.

Fixture results on Linux, 2026-12-01: 8 placements give 7 images. The RGB
JPEG used twice is written once, byte-identical. The CMYK JPEG gives an RGB
PNG of rgb(0, 174, 239) ±16, the same colour both page renderers show.
The `/SMask` ramp comes back as alpha `64 + 6x` ±3. The Form XObject's
orange image and the 8×8 inline image are found.

JPX images are converted to PNG, not passed through as `.jp2`. No fixture
covers them, and few viewers open `.jp2`.

## Page operations (S3, #3373)

`okilum_pdf::pages` (`crates/okilum-pdf/src/pages.rs`) adds `merge`,
`extract`, `split` (`Split::Ranges` or `Split::Every(n)`), `reorder`, `rotate`
and `delete`. Each takes source bytes (the in-place three also take a
`SourceFile`, see «Replace») and returns a `PageOpOutput` in memory; none of
them writes a file. Page indices are zero-based.

What each operation keeps:

| Operation | How | Kept | Not kept |
|---|---|---|---|
| `merge`, `extract`, `split` | New document, `FPDF_ImportPagesByIndex` | Page content, inherited `/Resources`, page boxes and `/Rotate`, annotations, and links. An internal link (a `/Dest` or GoTo to another page) keeps its target when that page is in the same 32-page import call: link targets are imported first, then the chunk is moved into order | Outlines and the `/AcroForm` (S1 spike 1). Imported widgets keep their appearance but are no longer fillable fields. Internal links whose target is not in the output, lies in another import call, or forms a cycle with the linking page lose their destination: PDFium maps pages per call and drops references to pages it has not mapped yet, and its public API cannot set a link destination afterwards. Named destinations (`/Names /Dests`, `/Dests`) are catalog entries and are not kept, so a link to a named destination loses its target even when the page is imported. Embedded files (`/EmbeddedFiles`) and every other catalog entry are not kept either. `PageOpOutput::dropped` reports outlines, forms, signatures, attachments and the number of lost explicit links. Never replaces a file |
| `reorder`, `rotate`, `delete` | The source document edited and saved in full (`FPDF_MovePages`, `FPDFPage_SetRotation`, `FPDFPage_Delete`) | The whole catalog: outlines, forms, metadata. Internal links | After `delete`, outline entries, fields and links that pointed at removed pages stay and lead nowhere (`dropped.internal_links` counts the links). A full rewrite invalidates digital signatures (`dropped.signatures`) |

`reorder` and inherited attributes: `FPDF_MovePages` re-parents every moved
page in the page tree, so a page would lose the `/Rotate`, `/MediaBox`,
`/CropBox` or `/Resources` it inherits from an intermediate `/Pages` node,
or pick up another node's. PDFium can read a page's own `/MediaBox` but not
an inherited one, and cannot copy an inherited `/Resources` at all. So:

1. The pages are moved in place only when every page has its own
   `/MediaBox`. Each page first gets its effective `/Rotate` and crop box as
   its own entries.
2. The saved result is reopened and every page compared with its source
   page: own `/MediaBox` and effective crop box (within 0.01 pt), `/Rotate`,
   a hash of its page objects (type, bounds, path segments, image size,
   descending into Form XObjects), an exact-pixel render 400 px wide, text and
   ink. Matching ink alone is not enough: a page that picked up another
   node's Form XObject of the same size has the same ink.
3. An inherited `/MediaBox`, or any mismatch, rebuilds the reorder by import,
   which copies all four inherited attributes. That result is a new document:
   it reports what it drops, like `merge`, and never replaces the original.

The in-place edits of `rotate` and `delete` get the same comparison (turned
pages are compared on everything but pixels); a mismatch there is
`PageOpError::ContentChanged`.

Rules:

- **Encrypted sources are refused** (`PageOpError::Encrypted`), including
  owner-password-only files that open without a password. A new document
  would drop their protection without the owner password. Unlock first (S4).
- **Rotation is relative.** `Rotation::Clockwise90`, `Rotate180` and
  `CounterClockwise90` are added to each selected page's current `/Rotate`.
- **No silent choices.** A duplicate page, a page out of range, an empty
  selection, a reorder that is not a permutation, or a delete of every page
  is an error, not a guess.
- **Progress and cancel.** `OpControl` carries an optional progress callback
  (pages done of the total, on the calling thread) and a cancel flag. Both
  are checked between engine jobs of at most `IMPORT_CHUNK_PAGES` (32)
  pages, so viewer renders interleave on the PDFium thread, and once more
  after serialization. A cancelled operation returns `Cancelled` and produces
  nothing.
- **Verified publish.** `PageOpOutput::pages` records the text, `/Rotate`
  and ink of every output page, read from its source page; the ink is
  rendered from a second, read-only copy of the source as the output will show
  it (rotation included), so rendering never changes what is saved.
  `PageOpOutput::write` publishes through `write_output` (S2) with
  `output_check()`: the staged file must have that page count, and every page
  that text, rotation and ink (within 2%), before it appears. A page that
  turns blank fails even when its text and rotation match.
- **Replace only when nothing can be lost.** A new file is the default and
  always allowed. Suggested names: `OutputTarget::tagged_next_to(source,
  "merged")` gives `<name> (merged).pdf`, `"pages 1-3"` gives
  `<name> (pages 1-3).pdf`. `OutputTarget::Replace` is refused with
  `OutputError::ReplaceNotAllowed(ReplaceRefusal)`, and nothing is written,
  unless all of these hold (`PageOpOutput::replace_refusal()` says which
  one fails before a target is chosen):
  - the output is an in-place edit (`reorder`, `rotate`, `delete`), not
    `merge`, `extract`, `split` or a reorder rebuilt by import
    (`NewDocument`);
  - the operation was given a `SourceFile` (`NotReadFromFile`), and the path
    passed to `write` is the one it was read from (`OtherFile`);
  - the source has no form and no signature (`MayBeSigned`): PDFium 8125's
    `FPDF_GetSignatureCount` only walks the top level of `/AcroForm /Fields`,
    missing `/Kids`-nested signature fields and `/Perms /DocMDP`, so any
    `/AcroForm` or XFA form fails closed, and a raw scan for `/Sig`,
    `/ByteRange`, `/Perms` or `/DocMDP` adds signature hints outside a form.
    A full rewrite would invalidate a signature; incremental signing-safe
    edits are a later slice (design 4.1);
  - `dropped` is empty (`LosesStructure`), so a `delete` that strands an
    internal link is a new file too.
- **Replace is bound to the file the operation read.** `SourceFile::read`
  reads through the writer's pinned, no-follow folder walk and records the
  absolute path, the file's identity (device and inode on Unix; Windows
  binds path and bytes) and its bytes. Replace succeeds only while that path
  holds that same file with those same bytes; a newer revision or another
  file moved onto the path is `OutputError::RevisionConflict`.
- **Signatures are disclosed.** `dropped.signatures` is set when PDFium
  counts a signature or the raw scan finds one, for every output, so the loss
  is known before a new file is chosen.

Tests (`crates/okilum-pdf/src/page_tests.rs`) run on the S1 fixtures. They
read the per-page text with PDFium and `/Rotate` with lopdf, and pass every
output through the independent-reader check. Negative controls:

- a rotate expectation applied to the unrotated file fails verification;
- a swapped page order fails on the text;
- a page without its drawing fails on the ink;
- none of them publishes a file.

Review regressions (#3406 r1), each failing on `f8f95181b`: a reorder of a
page that inherits `/Rotate -90`, a media box and (in a second case) its
`/Resources` from an intermediate node; `Replace` of a rotated signed
fixture; `Replace` after a newer revision appeared, or of an unrelated file;
a merge, and a swapped extract, of the structure fixture's page 1 → 2 link.

Review regressions (#3406 r2), each failing on `d994b22f2`: a reorder whose
moved page would pick up the root's same-ink Form XObject, and one whose page
inherits `/MediaBox [0 0 400 250]` and `/CropBox [0 0 350 220]`; `Replace`
after the reorder fallback of a file with `report.csv` attached; `Replace` of
a nested signature field, of `/Perms /DocMDP`, and of an unsigned form;
`Replace` of the second of two byte-identical merged files.

Observed on Linux, 2026-12-01: merging two 150-page files took 18 ms in a
debug build, with 11 progress events. The output was 97,770 bytes from
2 × 46,471 bytes of input; the shared font is copied once per 32-page import
call. Cancelling at 64 pages returned `Cancelled` with the last progress at
64 of 300.

## Safe output writer (S2, #3372)

Slice S2 adds `okilum_pdf::output` (`OutputTarget`, `OutputCheck`, `VerifiedPdf`,
`PublishedOutput`, `OutputError`, `ImageFolderSink`, `write_output`) and extracts
the GPUI-free, vault-free reader save primitives from `okilum-core` into
`crates/okilum-safe-write` so `okilum-core` and `okilum-pdf` share one
implementation:

- **`OutputTarget::NextTo(name)` (default):** validates a portable single
  filename, normalizes a missing `.pdf` suffix while preserving `.PDF`
  (byte-wise, so names such as `文档` never split a character), stages and
  `fsync`s the bytes in the pinned destination directory, verifies the staged
  file, and publishes create-only (`RENAME_NOREPLACE` / `renameatx_np` with
  `linkat` fallback on Unix; a create-only rename of the staging handle itself,
  `SetFileInformationByHandle(FileRenameInfo)`, then a flush, on Windows).
  Occupied names — including symlinks and dangling symlinks, and a name a
  racing creator takes between the check and the publication — advance to
  `<stem> 2.pdf`, `<stem> 3.pdf`, … without overwriting.
- **`OutputTarget::Replace`:** requires `expected_source: Some(&[u8])` (page
  operations pass the bytes they read, see S3) and
  reuses the reader save contract: refuses symlinks, dangling symlinks and hard
  links (`nlink != 1`), stages and `fsync`s `.okilum-save-*` in the same folder
  preserving permissions/DACL, verifies the staged file on disk, and publishes
  via atomic exchange (`RENAME_EXCHANGE` / `renameatx_np` on Unix;
  `ReplaceFileW` on Windows). The displaced file must be the revision checked
  at preparation: on Unix the same inode as well as the same bytes, so a
  same-bytes replacement with other permissions is refused. On Unix, the
  proposed inode gets the current source mode before the exchange. Both sides
  are checked and any mismatch reverses the exchange before the directories
  are synced. The displaced inode is retained in a private, hidden
  `.okilum-save-*` directory beside the original. On Windows, the displaced
  inode is retained in a hidden `.okilum-save-*.previous` file. The full path
  is returned in `PublishedOutput::displaced_backup`. A Unix volume without
  an atomic exchange (`EXCHANGE` unsupported, e.g. many network mounts) is
  refused before the source moves: the link fallback empties the canonical name
  for a moment and has no recovery record, so a crash there would lose the PDF.
  `NextTo` still works on such volumes.
- **Folder chain:** the supplied parent path is never canonicalized. It is
  opened component by component without following links (Unix `O_NOFOLLOW`,
  Windows reparse-point refusal), pinned, and revalidated against the supplied
  path at publication; a symlink anywhere in the chain is refused.
- **Pre-publish verification:** `write_output` reads the flushed staging file
  back through a checked descriptor or handle, checks exact byte equality,
  the `%PDF-` header and the `%%EOF` trailer, opens the bytes in PDFium, verifies
  page count and renders every page to count ink, then runs `OutputCheck`
  post-conditions (`expected_pages`, `require_ink_every_page`,
  `require_unencrypted`, and custom closures). A failed check removes only the
  owned staging file and leaves the original PDF byte-identical.
- **Verified bytes are the published bytes:** on Windows the staging file is
  held open without write sharing from verification on, so it cannot change;
  `NextTo` publishes by renaming that handle. `Replace` checks the recorded
  staging identity and bytes under the lock, releases it only because
  `ReplaceFileW` refuses to open a replacement another handle shares, and
  re-reads the published file. If the installed file has changed identity or
  bytes, the checked original is restored and the file at the published name
  is kept separately. If Windows reports that it moved only the original to
  backup, recovery restores it to a vacant name through its checked handle.
  If a concurrent file occupies the name, the original stays at the reported
  backup path. These recovery paths also apply to Markdown saves on Windows.
  On Unix, the staging name used for verification is never used for the
  publication syscall. A fresh inode in a pinned private directory is written
  with the verified bytes, flushed and compared byte for byte before it can be
  published. Changing the exposed staging entry cannot affect that inode. The
  published entry is checked again before syncing the destination directory.
  The private copy isolates publication from edits to the staging entry by a
  sync client. A process running as the same user can still modify files it
  can access.
- **`ImageFolderSink` (`ImageSink`):** opens and pins its folder at
  construction and publishes every extracted image (`#3376`) into that same
  folder through the create-only staging + read-back byte verification + `" 2"`
  collision suffix path. A write after the supplied path stops naming the
  pinned folder is refused.
