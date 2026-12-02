#!/usr/bin/env bash
# Shared Linux layout, relative to the app executable and private to Okilum PDF.
set -euo pipefail
root="${1:?package root required}"
notices="$root/usr/share/licenses/okilum-pdf"
python3 scripts/third-party-notices.py --stage "$notices"
python3 scripts/pdfium-setup.py linux-x64 "$root/usr/lib/okilum-pdf" "$notices/PDFium"
