# Okilum PDF packaging

The [hosted packaging workflow](../.github/workflows/okilum-pdf.yml) builds
an AppImage and Arch package for x86-64, an arm64 macOS bundle
(`com.befeast.okilum.pdf`), and an x64 Windows Velopack package
(`BeFeast.OkilumPdf`, channel `okilum-pdf`). Every target uses the workspace's
pinned PDFium and notices. The Linux packages use
`usr/lib/okilum-pdf/libpdfium.so`, macOS uses
`Contents/Frameworks/libpdfium.dylib`, and Windows installs `pdfium.dll` beside
the executable.

`agent-checks-fast/**` pushes that change PDF packaging run the unsigned
packaging matrix. The same workflow is available for a manual unsigned run.
On a Linux rig, run `scripts/verify pdf-tool-package --binary /path/to/extracted/usr/bin/okilum-pdf`
with the original package layout intact. The fixture must render in the PDF
window. Removing the package-local PDFium in an isolated copy must make the
fixture fail to render.

## Release

Use a protected `okilum-pdf-vMAJOR.MINOR.PATCH` tag on an approved commit
reachable from Forgejo `main`. Protect the matching tag namespace on Forgejo
and GitHub. Configure the GitHub `okilum-pdf-release` environment to allow only
those protected tags and supply the existing Developer ID and Notary credentials
by reference. The [Forgejo release workflow](../.forgejo/workflows/okilum-pdf-release.yml)
mirrors the tag, receives the native hosted artifacts by exact source and
digest, signs and verifies Windows on the signer runner, then publishes. The
macOS signing job signs PDFium before the outer bundle and checks the notarized
bundle with Gatekeeper. Configure the Forgejo publisher with the separate
`OKILUM_PDF_SPARKLE_ED_PUBLIC_KEY` variable and
`OKILUM_PDF_SPARKLE_ED_PRIVATE_KEY` secret for the macOS appcast.

Published paths under `https://updates.befeast.com/okilum-pdf/`:

- `release.json` lists current downloads with checksums.
- `releases/okilum-pdf-vMAJOR.MINOR.PATCH/` holds versioned installers.
- `appcast.xml` contains the Sparkle enclosure for the signed macOS ZIP.
- `windows/releases.okilum-pdf.json` is the Velopack feed. Full packages are
  served from the same directory.

The PDF desktop app can be upgraded by installing the newer package. The
packaging slice publishes feeds for clients and has no in-app update UI.

## Unsigned beta

The [Forgejo beta workflow](../.forgejo/workflows/okilum-pdf-beta.yml) runs on
every `main` push that touches the same paths as the hosted packaging matrix.
Its group `okilum-pdf-beta` runs betas one at a time, oldest push first, and
never cancels one. For the pushed commit, which must be on `main`'s first-parent
history:

1. `pdf-release.py dispatch-beta --source <sha>` waits for the GitHub mirror,
   then creates the write-once GitHub ref `okilum-pdf-beta/<sha>`. An existing
   ref is reused and never moved. Its push starts
   [`okilum-pdf-beta.yml`](../.github/workflows/okilum-pdf-beta.yml), which
   runs the packaging matrix through `workflow_call`. This is the same scheme
   as Linux's `forgejo-linux-pr/hourly-<source>`: a GitHub push trigger on
   `main` would build only the tip when the mirror pushes several merges at
   once.
2. `stage-beta --source <sha> --directory D` receives the unsigned packages
   (`okilum-pdf-{appimage,arch,macos-unsigned,windows-unsigned}-<sha>`) of that
   ref's one push run. The run must have passed on its original attempt, and
   every artifact must match its GitHub digest. The caller's run number is the
   beta build.
3. `publish-beta --source <sha> --directory D` runs only for that exact `main`
   push. It writes under `https://updates.befeast.com/okilum-pdf/beta/`:

   - `builds/<build>/` holds the AppImage, Arch package, unsigned macOS ZIP,
     unsigned Windows `Setup.exe`, `SHA256SUMS` and `NOTES.md`. These objects
     are created with `If-None-Match: *`. A run that loses the create, whether it
     is a resumed run or a concurrent one, must find identical bytes.
   - `beta.json` is written last, with `channel: beta`, `signed: false`, version
     `0.0.<build>`, build, source, and each asset's URL, SHA-256 and size. The
     write is conditional on the ETag read before the guard (`If-Match`, or
     `If-None-Match: *` for the first beta). If another publisher moved it first,
     the write gets 412, the guard runs again on the new manifest, and the write
     is retried at most five times.

The build is the hosted run number, the same number the package version
carries. A build lower than the live `beta.json`, or the same build from
another source, is refused; the same build and source is a no-op. The beta
never writes `release.json`, `appcast.xml` or the Velopack feed, and it has no
in-app update feed.

After publishing, the workflow dispatches `releases`. The GitHub rolling Beta
then lists the newest PDF beta in an "Okilum PDF (unsigned beta)" section
(`publish.py pdf_beta_section`). The section is rendered only from a
well-formed unsigned `beta.json` whose URLs all point into its own build
folder. If the manifest is missing or malformed, the section is left out and
the Okilum Beta is not blocked. When the Okilum heads have not changed, only
the release body is updated. Install steps:
[Install the unsigned beta](pdf-tool.md#install-the-unsigned-beta).

A failed producer is not retried automatically: its ref already exists, so the
next PDF change on `main` ships the next beta.
