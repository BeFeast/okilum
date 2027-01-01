#!/bin/bash
# Native PR gate: no signing, packaging, notarization or publishing.
set -Eeuo pipefail
mode=${1:-all}
# Hosted jobs split `tests` in two: compiling both halves in one job outgrew its
# 75 minutes (#4178). `run_tests` sends every call to exactly one of them.
shard=all
case "$mode" in tests-library|tests-reader) shard=${mode#tests-}; mode=tests ;; esac
case "$mode" in all|production|tests) ;; *) echo "Unknown native gate mode: $mode" >&2; exit 2 ;; esac
[[ $(uname -s) = Darwin && $(uname -m) = arm64 ]]
# Exercise optional signing arrays with macOS /bin/bash 3.2 before any Cargo work.
python3 scripts/ci/test_supervisor_bundle.py
python3 scripts/ci/test_macos_rust_runner.py
# Pure page guard units; no GUI/NSApp activation and no production browser data.
if [ -f "$HOME/.cargo/env" ]; then . "$HOME/.cargo/env"; fi
export CC=/usr/bin/clang CXX=/usr/bin/clang++
export SDKROOT="$(xcrun --sdk macosx --show-sdk-path)"
# #1914: exercise the actual Service provider with isolated AppKit pasteboards.
folder_test=$(mktemp -d)
xcrun clang -fobjc-arc -Wall -Werror -framework AppKit \
    crates/okilum-shell/src/folder_service/test.m -o "$folder_test/service-test"
"$folder_test/service-test"
rm "$folder_test/service-test"
rmdir "$folder_test"

# Same toolchain/profile/cache as main releases; Cargo locks the shared target.
export CARGO_TARGET_DIR="$HOME/.cache/okilum-macos/reader-arm64"
export CARGO_INCREMENTAL=0
rustc --version
rustup target add aarch64-apple-darwin
export OKILUM_SCCACHE_ISOLATED=1
source scripts/ci/release-cache.sh
bash scripts/vendor-setup.sh
bash scripts/vendor-setup.sh --verify
archive="${RUNNER_TEMP:?}/Sparkle-2.10.0.tar.xz"
python3 scripts/updater/sparkle.py fetch "$archive"
python3 scripts/updater/sparkle.py prepare --archive "$archive" --destination vendor/sparkle
export DYLD_FRAMEWORK_PATH="$PWD/vendor/sparkle"
# #1603: only the hosted lane runs the isolated signed update/relaunch fixture.
# Local/corporate runners must not execute it.
if [[ "$mode" != tests && "${GITHUB_ACTIONS:-}" == true && "${GITHUB_SERVER_URL:-}" == https://github.com ]]; then
    python3 scripts/ci/sparkle-warm-run.py
    python3 scripts/ci/sparkle-freshness/negative_control.py "$archive"
    python3 scripts/ci/sparkle-freshness/run.py "$archive"
fi
# GPUI 0.3 records debug_selector bounds only when debug_assertions is enabled
# alongside test-support; keep production builds (cargo build --release below)
# unaffected by scoping debug-assertions to cargo test invocations only (#4016).
cargo_args=(test --release --config profile.release.debug-assertions=true --locked --target aarch64-apple-darwin)
if [[ "$mode" != production ]]; then
    profile="$CARGO_TARGET_DIR/aarch64-apple-darwin/release"
    python3 scripts/pdfium-setup.py mac-arm64 "$profile" "$profile/pdfium-licenses"
    export OKILUM_PDFIUM_TEST_LIBRARY="$profile/libpdfium.dylib"
fi
# Keep the workspace selection for filtered core/shell runs too. Selecting only
# that pair drops features from other members' dev-dependencies (e.g. Brain's
# TLS-enabled tungstenite), rebuilding the enormous shell test binary again.
SHARED=(--workspace)

macos_rust_failed=0
run_tests() {
    local package="$1" target="$2" filter="$3"
    shift 3
    local selection=(-p "$package")
    case "$package" in okilum-core|okilum-pdf|okilum-shell|okilum-shell-kit|okilum-shell-platform|okilum-shell-text|okilum-shell-viewers|okilum-shell-logs|okilum-shell-sync|okilum-shell-project|okilum-shell-brain|okilum-shell-editor) selection=("${SHARED[@]}") ;; esac
    # The Reader harness (its own feature set) and crates outside the shared
    # selection each compile again after the workspace build.
    local suite=library
    if [[ "${selection[0]}" == -p || " ${cargo_args[*]} " == *' okilum-shell/reader-test-support '* ]]; then
        suite=reader
    fi
    if [[ "${shard:-all}" != all && "$shard" != "$suite" ]]; then return 0; fi
    # Positive control: a renamed/removed filter must not silently run zero tests.
    if ! cargo "${cargo_args[@]}" "${selection[@]}" "$target" "$filter" -- --list "$@" \
        | tee "${RUNNER_TEMP}/macos-test-list.txt"; then
        macos_rust_failed=1
        return 0
    fi
    if ! grep -q ': test$' "${RUNNER_TEMP}/macos-test-list.txt"; then
        echo "No native Rust test matched $package $target $filter" >&2
        macos_rust_failed=1
        return 0
    fi
    cargo "${cargo_args[@]}" "${selection[@]}" "$target" "$filter" -- --test-threads=1 "$@" || macos_rust_failed=1
}
# Kernel lifecycle failures should surface before the long desktop/test builds.
# The full sidecar suite remains mandatory; this only moves its existing invocation.
if [[ "$mode" != production ]]; then
    run_tests okilum-sync-controller --lib sidecar::
    if [[ "$macos_rust_failed" != 0 ]]; then exit "$macos_rust_failed"; fi
fi

# Compile the production binary too: cargo test alone only builds the shell
# with cfg(test), because this crate has no integration-test targets.
if [[ "$mode" != tests ]]; then
    cargo build --release --locked --target aarch64-apple-darwin -p okilum-shell
fi
if [[ "$mode" == production ]]; then
    release_cache_stats
    exit 0
fi
# Compile every workspace test target, including test-only cfg branches and integration tests.
if [[ "$shard" != reader ]]; then
    cargo "${cargo_args[@]}" --workspace --no-run
fi

# #2708: persist native Zoom separately from the normal frame.
# window_state moved into okilum-shell-kit (#3233).
run_tests okilum-shell-kit --lib window_state::
run_tests okilum-shell-kit --lib reader_create::tests::
# #3241 slice 27: reader_features moved into okilum-shell-kit.
run_tests okilum-shell-kit --lib reader_features::tests::missing_application_preferences_never_grant_a_module --exact
run_tests okilum-shell-kit --lib reader_features::tests::new_profile_is_core_only_and_preferences_survive_reopen_without_touching_data --exact
run_tests okilum-shell-kit --lib reader_features::tests::invalid_profile_is_preserved_and_disabling_still_revokes_when_storage_fails --exact
# #2755/#2770: integrated caption, original-press dispatch, Close and ownership.
base_cargo_args=("${cargo_args[@]}")
cargo_args+=(--features okilum-shell/reader-test-support)
run_tests okilum-shell --test=reader reader_settings::tests::issue2755_
run_tests okilum-shell --test=reader issue2770_
run_tests okilum-shell --test=reader issue4333_
run_tests okilum-shell --test=reader reader_settings::tests::window_chrome_settings_about_
run_tests okilum-shell --test=reader reader_settings::tests::about_keeps_each_reader_owner_and_reuses_only_its_own_window
run_tests okilum-shell --test=reader reader_settings::tests::owned_settings_center_reuse_escape_and_close_with_owner
cargo_args=("${base_cargo_args[@]}")

# #2518: run the real-paint, missing-snapshot and row-measurement controls as
# an explicit non-empty group, in addition to their feed/native module suites.
run_tests okilum-shell-project --lib manager_ttfm_
# #2519: native pairing must advertise the actual build target.
run_tests okilum-t3 --lib stream::tests::pairing_reports_build_target_os --exact

# #2517: compile and execute every native Manager module, including GPUI tests.
# Each filter has its own positive control and libtest passed/failed counts.
manager_skip=()
for module in attachments composer drafts feed message_types native rotation threads; do
    run_tests okilum-shell-project --lib "project::${module}::"
    manager_skip+=(--skip "project::${module}::")
done
# Run every remaining project test once in okilum-shell-project (non-Reader), with
# the same non-empty control.
run_tests okilum-shell-project --lib 'project::' "${manager_skip[@]}"
# Project Reader integration tests, including links and the mounted Rules, run
# from the reader-test-support target (#3981).
base_cargo_args=("${cargo_args[@]}")
cargo_args+=(--features okilum-shell/reader-test-support)
run_tests okilum-shell --test=reader 'project::'
cargo_args=("${base_cargo_args[@]}")

# #2520: the shell gateway must execute on macOS without a WKWebView;
# include existing navigation, read-only summaries, session and Board regressions.
# The Reader navigation tests (workspace #3983; icons and local-without-T3 #4008)
# run from the reader-test-support target.
base_cargo_args=("${cargo_args[@]}")
cargo_args+=(--features okilum-shell/reader-test-support)
run_tests okilum-shell --test=reader reader_project_navigation::
cargo_args=("${base_cargo_args[@]}")
run_tests okilum-t3 --lib session::
run_tests okilum-t3 --lib board::

# #2442: release-profile dependency fixtures and Sync macro imports must also run.
run_tests okilum-shell-logs --lib reader_log::remote::
run_tests okilum-shell-sync --lib reader_settings_sync::
# Sync settings Reader integration tests run from the reader-test-support target (#3981).
base_cargo_args=("${cargo_args[@]}")
cargo_args+=(--features okilum-shell/reader-test-support)
run_tests okilum-shell --test=reader reader_settings_sync::
cargo_args=("${base_cargo_args[@]}")
run_tests okilum-sync-controller --test=first_computer ""
run_tests okilum-sync-controller --lib direct::lan::tests::
run_tests okilum-core --lib capture::attachments::tests::receipt_lookup_bounds_and_exact_ledger_binding_fail_closed --exact

# APFS rejects invalid UTF-8 filenames even though Unix OsString can represent them.
run_tests okilum-core --lib link_rewrite::tests::sidecars_stay_excluded_and_invalid_utf8_remains_searchable_without_rewriting --exact
for name in \
    completed_exchange_before_journal_acknowledgement_recovers_without_conflict \
    immediate_reopen_releases_lock_despite_an_inherited_descriptor \
    pending_draft_retains_exclusion_until_it_finishes_then_reopens_immediately \
    destination_reservation_protects_orphaned_drafts_and_active_writers; do
    run_tests okilum-core --lib "file_editor::tests::$name" --exact
done
# #1120: one note that is not valid UTF-8 must not block links between readable notes.
# The integration test is its own target; the positive control keeps a renamed test from
# passing by running nothing.
# The okilum-shell tests below run from the Reader harness (`--test=reader`),
# which requires reader-test-support under SHARED=(--workspace) (#4016).
base_cargo_args=("${cargo_args[@]}")
cargo_args+=(--features okilum-shell/reader-test-support)
run_tests okilum-core --test=prepared_links a_non_utf8_note_leaves_links_between_readable_notes_working --exact
# The shell side runs from the reader-test-support integration targets (#3972, #4006).
run_tests okilum-shell --test=reader document_link_landing_tests::one_non_utf8_note_does_not_block_links_between_readable_notes --exact
run_tests okilum-shell --test=reader document_link_landing_tests::hover_and_navigation_agree_in_a_vault_with_a_non_utf8_note_also_on_a_warm_start --exact
# #1234: the first click on a link after a word selection (press and release in one frame).
run_tests okilum-shell --test=reader prepared_links::tests::the_first_click_on_a_link_opens_it_after_a_word_selection --exact
cargo_args=("${base_cargo_args[@]}")
# #1248: the .stignore offer for a Syncthing vault (core detection and append, the offer, Settings).
run_tests okilum-core --lib syncthing_ignore::
cargo_args+=(--features okilum-shell/reader-test-support)
run_tests okilum-shell --test=reader reader_settings::tests::settings_files_shows_the_syncthing_ignore_state_and_its_button --exact
run_tests okilum-shell --test=reader reader_stignore::tests::
run_tests okilum-shell --test=reader reader_view_query::actions::tests::
run_tests okilum-shell --test=reader reader_instance::tests::
run_tests okilum-shell --test=reader reader_replay::tests::
run_tests okilum-shell --test=reader reader_layout::tests::
run_tests okilum-shell --test=reader reader_move_picker::tests::
run_tests okilum-shell --test=reader reader_tree_preview::tests::
run_tests okilum-shell --test=reader reader_encoding::tests::
cargo_args=("${base_cargo_args[@]}")
# The shell has a single binary target; avoid example/test harnesses with zero matches.
# #1510: dispatch unit tests run on hosted macOS; the real-NSApp fixture is
# ignored because hosted runners cannot establish an active/key application.
run_tests okilum-shell-platform --lib platform::exact_macos_clipboard::native_tests
run_tests okilum-shell --lib reader_replay::native::tests::
# #1462: use the platform NewNote shortcut after an external folder deletion.
base_cargo_args=("${cargo_args[@]}")
cargo_args+=(--features okilum-shell/reader-test-support)
run_tests okilum-shell --test=reader reader_context_menu::tests::
run_tests okilum-shell --test=reader reader_external_changes::tests::
run_tests okilum-shell --test=reader reader_create::tests::
cargo_args=("${base_cargo_args[@]}")
# #1731: real case-insensitive APFS note/folder rename, link rewriting and Undo.
run_tests okilum-core --lib note_move::case_rename_native_tests::
# #3814, #4107: deferred launch work waits for the first frame.
run_tests okilum-shell-platform --lib after_first_frame::
# #1729: exercise the native NSFileManager Trash and Undo path for a real folder.
run_tests okilum-shell-platform --lib reader_trash_fs::tests::
base_cargo_args=("${cargo_args[@]}")
cargo_args+=(--features okilum-shell/reader-test-support)
run_tests okilum-shell --test=reader reader_trash::tests::unlinked_folder_moves_without_dialog_and_undo_restores_contents --exact
cargo_args=("${base_cargo_args[@]}")
# #1110 (AGENTS 9a): first run → choose a vault → a window always exists; this
# replaces the manual first-launch check on every PR. #1137: a reopen with no
# window restores the last vault or the start screen.
base_cargo_args=("${cargo_args[@]}")
cargo_args+=(--features okilum-shell/reader-test-support)
for name in \
    first_run_choosing_a_vault_folder_keeps_a_window_until_it_opens \
    explicit_delivery_replaces_first_run_entry \
    reopen_without_windows_restores_the_last_vault_or_the_start_screen; do
    run_tests okilum-shell --test=reader "reader_open::entry_tests::$name" --exact
done
# #912: Tasks labels keep letter descenders with macOS font metrics too.
run_tests okilum-shell --test=reader reader_tasks::tests::task_labels_fit_descenders --exact
cargo_args=("${base_cargo_args[@]}")

# #588: the managed-sidecar library is compiled into the shell, but its tests only ran on
# Linux and Windows. These cover the Unix state store (flock, atomic replace), the
# process-group owned tree (real process tree, signals, process scan via libproc) and
# the private socket transport (LOCAL_PEERCRED); each needs the real macOS kernel.
# #588: the durable pairing journal is shared with macOS, independently of the
# Linux systemd runtime. Exercise actual private-file/lock operations on this OS.
run_tests okilum-sync-controller --lib enrollment::
run_tests okilum-sync-controller --test=enrollment_storage ""
# #588: authenticated daemon inspection and folder state are shared Unix code.
run_tests okilum-sync-controller --lib presentation::
run_tests okilum-sync-controller --test=daemon_access ""
# #1013: the supervisor's run loop against a real process tree and real sockets (the
# shell does not depend on this crate, so nothing else would even build it here).
run_tests okilum-sync-supervisor --tests ""
# #1083: the exit path, deterministically (the integration tests above only race it).
run_tests okilum-sync-supervisor --lib serve::unix::tests::a_connection_pending_under_the_state_lock_does_not_block_clearing_the_hint --exact
# #1013: the supervisor's packaging steps, as the release runs them, on a real Mac.
if [[ "$shard" != library ]]; then
    bash scripts/ci/check-supervisor-bundle.sh || macos_rust_failed=1
fi

# #477: real Quick Look providers, bounded Retina output and cancellation.
export OKILUM_THUMBNAIL_EVIDENCE_DIR="${RUNNER_TEMP}/thumbnail-evidence"
run_tests okilum-shell --lib reader_thumbnail::native_tests
# #1307: a build that never chose a channel follows stable; a Beta choice stays.
run_tests okilum-shell --lib updater::macos::tests::channel_defaults_to_stable_and_keeps_an_explicit_choice --exact
run_tests okilum-shell --lib updater::tests::macos_updater_waits_for_a_window_frame_and_starts_once --exact

release_cache_stats

# #1583: Settings progress/ready/restart controls and the shared update state machine.
run_tests okilum-shell --lib updater::status::
run_tests okilum-shell --lib updater::policy::
run_tests okilum-shell-platform --lib update_scheduler::
run_tests okilum-shell --lib updater::tests::window_activation_reaches_the_shared_scheduler_without_polling --exact
run_tests okilum-shell --lib updater::progress_ui_tests::
run_tests okilum-shell --lib updater::restart_feedback::tests::

# Real GPUI editor protection at the same final boundary used by both Quit and Restart.
if [[ "${GITHUB_ACTIONS:-}" == true && "${GITHUB_SERVER_URL:-}" == https://github.com ]]; then
    run_tests okilum-shell --lib reader_editor::tests::update_install_post_verification_protects_latest_edits_and_refuses_failure --exact
fi

# #1691: release fixture must use canonical macOS /var -> /private/var roots.
# Exercise the same vault-switch save/conflict guard before beta publication.
run_tests okilum-shell --lib reader_editor::tests::replacing_vault_saves_dirty_source_and_refuses_conflict --exact

# #1915: unsupported rename flags must exercise the compatible path on every Mac.
run_tests okilum-core --lib unix_publish::
run_tests okilum-core --lib file_editor::network_save_tests::
# #1934: the native kernel must exercise byte-exact Repair/Restore, including
# rollback and unsupported-EXCHANGE failures, plus the actual Reader buttons.
run_tests okilum-core --lib file_editor::raw_transaction::
run_tests okilum-core --lib source_history::
run_tests okilum-core --lib vault::preimage_visibility_tests::appledouble_is_excluded_before_lossy_utf8_inventory_and_display --exact
run_tests okilum-shell-platform --lib network_write_qa::
base_cargo_args=("${cargo_args[@]}")
cargo_args+=(--features okilum-shell/reader-test-support)
run_tests okilum-shell --test=reader reader_encoding::tests::repair_button_unlocks_edit_and_history_restores_the_original_bytes --exact
run_tests okilum-shell --test=reader reader_encoding::tests::appledouble_does_not_enter_tree_or_offer_encoding_repair --exact
cargo_args=("${base_cargo_args[@]}")
run_tests okilum-shell-platform --lib reader_trash_fs::tests::unsupported_flags_trash_and_restore_files_and_folders_without_clobber --exact
# Manager-authorized native mount gate only on the local M4 runner. Hosted Macs
# have no corporate mount; never substitute local APFS for this acceptance.
if [[ "${OKILUM_NETWORK_WRITE_QA:-0}" == 1 ]]; then
    [[ "${GITHUB_SERVER_URL:-}" == https://git.oklabs.uk ]]
    test -d /Volumes/Maestro/okilum-nfs-qa
    cargo run --release --locked --target aarch64-apple-darwin -p okilum-shell \
        --example network_write_acceptance -- /Volumes/Maestro/okilum-nfs-qa
fi
if [[ "${OKILUM_ENCODING_REPAIR_QA:-0}" == 1 ]]; then
    [[ "${GITHUB_SERVER_URL:-}" == https://git.oklabs.uk ]]
    test -d /Volumes/Maestro/okilum-nfs-qa
    cargo run --release --locked --target aarch64-apple-darwin -p okilum-shell \
        --example network_write_acceptance -- /Volumes/Maestro/okilum-nfs-qa --encoding-repair
fi
# #1924: no-Trash fallback, collision-safe Undo/Redo, and hidden tree/search.
run_tests okilum-shell-platform --lib reader_trash_fs::vault_fallback_tests::
run_tests okilum-shell-platform --lib reader_trash_fs::vault_trash_inventory_tests::

# #588: one-use fresh preparation never regenerates partial state.
run_tests okilum-sync-controller --lib sidecar::macos::preparation::

# #2347: bounded folder watches and stale shallow-listing publication guards.
base_cargo_args=("${cargo_args[@]}")
cargo_args+=(--features okilum-shell/reader-test-support)
run_tests okilum-shell --test=reader reader_files::single_folder_watch::tests::
run_tests okilum-shell --test=reader reader_loading::quick_view_tests::quick_folder_

# #1986: retained deleted/returned notes and navigation choices on native macOS.
run_tests okilum-shell --test=reader reader_editor::open_note_sync::tests::
run_tests okilum-shell-kit --lib reader_deleted_note::tests::
run_tests okilum-shell --test=reader reader_deleted_note::tests::
cargo_args=("${base_cargo_args[@]}")
run_tests okilum-sync-controller --lib direct::origin::tests::

# #2385: exact update window replay and the single-file final editor guard.
run_tests okilum-shell --lib reader_update_restart::tests::
run_tests okilum-shell --lib reader_editor::tests::update_install_post_verification_protects_latest_edits_and_refuses_failure --exact
run_tests okilum-shell --lib reader_editor::tests::update_restart_refuses_unprotected_single_file_then_preserves_latest_draft --exact

# Keep independent runtime evidence, but never turn a failed or unfired suite green.
exit "$macos_rust_failed"
