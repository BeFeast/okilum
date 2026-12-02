#!/usr/bin/env bash
# Sign the hosted unsigned bundle using the ephemeral Developer ID keychain.
set -euo pipefail
[[ ${GITHUB_REF:-} == refs/tags/okilum-pdf-v* ]]
version="$(python3 scripts/pdf-app/pdf-release.py version --tag "$GITHUB_REF_NAME")"
archive="${1:?unsigned bundle zip required}"
output="${2:?signed output directory required}"
mkdir -p "$output"
source scripts/updater/stapler.sh
ditto -x -k "$archive" "$output"
app="$output/Okilum PDF.app"
pdfium="$app/Contents/Frameworks/libpdfium.dylib"
plist="$app/Contents/Info.plist"
[[ $(/usr/libexec/PlistBuddy -c 'Print CFBundleIdentifier' "$plist") == com.befeast.okilum.pdf ]]
[[ $(/usr/libexec/PlistBuddy -c 'Print CFBundleShortVersionString' "$plist") == "$version" ]]
[[ $(/usr/libexec/PlistBuddy -c 'Print CFBundleVersion' "$plist") == "$GITHUB_RUN_NUMBER" ]]
for component in "$pdfium" "$app"; do
    codesign --keychain "${OKILUM_SIGNING_KEYCHAIN:?}" --force --options runtime --timestamp \
        --sign "${OKILUM_SIGNING_IDENTITY:?}" "$component"
    codesign -dv --verbose=4 "$component" 2>&1 | grep -Fx "TeamIdentifier=${OKILUM_MAC_NOTARY_TEAM:?}" >/dev/null
done
codesign --verify --deep --strict "$app"
ditto -c -k --sequesterRsrc --keepParent "$app" "$output/notarization.zip"
xcrun notarytool submit "$output/notarization.zip" --keychain-profile "${OKILUM_NOTARY_PROFILE:?}" \
    --keychain "$OKILUM_SIGNING_KEYCHAIN" --wait --output-format json > "$output/notarization.json"
python3 -c 'import json, sys; status=json.load(open(sys.argv[1]))["status"]; sys.exit(0 if status == "Accepted" else f"Notarization: {status}")' "$output/notarization.json"
okilum_stapler staple "$app"
okilum_stapler validate "$app"
spctl --assess --type execute --verbose=2 "$app"
ditto -c -k --sequesterRsrc --keepParent "$app" "$output/Okilum-PDF-macos-arm64.zip"
