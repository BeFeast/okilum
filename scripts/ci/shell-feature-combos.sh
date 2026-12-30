#!/usr/bin/env bash
# Type-check every okilum-shell feature combination that CI controls, native
# workflows and packaging build (#4145); scripts/verify builds default
# features only. Each line mirrors a real invocation, so a harness that stops
# compiling fails here in minutes rather than in a native control. `cargo check` of the library (normal and
# test cfg) and the integration tests covers both sides of cfg(test).
#
# Usage: scripts/ci/shell-feature-combos.sh [--group tests|bins] [--list | NAME...]
# --group tests: combinations that check test targets (dev-dependency features,
# as the workspace lint); --group bins: the others (as the release check). Each
# combination is in exactly one group.
set -uo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.." || exit 2

# name|packages|features|targets
COMBOS=(
    # ci.yml, linux-rust-tests.sh, *-native.yml reader integration targets.
    "reader-test-support|-p okilum-shell|reader-test-support|--lib --tests"
    # data-view-native.py SHELL, data-view-native.yml app build.
    "data-view|-p okilum-shell|data-view-native-harness|--lib --tests --bin okilum"
    # file-edit-toolbar.py, table-toolbar.py, header-closing.py, data-view-native.py harness().
    "data-view+reader|-p okilum-shell|data-view-native-harness,reader-test-support|--lib --tests"
    # The same controls with --linux-sprint.
    "sprint+data-view+reader|-p okilum-shell|linux-sprint,data-view-native-harness,reader-test-support|--lib --tests"
    # contents-tree.py: shell and viewers libraries unified.
    "contents-tree|-p okilum-shell -p okilum-shell-viewers|okilum-shell/data-view-native-harness,okilum-shell/reader-test-support|--lib --tests"
    # manager-board-fixture.yml, scripts/perf/manager-board.
    "project-ui|-p okilum-shell|project-ui-harness|--bin okilum"
    # kubernetes-native.yml, welcome-native.yml, embeds-native.yml.
    "kubernetes-ui|-p okilum-shell|kubernetes-ui-harness|--bin okilum"
    "welcome-ui|-p okilum-shell|welcome-ui-harness|--bin okilum"
    "embed-native|-p okilum-shell|embed-native-harness|--bin okilum"
    # scripts/arch/PKGBUILD QA build and its reader tests.
    "settings-ui+reader|-p okilum-shell|settings-ui-harness,reader-test-support|--lib --tests --bin okilum"
    # scripts/appimage/build.sh acceptance build.
    "appimage-acceptance|-p okilum-shell|appimage-acceptance-harness|--bin okilum"
    # linux-rust-tests.sh sprint-distribution.
    "linux-sprint|-p okilum-shell|linux-sprint|--lib --tests"
    # Every non-publishing harness at once: catches cross-feature breakage
    # (e.g. project-ui-harness against reader-test-support).
    "all-harnesses|-p okilum-shell|data-view-native-harness,reader-test-support,project-ui-harness,kubernetes-ui-harness,welcome-ui-harness,embed-native-harness,settings-ui-harness,updater-ui-harness|--lib --tests --bin okilum"
)

if [[ ${1:-} == --group ]]; then
    group=${2:-}
    [[ $group == tests || $group == bins ]] || { echo "shell-feature-combos: unknown group: $group" >&2; exit 2; }
    shift 2
    selected=()
    for combo in "${COMBOS[@]}"; do
        kind=bins
        [[ " ${combo##*|} " == *" --tests "* ]] && kind=tests
        [[ $kind == "$group" ]] && selected+=("$combo")
    done
    COMBOS=("${selected[@]}")
fi

if [[ ${1:-} == --list ]]; then
    printf '%s\n' "${COMBOS[@]%%|*}"
    exit 0
fi

failed=()
ran=0
for combo in "${COMBOS[@]}"; do
    IFS='|' read -r name packages features targets <<<"$combo"
    if (($#)); then
        wanted=0
        for arg in "$@"; do [[ $arg == "$name" ]] && wanted=1; done
        ((wanted)) || continue
    fi
    ran=$((ran + 1))
    env=()
    if [[ $features == *linux-sprint* ]]; then
        [[ $(uname -s) == Linux ]] || continue
        env=(OKILUM_SPRINT_BUILD=1 "OKILUM_RELEASE_VERSION=Sprint 0.0.0-feature-check")
    fi
    read -ra package_args <<<"$packages"
    read -ra target_args <<<"$targets"
    cmd=(cargo check --locked "${package_args[@]}" "${target_args[@]}" --features "$features")
    printf '\n== feature combination %s: %s\n' "$name" "${cmd[*]}"
    start=$SECONDS
    if env "${env[@]}" "${cmd[@]}"; then
        printf '== %s ok (%ss)\n' "$name" $((SECONDS - start))
    else
        printf '== %s FAILED (%ss)\n' "$name" $((SECONDS - start))
        failed+=("$name")
    fi
done
if ((ran == 0)); then
    echo "shell-feature-combos: no combination matched: $*" >&2
    exit 2
fi
if ((${#failed[@]})); then
    printf 'shell-feature-combos: failed: %s\n' "${failed[*]}" >&2
    exit 1
fi
echo "shell-feature-combos: $ran combination(s) ok"
