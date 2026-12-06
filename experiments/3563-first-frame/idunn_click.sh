#!/usr/bin/env bash
# #3563 click→document_first_paint on idunn (machine-lease, workspace 9).
set -euo pipefail
W=$HOME/work/okilum-3563-click
export XDG_RUNTIME_DIR=/run/user/$(id -u)
export HYPRLAND_INSTANCE_SIGNATURE=$(ls "$XDG_RUNTIME_DIR/hypr" | head -1)
stamp=$(date +%Y%m%d-%H%M%S)
out="$W/evidence/$stamp"
mkdir -p "$out"
cd "$W/repo"
AB_ROUNDS="${AB_ROUNDS:-7}" AB_MODES=read AB_FIXTURE="${AB_FIXTURE:-tiny}" \
  nice -n 19 ionice -c3 python3 experiments/3563-first-frame/click_paint.py --launcher hypr \
  "$@" "$out" | tee "$W/click-result-$stamp.txt"