#!/usr/bin/env bash
# Stage a standalone bundle from a native arm64 build.
set -euo pipefail
output="${1:?output directory required}"
version="${OKILUM_PDF_VERSION:?}"

app="$output/Okilum PDF.app"
install -d "$app/Contents/MacOS" "$app/Contents/Frameworks" "$app/Contents/Resources"
binary="${CARGO_TARGET_DIR:-target}/aarch64-apple-darwin/release/okilum-pdf"
install -m755 "$binary" "$app/Contents/MacOS/okilum-pdf"
iconutil -c icns icons/OkilumPDF.iconset -o "$app/Contents/Resources/OkilumPDF.icns"
notices="$app/Contents/Resources/Licenses"
python3 scripts/third-party-notices.py --stage "$notices"
python3 scripts/pdfium-setup.py mac-arm64 "$app/Contents/Frameworks" "$notices/PDFium"
python3 - "$app" "$version" "$GITHUB_RUN_NUMBER" <<'PY'
from pathlib import Path
import plistlib
import sys

app, version, build = sys.argv[1:]
with (Path(app) / 'Contents/Info.plist').open('wb') as stream:
    plistlib.dump({
        'CFBundleDisplayName': 'Okilum PDF',
        'CFBundleName': 'Okilum PDF',
        'CFBundleExecutable': 'okilum-pdf',
        'CFBundleIconFile': 'OkilumPDF.icns',
        'CFBundleIdentifier': 'com.befeast.okilum.pdf',
        'CFBundlePackageType': 'APPL',
        'CFBundleShortVersionString': version,
        'CFBundleVersion': build,
        'LSMinimumSystemVersion': '11.0',
        'NSHighResolutionCapable': True,
    }, stream)
PY
plutil -lint "$app/Contents/Info.plist"
[[ $(lipo -archs "$app/Contents/MacOS/okilum-pdf") == arm64 ]]
pdfium="$app/Contents/Frameworks/libpdfium.dylib"
[[ $(lipo -archs "$pdfium") == arm64 ]]
"$app/Contents/MacOS/okilum-pdf" --help
python3 -c 'import ctypes, sys; ctypes.CDLL(sys.argv[1]).FPDF_InitLibrary' "$pdfium"

archive="$output/Okilum-PDF-macos-arm64.zip"
ditto -c -k --sequesterRsrc --keepParent "$app" "$archive"
