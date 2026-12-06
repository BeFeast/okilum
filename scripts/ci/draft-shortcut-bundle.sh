#!/bin/bash
# Sourced by scripts/build-macos-ci.sh from the delivery tools
# (OKILUM_DELIVERY_TOOLS), so a hosted rebuild of an older product source signs
# with the reviewed workflow's copy. Run it from the product checkout: the plist
# path below is relative to it, and the executable is that tree's build.
draft_shortcut_stage() {
    local app="$1" executable="$2"
    local name="okilum-draft-shortcut"
    local label="com.befeast.okilum.draft-shortcut"
    local plist="$app/Contents/Library/LaunchAgents/$label.plist"
    mkdir -p "$app/Contents/Library/LaunchAgents" "$app/Contents/MacOS"
    install -m 755 "$executable" "$app/Contents/MacOS/$name"
    install -m 644 "crates/$name/$label.plist" "$plist"
    plutil -lint "$plist"
    [[ $(plutil -extract Label raw "$plist") == "$label" ]]
    [[ $(plutil -extract BundleProgram raw "$plist") == "Contents/MacOS/$name" ]]
}

draft_shortcut_sign() {
    local agent="$1" identity="$2" bundle="$3"
    shift 3
    codesign --force --options runtime --identifier "$bundle.draft-shortcut" "$@" \
        --sign "$identity" "$agent"
    codesign --verify --strict "$agent"
}
