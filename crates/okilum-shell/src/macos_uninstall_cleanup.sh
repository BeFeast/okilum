#!/bin/sh
app=$1; pid=$2; state=$3
if [ $# -ge 3 ]; then shift 3; else set --; fi
while kill -0 "$pid" 2>/dev/null; do sleep 0.5; done
sleep 1
# Editors can publish one last journal on quit. List what was not in the
# purge report, without opening, exporting or deleting any of those files.
notice=; late=; omitted=0; unresolved=
if [ -n "$state" ]; then
    drafts="$state/editor-drafts"
    if [ -d "$drafts" ] && ls -a "$drafts" >/dev/null 2>&1; then
        for journal in "$drafts"/* "$drafts"/.[!.]* "$drafts"/..?*; do
            [ -e "$journal" ] || [ -L "$journal" ] || continue
            case "${journal##*/}" in
                *.[jJ][sS][oO][nN]|.[tT][mM][pP]*) ;;
                *) continue ;;
            esac
            for known do
                [ "$known" = "reported:$journal" ] && continue 2
            done
            # A new symlink's target was not protected by the purge.
            [ -L "$journal" ] && unresolved=1
            if [ $((${#late} + ${#journal})) -lt 4000 ]; then
                late="$late
$journal"
            else
                omitted=$((omitted + 1))
            fi
        done
    elif [ -e "$drafts" ] || [ -L "$drafts" ]; then
        unresolved=1
    fi
    if [ -n "$late" ] || [ "$omitted" -gt 0 ]; then
        resolved=$(cd -P "$drafts" && pwd -P) || unresolved=1
        set -- "$@" "$resolved"
        notice="Recovery journals found after Okilum quit were kept in $drafts:
$late"
        [ "$omitted" -eq 0 ] || notice="$notice
…and $omitted more in the same folder."
    fi
fi
if [ -n "$unresolved" ]; then
    notice="${notice:+$notice

}Automatic cleanup stopped because recovery journal paths could not be verified in $drafts."
fi
if [ -n "$notice" ]; then
    alert_late_drafts() {
        osascript -e 'on run argv' \
            -e 'display alert (item 1 of argv) message (item 2 of argv) as warning' \
            -e 'end run' 'Some unsaved drafts were kept' "$notice" || :
    }
    trap alert_late_drafts EXIT
fi
[ -z "$unresolved" ] || exit 0
# Only a real Okilum bundle names what to clean: no bundle, no guess.
case "$app" in *.app) ;; *) exit 0 ;; esac
id=$(defaults read "$app/Contents/Info" CFBundleIdentifier 2>/dev/null) || exit 0
case "$id" in com.befeast.okilum|com.befeast.okilum.*) ;; *) exit 0 ;; esac
defaults delete "$id" >/dev/null 2>&1
# The quit line written after the purge: only the log, and the folder only if
# nothing else is in it.
if [ -n "$state" ]; then
    rm -f "$state/reader-diagnostic.log" "$state/reader-diagnostic.log.previous"
    # Only an empty drafts folder is removed.
    rmdir "$state/editor-drafts" 2>/dev/null
    rmdir "$state" 2>/dev/null
fi
lib="$HOME/Library"
lower() { printf '%s' "$1" | tr '[:upper:]' '[:lower:]'; }
for target in "$lib/Preferences/$id.plist" "$lib/Saved Application State/$id.savedState" \
    "$lib/HTTPStorages/$id" "$lib/HTTPStorages/$id.binarycookies" "$lib/Caches/$id" "$lib/WebKit/$id"; do
    # The state folder, or a path that still holds kept unsaved drafts (the
    # resolved drafts folder, a linked journal's target; #3307): never remove
    # a folder that contains one. APFS compares names without case.
    held=
    target_key=$(lower "$target")
    parent=$(cd -P "${target%/*}" 2>/dev/null && pwd -P)
    physical_key=$target_key
    [ -z "$parent" ] || physical_key=$(lower "$parent/${target##*/}")
    for kept in "$state" "$@"; do
        [ -e "$kept" ] || continue
        case "$(lower "$kept")/" in
            "$target_key"/*|"$physical_key"/*) held=1; break ;;
        esac
    done
    [ -n "$held" ] && continue
    rm -rf "$target"
done
find "$lib/Logs/DiagnosticReports" -maxdepth 1 -iname 'okilum*' -exec rm -f {} + 2>/dev/null
case "$app" in
    *.app) mkdir -p "$HOME/.Trash" && mv "$app" "$HOME/.Trash/Okilum $(date +%Y-%m-%d\ %H.%M.%S).app" ;;
esac
