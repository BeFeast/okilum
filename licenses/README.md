# Third-party license sources

Okilum's own code is MIT, not dual-licensed. Third-party code and assets retain
their licenses. `THIRD_PARTY_NOTICES.md` is the distributable combined notice.
Regenerate it with cargo-about 0.9.2 and `python3 scripts/third-party-notices.py`.
The generator uses all workspace features and platforms, including build-time
components; this is a conservative superset of any individual release.

- KaTeX: MIT. Unicode-only symbols and public supported-functions test examples
  are derived from the pinned upstream source documented in tex/symbols.rs;
  KaTeX.txt retains the license. Okilum uses its own bounded native parser.
- AppImage type2-runtime: MIT with its statically linked dependency notices in
  AppImage-runtime.txt. Source pinned in scripts/appimage/build-runtime.sh; the
  per-user extraction namespace modification is runtime-per-user.diff. The
  source archive and patch remain available for rebuilding/relinking.
- FFmpeg: LGPL 2.1 or later. The Linux Okilum AppImage invokes a separate
  decoder executable. Its notices, corresponding upstream source archive and
  rebuild recipe ship in `usr/share/licenses/ffmpeg/`.
- brain-search 0.1.0: MIT, as declared by the pinned brain-gardener workspace.
  Source: https://git.oklabs.uk/BeFeast/brain-gardener/src/commit/4fc81b62302bf958d450b67469fbb692dc8f74f0/crates/brain-search
- GPUI and gpui-kit: Apache-2.0; pinned by Cargo.lock and scripts/vendor-setup.sh.
  Okilum's changes are recorded in scripts/patches; retain those modification
  records with redistributed sources. No separate NOTICE exists in the pinned
  gpui-kit tree. Apache-2.0.txt is its complete license.
- Excalifont: SIL OFL 1.1. The pinned upstream index.ts contains the original font
  name table and full license. excalifont-provenance.json identifies all subsets;
  their cmap/glyf/hmtx/name tables match the bundled TTF conversions. Source:
  https://github.com/excalidraw/excalidraw/blob/21ffaf4d76bf8554c3ba5561ab8ff41ce89b55fa/packages/excalidraw/fonts/Excalifont/index.ts
- Virgil and Nunito: SIL OFL 1.1, from Excalidraw font subsets. Nunito's complete
  license and copyright: https://github.com/google/fonts/blob/main/ofl/nunito/OFL.txt
- Liberation Sans: bundled TTF is byte-identical to Excalidraw's
  scripts/woff2/assets/LiberationSans-Regular.ttf; no Okilum font modification.
  Copyright and OFL declaration are in its name table, reproduced with full OFL.
- Noto Sans (upright and italic) and Cascadia Code: SIL OFL 1.1; notices and
  conversion provenance are in crates/okilum-shell/assets/brand/fonts and its
  manifest. The italic shares the upright face's notice (same Noto project). The supplied
  Excalifont/Virgil/Nunito/Noto/Cascadia copyright declarations do not designate
  Reserved Font Names; format conversion/merging is documented, not relicensed.
  Font family names and trademarks are not an endorsement by their authors.
- Shell icons: Lucide ISC, plus Feather MIT for inherited icons (including
  arrow-up-right, clock, link and list). Lucide.txt retains both notices.
  Source: https://github.com/lucide-icons/lucide/blob/main/LICENSE
- File and fenced-language glyphs use the existing Lucide bundle (Lucide.txt)
  and original Okilum MIT letterforms and line drawings in
  crates/okilum-shell-kit/src/file_glyph.rs. The drawings contain no brand marks.
- Project icon picker: the complete Lucide set from lucide-static 0.564.0 (ISC,
  with the same Feather MIT portions; Lucide.txt), the release T3 Code ships,
  bundled as crates/okilum-shell/assets/lucide/lucide.tsv.gz by
  scripts/lucide/bundle.py. Source: https://www.npmjs.com/package/lucide-static/v/0.564.0
- PDFium (Chromium 8125): BSD-3-Clause. Each distribution includes the complete
  upstream LICENSE and the individual PDFium, Foxit font and bundled component
  notices from the checksum-pinned binary archive in its PDFium licenses directory.
  Source: https://pdfium.googlesource.com/pdfium/
  Binary build and bundled licenses: https://github.com/bblanchon/pdfium-binaries/releases/tag/chromium%2F8125
- Mermaid diagrams: merman 0.9.2 includes the EPL-2.0 ELK layout implementation
  (merman-elk-layered). Corresponding unmodified sources are available at
  https://crates.io/crates/merman-elk-layered/0.9.2. EPL-2.0 remains applicable to
  that component; Okilum's own code remains MIT.
- Arimo 1.23: Apache-2.0, embedded without modification for Mermaid layout and
  painting. Its license and provenance are in crates/okilum-shell/assets/mermaid/.
- Sparkle 2.10.0: Sparkle.txt includes its bundled third-party notices.
  Source: https://github.com/sparkle-project/Sparkle/blob/2.10.0/LICENSE

cargo-about selects the OR alternatives in about.toml and retains required AND
licenses. MPL-2.0 dependencies remain MPL: corresponding crate sources are
available from crates.io by the versions listed in the generated notice.
System libraries are provided by the operating system/package manager; their
packages retain their own licenses. This does not change their obligations.
