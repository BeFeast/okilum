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
