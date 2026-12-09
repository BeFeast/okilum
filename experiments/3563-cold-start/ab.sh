#!/usr/bin/env bash
# #3563 cold-start A/B on a Hyprland desktop: windows open on workspace 9
# without focus. On Oleg's machines run it under machine-lease (--need gui).
#
#   ab.sh BASE_BINARY CHANGE_BINARY [OUT_DIR]
#
# Interleaves base/change, cold (fresh Mesa cache and profile) then warm
# (shared Mesa cache per binary, warm-up marker carried between rounds), 7
# rounds each with round 0 dropped, Read mode, pinned tiny.md. Prints the
# click_paint.py summary and per-round startup phases.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../.." && pwd)
out=${3:-$HOME/work/qa-evidence/3563-cold-start/$(date +%Y%m%d-%H%M%S)}
mkdir -p "$out"
export XDG_RUNTIME_DIR=${XDG_RUNTIME_DIR:-/run/user/$(id -u)}
export HYPRLAND_INSTANCE_SIGNATURE=${HYPRLAND_INSTANCE_SIGNATURE:-$(ls "$XDG_RUNTIME_DIR/hypr" | head -1)}
cd "$repo"
AB_ROUNDS="${AB_ROUNDS:-7}" AB_MODES=read AB_FIXTURE=tiny \
  python3 "$here/click_paint.py" --launcher hypr base "$1" change "$2" "$out"
python3 "$here/phases_sum.py" "$out"
