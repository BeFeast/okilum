#!/usr/bin/env bash
# Linux Rust suites shared by full acceptance and hosted worker checks.
set -euo pipefail
# shellcheck source=scripts/ci/test-nofile.sh
source "$(dirname "${BASH_SOURCE[0]}")/test-nofile.sh"
# Retain admission's package feature union in later default-feature filters.
# Switching back to single-package roots otherwise recompiles the same GUI
# and core dependencies inside short operation groups after cold admission.
packages=(-p okilum-write-authority -p okilum-core -p okilum-shell -p okilum-t3)
# Both hosted gates (forgejo-linux.yml #3198, agent-checks.yml `linux-workspace`)
# run the workspace census in its own parallel job and the pool gate runs it on
# its own shard: `all` (default) runs every suite, `checks` all but
# workspace-full, `workspace` only workspace-full. The part is the first
# argument, else OKILUM_LINUX_RUST_PART (pool shards), else `all`.
part=${1:-${OKILUM_LINUX_RUST_PART:-all}}
case "$part" in
    all | checks | workspace) ;;
    *)
        printf 'linux-rust-tests.sh: unknown part %q (all, checks, workspace)\n' "$part" >&2
        exit 2
        ;;
esac
ran=0
# Keep every failure, while allowing independent suites to finish their evidence.
failed=0
suite() {
    local group=$1 limit=$2
    local account=()
    if [[ $part == workspace && $group != workspace-full ]] ||
        [[ $part == checks && $group == workspace-full ]]; then
        return 0
    fi
    shift 2
    ran=$((ran + 1))
    if [[ ${1:-} == cargo && ${2:-} == test ]]; then
        case "$group" in
            appimage|appimage-rollback|appimage-recovery|http-updates|sprint-distribution|portable-reader) ;;
            *) set -- "$1" "$2" "${packages[@]}" "${@:3}" ;;
        esac
    fi
    printf '\nLinux suite: %s\n' "$*"
    case "$group" in
        reader-editor-live-preview|reader-editor-live-preview-hebrew|issue2486|file-editor-network-save-tests|issue1588) account=(--isolated-writer-account) ;;
    esac
    bash scripts/ci/test-group.sh "${account[@]}" "$group" "$limit" "$@" || failed=1
}
suite local-writer 900 bash scripts/ci/local-writer-admission.sh
# #2710: these regression names are outside the original admission filter.
suite linux-writer-identity 120 cargo test --locked -p okilum-write-authority --lib identity_linux_tests:: -- --nocapture
suite attached-replica-identity 120 cargo test --locked -p okilum-sync-controller --lib direct::existing::tests:: -- --nocapture
# #2589: a real app pairing listener, fresh identity and repeated Add computer.
suite first-computer 180 cargo test --locked -p okilum-sync-controller --test first_computer -- --nocapture
suite direct-lan 120 cargo test --locked -p okilum-sync-controller --lib direct::lan::tests:: -- --nocapture
# The shell's Sync Reader tests run from the reader-test-support integration target (#3981).
suite reader-settings-sync 300 cargo test --locked -p okilum-shell -p okilum-shell-sync --lib --test reader --features okilum-shell/reader-test-support reader_settings_sync:: -- --nocapture --test-threads=1
# The Feedback window tests run from the reader-test-support integration target (#3977).
suite feedback-fast-report 120 cargo test --locked -p okilum-shell --features okilum-shell/reader-test-support --test reader reader_feedback::ui_tests::feedback2749_ -- --nocapture --test-threads=1
suite direct-tests 180 cargo test --locked -p okilum-sync-controller --lib direct::tests:: -- --nocapture
suite sync-cli 180 cargo test --locked -p okilum-shell -p okilum-shell-sync --lib --test reader --features okilum-shell/reader-test-support issue2589_ -- --nocapture
# #2049: explicit non-empty UI and compatibility verdicts before the full shell.
suite web-sync 60 node --test web/inbox/tests/retired-sync.test.js web/inbox/tests/sync-pairing.test.js
# #478: the offline drawing editor page's session client (no npm install needed).
suite web-drawing-editor 60 node --test web/excalidraw-editor/test/session.test.mjs web/excalidraw-editor/test/tracker.test.mjs web/excalidraw-editor/test/controller.test.mjs
suite issue2049 120 cargo test --locked -p okilum-shell -p okilum-shell-sync --lib --test reader --features okilum-shell/reader-test-support issue2049_ -- --nocapture
# Process fixtures fork with live descriptors. Isolate their lock lifecycle:
# a sibling test's child can retain another fixture's flock until exec.
# Three groups that together run every test once: one group needed more than its
# 120 s for compilation and all serial fixtures (#4410). The first one compiles.
suite appimage 120 cargo test -p okilum-appimage --all-features --no-fail-fast -- --test-threads=1 --skip recovery::
suite appimage-rollback 120 cargo test -p okilum-appimage --all-features --no-fail-fast recovery::rollback_tests:: -- --test-threads=1
suite appimage-recovery 120 cargo test -p okilum-appimage --all-features --no-fail-fast recovery:: -- --test-threads=1 --skip recovery::rollback_tests::
suite http-updates 180 cargo test --locked -p okilum-http --features updates --no-fail-fast
# #2572: retain a separate non-empty verdict for unified Vaults and log sources.
suite issue2572 120 cargo test --locked -p okilum-shell --features okilum-shell/reader-test-support --test reader issue2572_ -- --nocapture
# #1587: preserve explicit non-empty classifier/tree/badge click evidence. The badge
# click runs from the Reader harness, the tree from okilum-shell-kit (#4178).
suite issue1587 120 cargo test --locked -p okilum-shell -p okilum-shell-text -p okilum-shell-kit --lib --test reader --features okilum-shell/reader-test-support issue1587_ -- --nocapture
# The mounted source hover test runs from the Reader harness (#3241).
suite issue1622 120 cargo test --locked -p okilum-shell --features okilum-shell/reader-test-support --test reader issue1622_ -- --nocapture
# Keep an explicit non-empty Settings dismissal verdict ahead of the full shell (#3981).
suite settings-2487 120 cargo test --locked -p okilum-shell --features okilum-shell/reader-test-support --test reader settings_2487_ -- --nocapture
suite board-order 120 cargo test --locked -p okilum-t3 board::order:: -- --nocapture
# Keep the inline agent-document regression verdict non-empty and independent (#3999).
suite issue1588 120 cargo test --locked -p okilum-shell --features okilum-shell/reader-test-support --test reader issue1588_ -- --nocapture --test-threads=1
suite board-waiting 120 cargo test --locked -p okilum-t3 board::waiting::tests:: -- --nocapture
# #2497: explicit non-empty performance/cache and picker verdicts.
suite manager-performance 120 cargo test --locked -p okilum-shell --features reader-test-support --test reader project::performance::tests:: -- --nocapture
suite board-model-interactions 120 cargo test --locked -p okilum-shell-project --lib project::models::interaction_tests:: -- --nocapture
suite board-peek-model 120 cargo test --locked -p okilum-t3 peek_2531_ -- --nocapture
# Run the source/input acceptance groups independently, so an unrelated native
# task abort cannot hide their verdict behind an unfinished full shell binary.
# A non-UTC process timezone makes the conflict-copy local timestamp check
# distinguish Local from Utc without mutating global environment in Rust tests.
suite issue2486 120 env TZ=Pacific/Auckland cargo test --locked "${packages[@]}" -p okilum-shell --features okilum-shell/reader-test-support --test reader issue2486_ -- --nocapture --test-threads=1
suite direct-origin-tests 120 cargo test --locked -p okilum-sync-controller --lib direct::origin::tests:: -- --nocapture
suite source-presentation 120 cargo test --locked -p okilum-shell-text --lib source_presentation:: -- --nocapture
# Match hosted concurrency rather than starting a native fixture per heavy CPU.
# These two groups together run every test once: one was stopped after its 120 s.
# The limit catches a hang. Usual runs take 35 to 78 s with Hebrew and about 60 s
# without, but a slow hosted runner needed 100 s and over 120 s (#4549).
suite reader-editor-live-preview 240 cargo test --locked -p okilum-shell --features okilum-shell/reader-test-support --test reader reader_editor::live_preview:: -- --nocapture --test-threads=4 --skip reader_editor::live_preview::hebrew_
suite reader-editor-live-preview-hebrew 240 cargo test --locked -p okilum-shell --features okilum-shell/reader-test-support --test reader reader_editor::live_preview::hebrew_ -- --nocapture --test-threads=4
suite input-anchor-tests 120 cargo test --locked -p okilum-shell-text --lib input_anchor_tests:: -- --nocapture
suite reader-editor-tables-grid 120 cargo test --locked -p okilum-shell --lib reader_editor::tables::grid:: -- --nocapture
suite reader-editor-lists-key-tests 120 cargo test --locked -p okilum-shell --features reader-test-support --test reader reader_editor::lists::key_tests:: -- --nocapture
# #3517: the outline GPUI Reader tests run in their own integration harness.
suite reader-outline-tests-draft-1320 120 cargo test --locked -p okilum-shell --features okilum-shell/reader-test-support --test reader reader_outline::tests::draft_1320_ -- --nocapture
# #2518: explicit non-empty real-socket/paint timing regression before shell-full.
suite manager-ttfm 120 cargo test --locked -p okilum-shell-project --lib manager_ttfm_ -- --nocapture
suite reader-timeline-model 120 cargo test --locked -p okilum-shell-kit --lib reader_timeline::tests:: -- --nocapture
# #2045: require the native retention and restore regressions (#3981).
suite issue2045 120 cargo test --locked -p okilum-shell --lib --test reader --features okilum-shell/reader-test-support issue2045_ -- --nocapture --skip reader_timeline::
# #2568: Restore of an archived old path names a possible rename and waits for confirmation.
suite issue2568 120 cargo test --locked -p okilum-shell --lib --test reader --features okilum-shell/reader-test-support issue2568_ -- --nocapture
# #2044: explicit conflict controller and mounted shell acceptance.
suite conflicts 120 cargo test --locked -p okilum-sync-controller --lib conflicts:: -- --nocapture
suite issue2044 120 cargo test --locked -p okilum-shell -p okilum-shell-sync --lib --test reader --features okilum-shell/reader-test-support issue2044_ -- --nocapture --test-threads=1
# Isolate process-wide Log budget and private reveal-bus cases. Serializing the
# entire workspace exceeds this existing deadline on some hosted runners.
# Census every unit/integration/doc case, run the remaining cases at ordinary
# concurrency, and require the full selected inventory in all three processes.
# Assertions, the production pool, internal concurrency and this deadline stay.
if [[ $part == workspace ]]; then
    # Alone in a cold job: compile the census selection (same packages and
    # features as workspace-rust-tests.py COMMAND) before its deadline starts.
    cargo test --locked -p okilum-core -p okilum-pdf -p okilum-shell -p okilum-shell-kit -p okilum-shell-platform -p okilum-shell-text -p okilum-shell-viewers -p okilum-shell-logs -p okilum-shell-sync -p okilum-shell-project -p okilum-shell-brain -p okilum-shell-editor -p okilum-sync -p okilum-t3 --features okilum-shell/reader-test-support --no-run || failed=1
fi
suite workspace-full 1800 python3 scripts/ci/workspace-rust-tests.py
# #1915: explicit filters make unsupported-flag coverage inspectable in CI.
suite unix-publish 120 cargo test --locked -p okilum-core --lib unix_publish:: --no-fail-fast
suite file-editor-network-save-tests 120 cargo test --locked -p okilum-core --lib file_editor::network_save_tests:: --no-fail-fast
suite reader-trash-fs-tests-unsupported-flags-trash-and-restore-files-and-folders-without-clobber 120 cargo test --locked -p okilum-shell-platform --lib reader_trash_fs::tests::unsupported_flags_trash_and_restore_files_and_folders_without_clobber --no-fail-fast -- --exact
# #2442: retain process-group generation checks across live -> zombie -> reaped.
suite sidecar-supervisor-process-group 120 cargo test --locked -p okilum-sync-controller --lib sidecar::supervisor::process_group:: --no-fail-fast -- --test-threads=1
# #588: keep shared durable pairing recovery covered on both Unix platforms.
suite enrollment 120 cargo test --locked -p okilum-sync-controller --lib enrollment:: --no-fail-fast
suite enrollment-storage 120 cargo test --locked -p okilum-sync-controller --test enrollment_storage --no-fail-fast
suite sidecar-store-tests-launch-authority 120 cargo test --locked -p okilum-sync-controller --lib sidecar::store::tests::launch_authority:: --no-fail-fast
# #3069: helper re-stage ordering, crash replay and the helper start window.
suite sidecar-store-restage 120 cargo test --locked -p okilum-sync-controller --lib sidecar::store::restage:: --no-fail-fast
suite sidecar-macos-recovery 120 cargo test --locked -p okilum-sync-controller --lib sidecar::macos::recovery:: --no-fail-fast
suite sidecar-macos-registration 120 cargo test --locked -p okilum-sync-controller --lib sidecar::macos::registration:: --no-fail-fast
suite sidecar-macos-connect 120 cargo test --locked -p okilum-sync-controller --lib sidecar::macos::connect:: --no-fail-fast
suite sidecar-macos-bundle 120 cargo test --locked -p okilum-sync-controller --lib sidecar::macos::bundle:: --no-fail-fast
suite sidecar-macos-connection 120 cargo test --locked -p okilum-sync-controller --lib sidecar::macos::connection:: --no-fail-fast
suite sidecar-macos-payload 120 cargo test --locked -p okilum-sync-controller --lib sidecar::macos::payload:: --no-fail-fast
suite daemon 120 cargo test --locked -p okilum-sync-controller --lib daemon:: --no-fail-fast
suite presentation 120 cargo test --locked -p okilum-sync-controller --lib presentation:: --no-fail-fast
suite daemon-access 120 cargo test --locked -p okilum-sync-controller --test daemon_access --no-fail-fast
# A second, explicit compiled distribution must refuse updater work even when
# inherited AppImage/update-receipt variables would otherwise enable it.
OKILUM_SPRINT_BUILD=1 OKILUM_RELEASE_VERSION='Sprint CI' \
    APPIMAGE=/nonexistent/OkilumSprint.AppImage OKILUM_APPIMAGE_UPDATE_RECEIPT=/nonexistent/receipt \
    suite sprint-distribution 600 cargo test --locked -p okilum-shell --lib --test cored_command --features linux-sprint sprint_distribution --no-fail-fast -- --test-threads=1
suite shell-no-default-features 600 cargo check -p okilum-shell --no-default-features
suite portable-reader 300 cargo test -p okilum-core --no-default-features --test portable_reader --no-fail-fast
# Vendored gpui-kit tests when the patch stack changes (otherwise a skip line).
suite vendor-tests 900 bash scripts/ci/vendor-tests.sh
# #1924: injected no-system-Trash fallback is shared across Unix.
suite reader-trash-fs-vault-fallback-tests 120 cargo test --locked -p okilum-shell-platform --lib reader_trash_fs::vault_fallback_tests:: --no-fail-fast
suite reader-trash-fs-vault-trash-inventory-tests 120 cargo test --locked -p okilum-shell-platform --lib reader_trash_fs::vault_trash_inventory_tests:: --no-fail-fast

# #588: one-use fresh preparation never regenerates partial state.
suite sidecar-macos-preparation 120 cargo test --locked -p okilum-sync-controller --lib sidecar::macos::preparation:: --no-fail-fast
if [[ $ran -eq 0 ]]; then
    echo "no Linux suite ran for part $part" >&2
    exit 1
fi
printf 'LINUX_RUST_PART part=%s groups=%s failed=%s\n' "$part" "$ran" "$failed"
exit "$failed"
