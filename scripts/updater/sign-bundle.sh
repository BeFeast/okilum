#!/bin/bash
# Sourced by build-macos-ci.sh. Signs $APP inside-out with the Developer ID,
# notarizes and staples it, then sets $ARCHIVE to the distributable ZIP in $OUTPUT.
source "${OKILUM_DELIVERY_TOOLS:-$PWD}/scripts/updater/stapler.sh"
SIGNING_KEYCHAIN_ARGS=()
NOTARY_KEYCHAIN_ARGS=()
IDENTITY_KEYCHAIN_ARGS=()
if [[ -n ${OKILUM_SIGNING_KEYCHAIN:-} ]]; then
    SIGNING_KEYCHAIN_ARGS=(--keychain "$OKILUM_SIGNING_KEYCHAIN")
    NOTARY_KEYCHAIN_ARGS=(--keychain "$OKILUM_SIGNING_KEYCHAIN")
    IDENTITY_KEYCHAIN_ARGS=("$OKILUM_SIGNING_KEYCHAIN")
fi
FRAMEWORK="$APP/Contents/Frameworks/Sparkle.framework"
security find-identity -v -p codesigning ${IDENTITY_KEYCHAIN_ARGS[@]+"${IDENTITY_KEYCHAIN_ARGS[@]}"} | grep -F "$OKILUM_SIGNING_IDENTITY" >/dev/null
for COMPONENT in \
    "$FRAMEWORK/Versions/B/XPCServices/Downloader.xpc" \
    "$FRAMEWORK/Versions/B/XPCServices/Installer.xpc" \
    "$FRAMEWORK/Versions/B/Updater.app" \
    "$FRAMEWORK/Versions/B/Autoupdate" \
    "$FRAMEWORK"; do
    codesign ${SIGNING_KEYCHAIN_ARGS[@]+"${SIGNING_KEYCHAIN_ARGS[@]}"} --force --preserve-metadata=identifier,entitlements --options runtime --timestamp --sign "$OKILUM_SIGNING_IDENTITY" "$COMPONENT"
done
[[ $(lipo -archs "$APP/Contents/MacOS/okilum") == arm64 ]]
# The sync helper first (inside-out), with the explicit identifier its policy requires;
# the app's own policy then trusts exactly this team and identifier.
[[ $(lipo -archs "$APP/$SUPERVISOR_RELATIVE") == arm64 ]]
supervisor_sign "$APP" "$OKILUM_SIGNING_IDENTITY" "$BUNDLE_ID" --timestamp
codesign -dv --verbose=4 "$APP/$SUPERVISOR_RELATIVE" 2>&1 | grep -Fx "TeamIdentifier=$TEAM_ID" >/dev/null
DRAFT_AGENT="$APP/Contents/MacOS/okilum-draft-shortcut"
if [[ -f $DRAFT_AGENT ]]; then
    [[ $(lipo -archs "$DRAFT_AGENT") == arm64 ]]
    draft_shortcut_sign "$DRAFT_AGENT" "$OKILUM_SIGNING_IDENTITY" "$BUNDLE_ID"         ${SIGNING_KEYCHAIN_ARGS[@]+"${SIGNING_KEYCHAIN_ARGS[@]}"} --timestamp
    codesign -dv --verbose=4 "$DRAFT_AGENT" 2>&1 | grep -Fx "TeamIdentifier=$TEAM_ID" >/dev/null
fi
codesign ${SIGNING_KEYCHAIN_ARGS[@]+"${SIGNING_KEYCHAIN_ARGS[@]}"} --force --options runtime --timestamp --sign "$OKILUM_SIGNING_IDENTITY" "$APP"
codesign --verify --deep --strict --verbose=2 "$APP"
ditto -c -k --sequesterRsrc --keepParent "$APP" "$OUTPUT/notarization-app.zip"
xcrun notarytool submit "$OUTPUT/notarization-app.zip" --keychain-profile "$OKILUM_NOTARY_PROFILE" ${NOTARY_KEYCHAIN_ARGS[@]+"${NOTARY_KEYCHAIN_ARGS[@]}"} --wait --output-format json | tee "$OUTPUT/notarization.json"
python3 -c 'import json,sys; s=json.load(open(sys.argv[1]))["status"]; sys.exit(s!="Accepted" and f"Notarization: {s}")' "$OUTPUT/notarization.json"
okilum_stapler staple "$APP"
okilum_stapler validate "$APP"
# Only this archive, made after stapling, is distributable. The name is what
# builds 4791/4792 require in an update URL.
ARCHIVE="$OUTPUT/okilum-macos-arm64-${SOURCE_SHA}-notarized.zip"
ditto -c -k --sequesterRsrc --keepParent "$APP" "$ARCHIVE"
# Check the archive the way a downloaded copy is checked: quarantined, by Gatekeeper.
mkdir "$OUTPUT/fresh-download"
ditto -x -k "$ARCHIVE" "$OUTPUT/fresh-download"
xattr -w com.apple.quarantine "0083;$(printf '%x' "$(date +%s)");OkilumRelease;$(uuidgen)" "$OUTPUT/fresh-download/Okilum.app"
spctl --assess --type execute --verbose=2 "$OUTPUT/fresh-download/Okilum.app"
