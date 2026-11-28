#!/bin/sh
# okilum-launcher v1
# Prefer the per-user install (updatable without admin rights), then the system one.
app="$HOME/Applications/Okilum.app"
[ -x "$app/Contents/MacOS/okilum" ] || app=/Applications/Okilum.app
if [ "$#" -eq 1 ] && [ "$1" = "--version" ]; then
    version=$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$app/Contents/Info.plist") || exit
    printf 'okilum %s\n' "$version"
    exit
fi
exec "$app/Contents/MacOS/okilum" "$@"
