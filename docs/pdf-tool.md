# PDF tool: test fixtures and engine spikes (#3371)

Slice S1 of the PDF tool epic (#3369). The core crate is `crates/okilum-pdf`
(S0, #3370). This note records the test fixtures, the independent-reader
check and the spike results that later slices (page operations, unlock,
forms) build on.

## Install the unsigned beta

Each `main` change to the PDF app publishes an unsigned beta of the standalone
tool (`okilum-pdf`). Its downloads and checksums are listed in the
[Okilum PDF section of the GitHub Beta release](https://github.com/BeFeast/okilum/releases/tag/beta)
and in [`beta.json`](https://updates.befeast.com/okilum-pdf/beta/beta.json).
Every build folder has `SHA256SUMS` and `NOTES.md`. A beta gets no in-app
updates; to update, install the newer beta over the old one. The layout is
described in [PDF packaging](pdf-app-packaging.md#unsigned-beta).

Check a download first: `sha256sum -c SHA256SUMS` (macOS: `shasum -a 256 -c SHA256SUMS`)
in the folder that holds the files.

- **Linux AppImage (x86-64):** `chmod +x Okilum-PDF-x86_64.AppImage`, then run it.
- **Arch Linux (x86-64):** `sudo pacman -U okilum-pdf-0.0.<build>-1-x86_64.pkg.tar.zst`.
  The package is not in a signed repository; pacman installs the local file.
- **macOS (Apple silicon):** unzip `Okilum-PDF-macos-arm64.zip` and move
  Okilum PDF to Applications. The beta is not notarized, so on first launch
  Control-click the app, choose Open, and confirm. If macOS still refuses,
  allow it in System Settings → Privacy & Security.
- **Windows x64:** run `BeFeast.OkilumPdf-okilum-pdf-Setup.exe`. SmartScreen
  warns because the installer is unsigned: choose More info, then Run anyway.

Signed releases (`okilum-pdf-vMAJOR.MINOR.PATCH`, `release.json`) are a
separate channel; see [PDF packaging](pdf-app-packaging.md#release).

## Fixture matrix

Fixtures are generated at test time; no PDF binaries are added to git. The
generators live in `okilum_pdf::fixture` behind the `fixture-matrix` feature,
which this crate's own tests always have. `hayro` and `jpeg-encoder` are
test-only. `lopdf` also supports owner authentication and verifies the
unlocked output in production.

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
PDFium bump that changes the behaviour fails there first. The crate now pins
pdfium-render 0.9.8 (#3381).

### Opening documents (#3381)

`Engine::load_document` is the only loader. It passes a zeroized, NUL-terminated
password buffer to `FPDF_LoadMemDocument64` and hands the resulting handle to
`Pdfium::load_pdf_from_handle()`. The high-level document then owns the handle
and closes it on drop. `load_pdf_from_byte_vec` must not be given a password: it
copies it into a `CString` that is not zeroized.

pdfium-render 0.9.8 calls `FPDF_InitLibrary` in `Pdfium::new` only with its
`thread_safe` feature. Okilum leaves that feature off, so the engine calls
`FPDF_InitLibrary` itself.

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

Side finding: pdfium-render 0.9.8 `PdfPageLinks::get(i)` passes `i` as the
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
private), so `security.rs` mirrors the pinned binding constant. The deprecated value 3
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

In Okilum PDF, **Extract Images** creates `<opened name> (images)` beside
the PDF path used to open the document. When that path is a symbolic link,
images go beside the link and use the link's name. The output preview checks
for available names in the background. The final rename reserves the name
without replacing an existing file or directory and tries the next suffix
when another writer claims the previewed name. If the filesystem cannot
perform an exclusive directory rename, copy the PDF to a local folder and
extract there.

An extraction stages files in its own `.okilum-images-*` directory in the
same parent. Cancelled and failed extractions clean up their own staging.
A forced process kill or power loss can leave staging behind. Before cleaning
up, close every Okilum PDF instance that can access the folder, including other
machines using a shared folder. Inspect the individual hidden directory and
delete it only if you recognize it as staging from the interrupted run. A
completed `<name> (images)` folder is the published result. Run extraction
again if you need the complete set. The app leaves existing hidden directories
alone because a name, age, or local PID cannot establish who owns a directory
or whether a job on another machine is still using it.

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

`okilum_pdf::pages` provides merge, extract, split, reorder, rotate and
delete. Each takes source bytes and returns an in-memory `PageOpOutput`.
Page indices are zero-based. Every operation imports its selected pages into a
fresh PDF. PDFium copies page content and resolves inherited `/Resources`,
`/MediaBox`, `/CropBox` and `/Rotate` before the imported pages are put in
output order. Rotation adds the requested turn to the selected pages.

The new catalog omits source bookmarks, named destinations, AcroForm, embedded
files, signatures and XMP metadata. Imported form widgets can retain their
appearance. The report (`dropped`) flags omitted outlines, forms,
attachments, tagging (structure tree), page labels, document information
(title, author, subject, keywords) and XMP metadata (`xmp_metadata`; it
describes the source document), and flags signatures that PDFium
enumerates. Its signature enumeration does not cover every form hierarchy
or catalog usage right.

**Catalog writer (#3411).** PDFium cannot write catalog entries into the new
document, so after its save `okilum_pdf::catalog` reads the output with
lopdf and appends one incremental update (PDFium's bytes stay unchanged).
It runs only when a source has layers, one of the copied catalog entries
or a link to relink. In-place Replace (#3420) can reuse it.

- **Layers.** Optional content (layers) is the one catalog entry whose loss
  changes what a page shows: without `/OCProperties` every layer is drawn,
  and content can also be hidden with every group ON, by a membership
  dictionary (`/OCMD` with `/P /AllOff`, or `/VE [/Not …]`). The writer
  copies the source's `/OCProperties` (groups, `/D`, `/Configs`, `/AS`).
  Each imported page is walked next to its source page; every visited pair of
  objects must agree on kind, keys, `/Type` and stream bytes. This
  maps every source group to the object PDFium imported for it. PDFium
  copies a shared group once per 32-page import call, so the copies are
  merged into one object. Every page `/Properties` is rebuilt from its
  source page, because PDFium's import does not remap keys such as `/First`
  there. Membership dictionaries are copied with their groups remapped.
  Finally no output page may reach a group outside the copied set. A merge
  of several layered sources gets one default configuration: `/BaseState
  /ON`, each source's effective OFF groups, and `/Order`, `/RBGroups`,
  `/Locked`, `/AS` and alternate `/Configs` side by side. A merge requires
  the same effective `/Intent` in each layered source (default `/View`).
  If a step fails (lopdf cannot read the source, a page does not match, or
  an annotation uses a group the walk did not pair), the source is refused with
  `PageOpError::OptionalContent`, as before. The check for layers still
  reads PDFium's non-incremental save of the source, so packed
  `/OCProperties` is found too, and a source whose catalog lopdf cannot
  confirm is refused. The publish check renders every page against its
  source page, so a layer that turns visible fails it.
- **Other catalog entries.** `/Lang`, `/ViewerPreferences` and
  `/OutputIntents` (with their ICC profiles) are copied when the output has
  one source, or when every merged source has an equal value. Otherwise
  `dropped.lang`, `viewer_preferences` or `output_intents` is set.

An internal link whose target page is in the output is kept. Within one
32-page import call, link targets are imported first, so PDFium can remap
them. A link PDFium could not remap (a target in another import call, or a
link cycle) is tagged on the PDFium side, and the catalog writer writes the
source destination's view (`/XYZ`, `/Fit`, …) with the output page, for
explicit, action and named destinations. `dropped.unmapped_links` counts
links whose target is retained but which could not be repaired. Links to omitted pages or to nowhere are
removed and counted in `dropped.internal_links`. Annotations are matched to
their source annotations by index (the import copies `/Annots` in order).
A link with no action and no destination stays as it is when the annotations
match. Without a match, `dropped.inert_links` counts every inert link on the
source page, including any dropped during import. External URI links are retained.

- **Encrypted inputs.** Page operations refuse encrypted sources, including
  owner-password-only files that open without a password. Save an unlocked
  copy first (S4).
- **Selection errors.** Duplicate pages, out-of-range indices, empty
  selections, incomplete reorders and deleting every page return errors.
- **Progress and cancellation.** `OpControl` checks cancellation between
  jobs of up to 32 imported pages and after serialization. Progress is
  reported on the calling thread. A cancelled operation returns no output.
- **Verified new-file publication.** `PageOpOutput::write(path, filename)`
  uses S2's create-only path. Occupied names get collision suffixes and
  inputs are untouched. The staged file is reopened and checked for page
  count and for each page's source text, expected rotation and rendered ink
  (within 2%). Source ink comes from a separate PDFium document so rendering
  cannot modify the pages used for import. In-place Replace is the opt-in
  S3b path below.

The page operation tests include independent-reader checks for ordering and
rotation, and negative controls for altered text, rotation and ink. Review
regressions cover inherited resources and boxes, including colored content
exposed by expanding a CropBox, bookmarks and links to omitted pages, and
create-only publication even when the requested filename matches an input.
The write API has a compile-fail test for passing a replacement target.

### Pages in the standalone app (S8b, #3505)

Merge uses the open PDFs in sidebar order and saves beside the first one.
The other modes use the active PDF. Extract and Delete accept lists such as
`1-2, 4`. Split writes one PDF per comma-separated range or page. Rotate
adds a clockwise turn of 90°, 180° or 270° and uses the selected thumbnail
when the range is blank. Reorder takes every page number once in the desired
order, for example `3, 1, 2`.

Each verified output has an **Open output** button and lists any metadata
or links that were dropped. Cancellation stops page processing or prevents
the next file from being saved. If Split has already saved some files, the
result keeps those files openable and reports how many were saved.

### Create in the standalone app (S8d, #3507)

Use **Create** to arrange JPEG, PNG, WebP, and blank A4 or Letter pages.
Image paths passed on the command line prefill the queue. Each image uses
the selected fit (original size, A4, or Letter) with an 18-point margin.

The job saves `Images.pdf` beside the first queued image, or beside the
active PDF for blank-only jobs. With neither source, choose a folder in
the tool panel. The verified writer uses a numeric suffix on collision,
and **Open output** opens the saved copy in the viewer.

## In-place Replace for page operations (S3b, #3410)

`okilum_pdf::replace` writes delete, reorder and rotate results over their
source. Replace is refused by default and only allowed for a source the
rewrite cannot damage, and only for the exact file and revision that was read.
Merge and split have no in-place form.

- **Binding.** `BoundSource::read(path)` reads through the pinned folder
  without following links. It records the bytes, the file identity from the
  read handle (Unix device and inode; Windows volume serial and the full
  128-bit `FileIdInfo`) and the identities of the folder chain.
  `prepare_replace(&source, &PageEdit, &mut OpControl)` runs the operation
  on those bytes. `ReplacePlan::replace` writes only to that path. A newer
  revision, a different file renamed onto the path (identical bytes
  included) or a swapped folder returns `OutputError::RevisionConflict`
  before staging. The handle S2 prepares through is compared with the
  bound identity as well: Unix `prepare_replace` gets the bound device and
  inode, and Windows checks `preimage_identity()` and discards the staging
  file on a mismatch.
- **Refusal before staging (`ReplaceRefusal`).**
  - Signatures: `signatures::scan_signatures` returns anything but `Clean`.
    This is the shared detector, for #3413 too. lopdf reads the file,
    unpacking object streams and decoding `#xx` name escapes. The scan
    walks AcroForm fields recursively through `/Kids` (with inherited
    `/FT`), page signature widgets missing from the tree, signature values
    anywhere in the file (`/Type /Sig`, `/DocTimeStamp`, `/ByteRange`),
    catalog `/Perms` (`/DocMDP`, `/UR3`, `/UR`) and `/SigFlags`. An
    unreadable or encrypted file is `Uncertain`.
  - Catalog data: unsupported entries, including forms, open actions, tags,
    page labels, name trees other than destinations and embedded files, and
    viewer print ranges. Replace keeps layers, XMP, embedded files, outlines,
    named destinations, `/Lang`, `/ViewerPreferences`, `/OutputIntents` and
    `/Version` when they can be copied safely.
  - Navigation follows surviving pages. Deleting a target removes its named
    destinations and leaves its bookmark title and children in the outline
    with no local action. Unsupported destination structures refuse Replace.
  - Document information: any key other than producer, creator and dates.
  - Structure: anything the page operation reports in `Dropped`.
  - Lost links: Replace refuses if the catalog writer cannot repair a link
    to a surviving page, including across import chunks or in a cycle.
    lopdf independently compares surviving links' rectangles and resolved
    destinations or actions before staging. A link to a removed page is
    removed and counted in `Dropped::internal_links`.
- **Verification before publish.** The staged file goes through the S3 page
  check (text, `/Rotate`, ink). lopdf, as the independent reader, then reads
  each page's effective inherited MediaBox, CropBox, `/Rotate` and
  Resources, and they must match the source page (after the requested turn).
  Each page is also rendered over its whole MediaBox (CropBox widened on a
  render-only copy) and compared with its source page in 4×4 cells. This
  catches a Form XObject that turns blank, changes color with the same ink
  count, or changes only outside the CropBox.
- **Publication.** S2 atomic exchange with a retained `.okilum-save-*`
  backup. A refusal, a failed check or a cancel (checked between chunks and
  again inside the staged-file check) leaves the original byte-identical,
  with no replacement, staging file or backup.

Replace continues to refuse PDF forms. Independent validation of signed PDF
controls that carry forms belongs with the form-preserving replacement work
(#3413).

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

## AcroForm inspection, filling and flattening (S5, #3375, #3413)

Slice S5 adds `okilum_pdf::forms` (`list_form_fields`, `fill_form`,
`flatten_form`, `fill_form_to_file`, `flatten_form_to_file`, `FormField`,
`FormFieldKind`, `FormValue`, `FormFillOptions`, `FormError`,
`UnsupportedFormFeature`, `FormWriteError`) and the shared signature detector
`okilum_pdf::has_signatures`:

- **Shared signature detection:** `okilum_pdf::has_signatures(bytes, password)`
  combines `FPDF_GetSignatureCount` with a structural `lopdf` scan for
  `/Type /Sig`, `/Type /DocTimeStamp`, `/ByteRange`+`/Contents` dictionaries,
  and catalog `/Perms` entries. S3 (`Dropped::signatures`), S3b, S5, and S8
  share this signal.
- **Signed PDFs in S5:** filling a signed PDF without flattening saves
  incrementally (`FPDF_INCREMENTAL`), preserving the original signed bytes as a
  prefix. Flattening a signed PDF returns `FormError::SignedDocument` unless
  `FormFillOptions::allow_invalidate_signatures` is explicitly enabled; the
  signed source file is always left untouched.
- **Zeroized open, XFA, and security-handler rejection:** documents open on the
  single PDFium engine thread via `Engine::load_raw_document`
  (`FPDF_LoadMemDocument64`). `FPDF_GetFormType` rejects full and foreground
  XFA forms with `FormError::Unsupported(UnsupportedFormFeature::Xfa)` before
  any edit or disk write, and unsupported security handlers
  (`OpenError::Unsupported`) map to
  `FormError::Unsupported(UnsupportedFormFeature::SecurityHandler)` instead of
  `FormError::Engine`.
- **Listing fields & `/Opt` contract:** walks widget annotations across all
  pages inside a PDFium form-fill environment, grouping multi-widget radio
  groups under their qualified name and reporting kind, value, options,
  read-only, multiline, multi-select and page indices. For `Combo` and `List`
  fields, `FormField::options` and `FormValue` always use **display labels**
  (`FPDFAnnot_GetOptionLabel`); when `/Opt` defines `[export_value display_label]`
  pairs, PDFium writes the export value to `/V` while `list_form_fields`
  reports the display label. For radio widgets without `/AP` (e.g.
  `/NeedAppearances true`), falls back to `/AS` so the active state is still
  reported.
- **Empty fill requests:** calling `fill_form` or `fill_form_to_file` with an
  empty value map and `flatten: false` returns `FormError::EmptyFillRequest`
  without publishing an unchanged copy.
- **Filling with appearance regeneration and in-memory readback:** drives
  PDFium's interactive form APIs (`FORM_SetFocusedAnnot`,
  `FORM_SelectAllText`, `FORM_ReplaceSelection`, `FORM_SetIndexSelected` for
  combo/list boxes, widget click + Space fallback for checkboxes/radios, and
  `FORM_ForceToKillFocus`) so both `/V` and `/AP /N` are updated and
  independent readers (`lopdf` and `hayro`) observe the new values. Immediately
  after applying values, reads back every modified field in memory and returns
  `FormError::ValueMismatch` (identifying the field) if PDFium truncated or
  altered the value (for example `/MaxLen` or comb fields). Multi-select list
  readback verifies selections as sets, independent of input order. Note that
  PDFium normalizes line breaks in multiline text fields to `\r\n`.
- **Flattening with metadata cleanup:** closes the form-fill environment, runs
  `FPDFPage_Flatten(page, FLAT_PRINT)` on every page, and strips stale
  `/AcroForm` (`/Fields` and `/NeedAppearances`) via `lopdf` (re-encrypting
  with the original `EncryptionState` when the source was encrypted), removing
  widget annotations and form metadata while preserving rendered field
  appearances in static page content.
- **Safe create-only output:** `fill_form_to_file` and `flatten_form_to_file`
  run all validation and PDFium operations in memory first (writing nothing on
  error) and publish exclusively through `output::write_output` with
  create-only `OutputTarget::NextTo` and a post-write readback check verifying
  filled field values (or zero remaining fields after flatten).

## Save an unlocked copy (S4, #3374)

`security::remove_security` returns the PDFium copy in memory.
`security::save_unlocked_copy` publishes it through the safe output writer as
`<stem> (unlocked).pdf`, with a numeric suffix on collision. The writer
reopens the staged copy without a password, checks its page count and
compares each page's rendered ink count with the authenticated original.
lopdf checks the staged trailer for encryption.

If the encrypted PDF opens with an empty user password, lopdf also checks
the supplied owner credential before PDFium saves anything. An absent or
rejected credential produces no output.

## Reader PDF actions (S10, #3380)

The reader header's PDF tools menu and the page context menu expose image
extraction, unlocking, rotation and page extraction. Copy image uses the
right-click position on the page. Encrypted PDFs must first be saved as an
unlocked copy before rotating, extracting pages or merging. The Tree's merge
dialog lists the files in page order and identifies where it will save the copy.

Reader exports use the vault's writer admission and the S2 verified writer.
PDF copies stay next to the source, with a numbered suffix on collision.
Image extraction creates a new sibling folder and reports skipped images.
The PDFium engine runs waiting viewer renders before queued tool work at
request boundaries.
