#!/bin/bash
# Package an already cross-compiled Reader. No signing by default.
set -Eeuo pipefail
tools="${1:?vpk tools directory required}"
payload="${2:?application payload required}"
output="${3:?release directory required}"
version="${OKILUM_RELEASE_VERSION:?release version required}"
python=python3
[[ ${OS:-} != Windows_NT ]] || python=python
case "${4:-okilum}" in
okilum)
    pack_id=BeFeast.Okilum
    pack_title=Okilum
    main_exe=okilum.exe
    icon=okilum.ico
    required_entries=(okilum-sync-supervisor.exe)
    # The sync supervisor ships in the app folder (#1013); Enable stages a copy outside
    # `current`. It must be present and a GUI-subsystem x64 program, or a login task would
    # flash a console window.
    helper="$payload/okilum-sync-supervisor.exe"
    [ -f "$helper" ] || { echo "pack.sh: the sync supervisor is missing from the payload" >&2; exit 1; }
    python3 "$(dirname "$0")/pe.py" gui "$helper"
    # Re-signing an existing release can replay a payload from before the CLI shipped.
    if [ -f "$payload/cli/okilum.exe" ] || [ "${OKILUM_WINDOWS_REPLAY_PAYLOAD:-}" != true ]; then
        "$python" "$(dirname "$0")/pe.py" console "$payload/cli/okilum.exe"
        required_entries+=(cli/okilum.exe)
    fi
    cp docs/windows-delivery.md "$payload/README.md"
    channel=$(python3 -c 'import json; print(json.load(open("scripts/windows/channel.json"))["default_channel"])')
    ;;
okilum-pdf)
    pack_id=BeFeast.OkilumPdf
    pack_title='Okilum PDF'
    main_exe=okilum-pdf.exe
    icon=okilum-pdf.ico
    channel=okilum-pdf
    required_entries=(okilum-pdf.exe pdfium.dll THIRD_PARTY_NOTICES.md licenses/PDFium/pdfium.txt)
    "$python" "$(dirname "$0")/pe.py" gui "$payload/$main_exe"
    ;;
*) echo "Unknown Velopack application: $4" >&2; exit 2 ;;
esac
args=()
# Signing (#1104): Velopack calls the template for every PE it packs, then for Setup.exe.
# On Linux it re-signs files that are already signed, so files signed earlier (okilum.exe
# and the sync supervisor, signed before the portable ZIP is built) are excluded by regex.
if [ -n "${OKILUM_WINDOWS_SIGN_TEMPLATE:-}" ]; then
    args+=(--signTemplate "$OKILUM_WINDOWS_SIGN_TEMPLATE")
    if [ -n "${OKILUM_WINDOWS_SIGN_EXCLUDE:-}" ]; then
        args+=(--signExclude "$OKILUM_WINDOWS_SIGN_EXCLUDE")
    fi
fi
if [[ ${OS:-} == Windows_NT && $pack_id == BeFeast.OkilumPdf ]]; then
    vpk=(dotnet "$tools/tools/net8.0/any/vpk.dll")
else
    vpk=("$tools/dotnet/dotnet" "$tools/vpk/tools/net8.0/any/vpk.dll" '[win]')
fi
"${vpk[@]}" pack \
    --packId "$pack_id" --packTitle "$pack_title" --packAuthors BeFeast \
    --packVersion "$version" --packDir "$payload" --mainExe "$main_exe" \
    --runtime win-x64 --channel "$channel" --icon "$payload/$icon" \
    --exclude '.*\.(pdb|zip|sha256)$|metadata\.json' \
    --outputDir "$output" --skip-updates --yes "${args[@]}"
# What Velopack actually packed, not what we meant to give it.
"$python" - "$output" "$version" "$channel" "$pack_id" "${required_entries[@]}" <<'CHECK'
import glob, sys, zipfile
output, version, channel, pack_id, *entries = sys.argv[1:]
found = glob.glob(f"{output}/{pack_id}-{version}-{channel}-full.nupkg")
if len(found) != 1:
    sys.exit(f"pack.sh: expected one full package for {version}, found {found}")
with zipfile.ZipFile(found[0]) as package:
    missing = {f"lib/app/{name}" for name in entries} - set(package.namelist())
if missing:
    sys.exit(f"pack.sh: missing package entries: {sorted(missing)}")
CHECK
