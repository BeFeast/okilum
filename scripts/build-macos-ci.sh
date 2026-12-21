#!/bin/bash
# Build Okilum.app on the macOS runner, then sign, notarize, staple and zip it,
# and pack the same app into a signed, notarized first-install DMG (#993).
# Usage: build-macos-ci.sh OUTPUT_DIR. Runs from the repository root.
#   OKILUM_BUILD_VERSION   monotonic CFBundleVersion (CI: 5000 + run number)
#   OKILUM_SIGNING_IDENTITY, OKILUM_NOTARY_PROFILE   existing runner keychain items
#   SPARKLE_PUBLIC_ED_KEY   SUPublicEDKey value
set -Eeuo pipefail
OUTPUT="${1:?output directory required}"
# Per-phase wall-clock timing (observability only; no effect on the artifact).
OKILUM_PHASE_NAME=setup
OKILUM_PHASE_START=$SECONDS
OKILUM_PHASE_LOG=()
okilum_phase() {
    local elapsed=$((SECONDS - OKILUM_PHASE_START))
    OKILUM_PHASE_LOG+=("$OKILUM_PHASE_NAME $elapsed")
    echo "okilum-phase: $OKILUM_PHASE_NAME took ${elapsed}s"
    OKILUM_PHASE_NAME="$1"
    OKILUM_PHASE_START=$SECONDS
}
okilum_phase_summary() {
    local entry lines=$'| phase | seconds |\n|---|---|'
    for entry in "${OKILUM_PHASE_LOG[@]}"; do
        echo "okilum-phase-summary: $entry"
        lines+=$'\n'"| ${entry% *} | ${entry##* } |"
    done
    if [[ -n ${GITHUB_STEP_SUMMARY:-} ]]; then
        printf '### macOS shipping phases\n\n%s\n' "$lines" >>"$GITHUB_STEP_SUMMARY" || true
    fi
}
: "${OKILUM_BUILD_VERSION:?}" "${OKILUM_SIGNING_IDENTITY:?}" "${OKILUM_NOTARY_PROFILE:?}" "${SPARKLE_PUBLIC_ED_KEY:?}"
[[ $OKILUM_BUILD_VERSION =~ ^[1-9][0-9]*$ ]]
DISPLAY_VERSION="0.1.$OKILUM_BUILD_VERSION"
SOURCE_SHA="$(git rev-parse HEAD)"
export OKILUM_RELEASE_VERSION="$DISPLAY_VERSION" OKILUM_SOURCE_COMMIT="$SOURCE_SHA"
SOURCE_TREE="$(git rev-parse 'HEAD^{tree}')"
test "$(uname -s)" = Darwin
test "$(uname -m)" = arm64
mkdir -p "$OUTPUT"
OUTPUT="$(cd "$OUTPUT" && pwd)"
if [ -f "$HOME/.cargo/env" ]; then . "$HOME/.cargo/env"; fi
export CC=/usr/bin/clang CXX=/usr/bin/clang++
SDKROOT="$(xcrun --sdk macosx --show-sdk-path)"
export SDKROOT
rustc --version
rustup target add aarch64-apple-darwin
bash scripts/vendor-setup.sh
bash scripts/vendor-setup.sh --verify
# Build cache lives outside the checkout.
export CARGO_TARGET_DIR="$HOME/.cache/okilum-macos/reader-arm64"
export CARGO_INCREMENTAL=0
# Shrink the shipped Mach-O binary (#3332) without altering Linux/Windows
# [profile.release]: emit line-table DWARF into a standalone .dSYM via dsymutil,
# then strip symbols from the executables before staging and code signing.
export CARGO_PROFILE_RELEASE_DEBUG="line-tables-only"
export CARGO_PROFILE_RELEASE_SPLIT_DEBUGINFO="packed"
export CARGO_PROFILE_RELEASE_STRIP="symbols"
source scripts/ci/release-cache.sh
SPARKLE_ARCHIVE="$OUTPUT/Sparkle-2.10.0.tar.xz"
python3 scripts/updater/sparkle.py fetch "$SPARKLE_ARCHIVE"
python3 scripts/updater/sparkle.py prepare --archive "$SPARKLE_ARCHIVE" --destination vendor/sparkle
mkdir -p "$OUTPUT/sparkle-bin"
tar -xJf "$SPARKLE_ARCHIVE" -C "$OUTPUT/sparkle-bin" --include='*bin/sign_update'
# The sync helper (#1013): its signature policy is compiled in from the build configuration.
source "${OKILUM_DELIVERY_TOOLS:-$PWD}/scripts/ci/supervisor-bundle.sh"
BUNDLE_ID="${OKILUM_BUNDLE_ID:-com.befeast.okilum}"
TEAM_ID="$(supervisor_team_id "$OKILUM_SIGNING_IDENTITY")"
okilum_phase cargo-app
OKILUM_SIGNING_TEAM_ID="$TEAM_ID" OKILUM_BUNDLE_ID="$BUNDLE_ID" \
    cargo build --release --locked --target aarch64-apple-darwin -p okilum-shell
okilum_phase cargo-supervisor
supervisor_build "$TEAM_ID" "$BUNDLE_ID" aarch64-apple-darwin
okilum_phase cargo-bundle-tools
# Icon rasters and the LaunchAgent plist come from okilum-macos-bundle-tools: only
# normal dependencies already in the app graph. Co-selecting okilum-shell keeps
# Cargo's feature set identical to the app build, so it reuses every compiled
# crate (the former examples pulled dev-dependencies and rebuilt GPUI and
# okilum-core with test-support). The app binary must not change here.
if [[ -f crates/okilum-macos-bundle-tools/Cargo.toml ]]; then
    APP_BINARY="$CARGO_TARGET_DIR/aarch64-apple-darwin/release/okilum"
    APP_BINARY_SHA="$(shasum -a 256 "$APP_BINARY")"
    OKILUM_SIGNING_TEAM_ID="$TEAM_ID" OKILUM_BUNDLE_ID="$BUNDLE_ID" \
        cargo build --release --locked --target aarch64-apple-darwin \
        -p okilum-shell -p okilum-macos-bundle-tools
    [[ $(shasum -a 256 "$APP_BINARY") == "$APP_BINARY_SHA" ]] || {
        echo "building the bundle tools changed the app binary" >&2
        exit 1
    }
    export OKILUM_BUNDLE_TOOLS="$CARGO_TARGET_DIR/aarch64-apple-darwin/release"
fi
okilum_phase stage-bundle-and-plist

APP="$OUTPUT/Okilum.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources" "$APP/Contents/Frameworks"
python3 scripts/third-party-notices.py --stage "$APP/Contents/Resources/Licenses"
ditto vendor/sparkle/Sparkle.framework "$APP/Contents/Frameworks/Sparkle.framework"
python3 scripts/updater/sparkle.py verify "$APP/Contents/Frameworks"
cp "$CARGO_TARGET_DIR/aarch64-apple-darwin/release/okilum" "$APP/Contents/MacOS/okilum"
supervisor_stage "$APP" "$CARGO_TARGET_DIR" aarch64-apple-darwin
# Older pinned product sources predate this optional background agent. The
# staging/signing functions come from the reviewed delivery tools; the
# executable and its plist stay those of the product checkout.
if [[ -f crates/okilum-draft-shortcut/Cargo.toml ]]; then
    source "${OKILUM_DELIVERY_TOOLS:-$PWD}/scripts/ci/draft-shortcut-bundle.sh"
    cargo build --release --locked --target aarch64-apple-darwin -p okilum-draft-shortcut
    draft_shortcut_stage "$APP" "$CARGO_TARGET_DIR/aarch64-apple-darwin/release/okilum-draft-shortcut"
fi
python3 scripts/brand-assets.py verify
okilum_phase icon-rasters
if [[ -n ${OKILUM_BUNDLE_TOOLS:-} ]]; then
    "$OKILUM_BUNDLE_TOOLS/okilum-app-icon-rasters" "$OUTPUT/icon-rasters"
else
    # Product sources from before okilum-macos-bundle-tools. The example binary runs
    # outside the bundle; point it at the source framework.
    env DYLD_FRAMEWORK_PATH="$PWD/vendor/sparkle" cargo run --release --locked --target aarch64-apple-darwin -p okilum-shell --example macos_app_icon -- "$OUTPUT/icon-rasters"
fi
okilum_phase info-plist
python3 scripts/macos-icon.py "$OUTPUT/icon-rasters" "$APP/Contents/Resources/Okilum.icns"
cat >"$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleExecutable</key><string>okilum</string>
<key>CFBundleIconFile</key><string>Okilum.icns</string>
<key>CFBundleIdentifier</key><string>$BUNDLE_ID</string>
<key>CFBundleName</key><string>Okilum</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>NSServices</key>
<array><dict>
  <key>NSMenuItem</key><dict><key>default</key><string>Open in Okilum as Vault</string></dict>
  <key>NSMessage</key><string>openFolderAsVault</string>
  <key>NSPortName</key><string>Okilum</string>
  <key>NSSendTypes</key><array><string>NSFilenamesPboardType</string><string>public.file-url</string></array>
  <key>NSSendFileTypes</key><array><string>public.folder</string></array>
</dict><dict>
  <key>NSMenuItem</key><dict><key>default</key><string>Open in Okilum as Single File</string></dict>
  <key>NSMessage</key><string>openFileAsSingleFile</string>
  <key>NSPortName</key><string>Okilum</string>
  <key>NSSendTypes</key><array><string>NSFilenamesPboardType</string><string>public.file-url</string></array>
  <key>NSSendFileTypes</key><array><string>public.markdown</string><string>net.daringfireball.markdown</string></array>
</dict></array>
<key>CFBundleDocumentTypes</key>
<array><dict>
  <key>CFBundleTypeName</key><string>Vault folder</string>
  <key>CFBundleTypeRole</key><string>Viewer</string>
  <key>LSHandlerRank</key><string>Alternate</string>
  <key>LSItemContentTypes</key><array><string>public.folder</string></array>
</dict><dict>
  <key>CFBundleTypeName</key><string>Markdown document</string>
  <key>CFBundleTypeRole</key><string>Viewer</string>
  <key>LSHandlerRank</key><string>Alternate</string>
  <key>LSItemContentTypes</key><array><string>public.markdown</string><string>net.daringfireball.markdown</string></array>
</dict></array>
<key>CFBundleURLTypes</key>
<array><dict>
  <key>CFBundleURLName</key><string>$BUNDLE_ID.link</string>
  <key>CFBundleURLSchemes</key><array><string>okilum</string></array>
</dict></array>
<key>UTImportedTypeDeclarations</key>
<array><dict>
  <key>UTTypeIdentifier</key><string>public.markdown</string>
  <key>UTTypeDescription</key><string>Markdown document</string>
  <key>UTTypeConformsTo</key><array><string>public.plain-text</string></array>
  <key>UTTypeTagSpecification</key><dict>
    <key>public.filename-extension</key><array><string>md</string></array>
    <key>public.mime-type</key><string>text/markdown</string>
  </dict>
</dict><dict>
  <key>UTTypeIdentifier</key><string>net.daringfireball.markdown</string>
  <key>UTTypeDescription</key><string>Markdown document</string>
  <key>UTTypeConformsTo</key><array><string>public.plain-text</string></array>
  <key>UTTypeTagSpecification</key><dict>
    <key>public.filename-extension</key><array><string>md</string></array>
    <key>public.mime-type</key><string>text/markdown</string>
  </dict>
</dict></array>
<key>CFBundleShortVersionString</key><string>$DISPLAY_VERSION</string>
<key>CFBundleVersion</key><string>$OKILUM_BUILD_VERSION</string>
<key>NSHumanReadableCopyright</key><string>Source $SOURCE_SHA</string>
<key>OkilumSourceCommit</key><string>$SOURCE_SHA</string>
<key>OkilumSourceTree</key><string>$SOURCE_TREE</string>
<key>SUFeedURL</key><string>https://updates.befeast.com/okilum/appcast.xml</string>
<key>SUPublicEDKey</key><string>$SPARKLE_PUBLIC_ED_KEY</string>
<key>SUEnableAutomaticChecks</key><true/>
<!-- #1603: retain checks; every download/install uses the user-driver freshness hook. -->
<key>SUAllowsAutomaticUpdates</key><false/>
<key>SUScheduledCheckInterval</key><integer>1800</integer>
<key>NSHighResolutionCapable</key><true/>
</dict></plist>
PLIST
plutil -lint "$APP/Contents/Info.plist"
[[ $(plutil -extract CFBundleURLTypes.0.CFBundleURLSchemes.0 raw "$APP/Contents/Info.plist") == okilum ]]

okilum_phase package-dsym
# Verify that symbols were stripped into matching standalone .dSYM bundles
# before signing for every Rust binary shipped in Okilum.app (okilum,
# okilum-sync-supervisor, and optional helpers like okilum-draft-shortcut;
# okilum-macos-bundle-tools are build-time generators and not shipped, while
# syncthing is a prebuilt Go binary), and that no .dSYM bundle is inside the
# app bundle (#3332).
RELEASE_TARGET_DIR="$CARGO_TARGET_DIR/aarch64-apple-darwin/release"
if [[ -n $(find "$APP" -name '*.dSYM' -print -quit) ]]; then
    echo "unexpected .dSYM bundle inside $APP" >&2
    exit 1
fi
DSYM_BINARIES=(okilum okilum-sync-supervisor)
for bin_path in "$APP/Contents/MacOS"/*; do
    [[ -f "$bin_path" ]] || continue
    bin_name="$(basename "$bin_path")"
    case "$bin_name" in
        okilum|okilum-sync-supervisor|syncthing) continue ;;
        *) DSYM_BINARIES+=("$bin_name") ;;
    esac
done
DSYM_STAGE="$OUTPUT/dsym"
rm -rf "$DSYM_STAGE"
mkdir -p "$DSYM_STAGE"
APP_UUID=""
for bin_name in "${DSYM_BINARIES[@]}"; do
    bin_path="$APP/Contents/MacOS/$bin_name"
    dsym_path="$RELEASE_TARGET_DIR/$bin_name.dSYM"
    [[ -f "$bin_path" ]] || {
        echo "missing shipped binary before dSYM packaging: $bin_path" >&2
        exit 1
    }
    dwarf_name="${bin_name//-/_}"
    [[ -f "$dsym_path/Contents/Resources/DWARF/$dwarf_name" || -f "$dsym_path/Contents/Resources/DWARF/$bin_name" ]] || {
        echo "missing $bin_name.dSYM after release build: $dsym_path" >&2
        exit 1
    }
    bin_uuid="$(dwarfdump --uuid "$bin_path" | awk '/^UUID:/ { print $2; exit }')"
    dsym_uuid="$(dwarfdump --uuid "$dsym_path" | awk '/^UUID:/ { print $2; exit }')"
    [[ -n $bin_uuid && "$bin_uuid" == "$dsym_uuid" ]] || {
        echo "Mach-O UUID mismatch between $bin_name ($bin_uuid) and $bin_name.dSYM ($dsym_uuid)" >&2
        exit 1
    }
    if [[ "$bin_name" == "okilum" ]]; then
        APP_UUID="$bin_uuid"
    fi
    ditto "$dsym_path" "$DSYM_STAGE/$bin_name.dSYM"
done
DSYM_ARCHIVE="$OUTPUT/okilum-macos-arm64-${SOURCE_SHA}-dsym.zip"
rm -f "$DSYM_ARCHIVE"
ditto -c -k --sequesterRsrc "$DSYM_STAGE" "$DSYM_ARCHIVE"
rm -rf "$DSYM_STAGE"
python3 - "$APP/Contents/MacOS/okilum" "$DSYM_ARCHIVE" "$APP_UUID" <<'PY'
import os, re, subprocess, sys
from pathlib import Path
binary, dsym_zip, uuid = Path(sys.argv[1]), Path(sys.argv[2]), sys.argv[3]
bin_bytes = binary.stat().st_size
dsym_bytes = dsym_zip.stat().st_size
otool = subprocess.check_output(["otool", "-l", str(binary)], text=True)
match = re.search(r"segname __LINKEDIT\b.*?\bfilesize (\d+)", otool, re.S)
linkedit_bytes = int(match.group(1)) if match else -1
print(
    f"okilum-macos-binary: bytes={bin_bytes} ({bin_bytes / 1048576:.1f} MiB) "
    f"linkedit_bytes={linkedit_bytes} ({linkedit_bytes / 1048576:.1f} MiB) "
    f"uuid={uuid} dsym_zip_bytes={dsym_bytes} ({dsym_bytes / 1048576:.1f} MiB)"
)
summary = os.environ.get("GITHUB_STEP_SUMMARY")
if summary:
    with open(summary, "a", encoding="utf-8") as handle:
        handle.write(
            "\n### macOS stripped binary metrics (#3332)\n\n"
            "| metric | value |\n|---|---|\n"
            f"| `okilum` binary | {bin_bytes} bytes ({bin_bytes / 1048576:.1f} MiB) |\n"
            f"| `__LINKEDIT` | {linkedit_bytes} bytes ({linkedit_bytes / 1048576:.1f} MiB) |\n"
            f"| Mach-O UUID | `{uuid}` |\n"
            f"| `.dSYM` archive | {dsym_bytes} bytes ({dsym_bytes / 1048576:.1f} MiB) |\n"
        )
PY

okilum_phase sign-notarize-staple-app
# The delivery runner can rebuild a product commit predating PDF support.
if [[ -f scripts/pdfium-setup.py ]]; then
    pdfium="$APP/Contents/Frameworks/libpdfium.dylib"
    python3 scripts/pdfium-setup.py mac-arm64 "$APP/Contents/Frameworks" "$APP/Contents/Resources/Licenses/PDFium"
    [[ $(lipo -archs "$pdfium") == arm64 ]]
    pdfium_keychain=()
    if [[ -n ${OKILUM_SIGNING_KEYCHAIN:-} ]]; then
        pdfium_keychain=(--keychain "$OKILUM_SIGNING_KEYCHAIN")
    fi
    codesign ${pdfium_keychain[@]+"${pdfium_keychain[@]}"} --force --options runtime --timestamp --sign "$OKILUM_SIGNING_IDENTITY" "$pdfium"
    codesign --verify --strict --verbose=2 "$pdfium"
    codesign -dv --verbose=4 "$pdfium" 2>&1 | grep -Fx "TeamIdentifier=$TEAM_ID" >/dev/null
fi
DRAFT_AGENT="$APP/Contents/MacOS/okilum-draft-shortcut"
if [[ -f $DRAFT_AGENT ]]; then
    [[ $(lipo -archs "$DRAFT_AGENT") == arm64 ]]
    draft_keychain=()
    if [[ -n ${OKILUM_SIGNING_KEYCHAIN:-} ]]; then
        draft_keychain=(--keychain "$OKILUM_SIGNING_KEYCHAIN")
    fi
    draft_shortcut_sign "$DRAFT_AGENT" "$OKILUM_SIGNING_IDENTITY" "$BUNDLE_ID" \
        ${draft_keychain[@]+"${draft_keychain[@]}"} --timestamp
    codesign -dv --verbose=4 "$DRAFT_AGENT" 2>&1 | grep -Fx "TeamIdentifier=$TEAM_ID" >/dev/null
fi
source "${OKILUM_DELIVERY_TOOLS:-$PWD}/scripts/updater/sign-bundle.sh"
okilum_phase dmg-sign-notarize-staple
source "${OKILUM_DELIVERY_TOOLS:-$PWD}/scripts/updater/make-dmg.sh"
okilum_phase release-metadata
cat >"$OUTPUT/release.env" <<EOF
BUILD=$OKILUM_BUILD_VERSION
DISPLAY_VERSION=$DISPLAY_VERSION
SOURCE_SHA=$SOURCE_SHA
SOURCE_TREE=$SOURCE_TREE
ARCHIVE=$ARCHIVE
DMG=$DMG
DSYM_ARCHIVE=$DSYM_ARCHIVE
SIGN_UPDATE=$(find "$OUTPUT/sparkle-bin" -name sign_update -type f | head -1)
EOF
cat "$OUTPUT/release.env"

release_cache_stats
okilum_phase done
okilum_phase_summary
