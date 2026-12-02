#!/usr/bin/env python3
"""Require nonempty native Windows Sync identity and retained-schema controls."""
import subprocess
import sys
import os
import tempfile
import runpy
from pathlib import Path

TESTS = {
    "filesystem_identity::tests::windows_open_handle_identity_preserves_all_file_id_bits_and_detects_replacement",
    "filesystem_identity::tests::windows_identity_refuses_reparse_points_from_the_open_handle",
}

def stage_fixture(resource_root):
    """Stage the pinned signed Sync client and its notices under resource_root."""
    # A catalog-signed system file is not an embedded-signature positive control.
    # Stage the signed upstream PE only after both pinned archive/executable
    # checks. Never execute an unverified download or select arbitrary fixtures.
    resource_root = Path(resource_root)
    sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "syncthing"))
    import windows_bundle
    archive = resource_root / windows_bundle.NAME
    fetch = runpy.run_path(str(Path(__file__).resolve().parents[1] / "pinned_download.py"))["fetch"]
    fetch(windows_bundle.bundle.BASE + "/" + windows_bundle.NAME, windows_bundle.ARCHIVE_SHA, archive,
          "https://api.github.com/repos/syncthing/syncthing/releases/assets/614663060")
    payload = windows_bundle.payload(archive.read_bytes())
    client = resource_root / "syncthing.exe"
    client.write_bytes(payload["syncthing.exe"])
    notices = resource_root / "Syncthing"
    notices.mkdir()
    for name in ["LICENSE.txt", "AUTHORS.txt", "README.txt"]:
        (notices / name).write_bytes(payload[name])
    for name in ["release-key.asc", "sha256sum-v2.1.6.txt.asc"]:
        (notices / name).write_bytes((windows_bundle.bundle.ROOT / name).read_bytes())
    (notices / "provenance.json").write_text('{"fixture":"pinned upstream Windows runtime"}')
    return client, notices

def stage_for_workflow(root):
    """`--stage DIR`: stage the fixture and export it to later workflow steps."""
    root = Path(root)
    root.mkdir(parents=True, exist_ok=False)
    client, notices = stage_fixture(root)
    with open(os.environ["GITHUB_ENV"], "a", encoding="utf-8") as env:
        env.write(f"OKILUM_SYNC_WINDOWS_CLIENT={client.resolve()}\n")
        env.write(f"OKILUM_SYNC_WINDOWS_RESOURCES={notices.resolve()}\n")
    print(f"staged pinned Sync client fixture: {client.resolve()}")
    return 0

def main():
    if sys.platform != "win32":
        raise RuntimeError("Windows Sync identity controls require Windows")
    if len(sys.argv) == 3 and sys.argv[1] == "--stage":
        return stage_for_workflow(sys.argv[2])
    if len(sys.argv) != 1:
        raise RuntimeError("usage: windows-sync-identity-check.py [--stage DIR]")
    resources = tempfile.TemporaryDirectory(prefix="okilum-signed-fixture-")
    client, notices = stage_fixture(resources.name)
    command = ["cargo", "test", "--locked", "-p", "okilum-write-authority", "filesystem_identity::tests::"]
    listing = subprocess.run([*command, "--", "--list"], text=True, stdout=subprocess.PIPE, check=True).stdout
    if {line.removesuffix(": test") for line in listing.splitlines() if line.endswith(": test")} != TESTS:
        raise RuntimeError(f"Native Windows Sync identity controls did not compile/discover: {listing}")
    subprocess.run([*command, "--", "--nocapture", "--test-threads=1"], check=True)
    command = ["cargo", "test", "--locked", "-p", "okilum-sync-controller", "--lib", "private::tests::windows_private_state_"]
    expected = {
        "private::tests::windows_private_state_reopens_the_same_bytes_and_serializes_owners",
        "private::tests::windows_private_state_refuses_shared_directories_and_redirected_files",
    }
    listing = subprocess.run([*command, "--", "--list"], text=True, stdout=subprocess.PIPE, check=True).stdout
    if {line.removesuffix(": test") for line in listing.splitlines() if line.endswith(": test")} != expected:
        raise RuntimeError(f"Native Windows private Sync controls did not compile/discover: {listing}")
    subprocess.run([*command, "--", "--nocapture", "--test-threads=1"], check=True)
    for test in (
        "sidecar::discovery::managed_configuration_windows_tests::windows_restart_rediscovers_only_private_existing_configuration",
        "sidecar::windows::signature::tests::windows_authenticode_policy_requires_trust_exact_signer_and_unchanged_bytes",
        "sidecar::windows::signature::tests::windows_authenticode_policy_matches_utf8_encoded_certificate_names",
        "sidecar::windows::signature::tests::windows_authenticode_policy_issuers_are_an_ordered_chain_prefix",
        "sidecar::windows::preparation::tests::windows_offline_preparation_preserves_identity_and_refuses_uncertain_regeneration",
        "sidecar::windows::native::tests::native_task_registration_collision_and_owned_removal",
        "managed_launch::windows::tests::windows_listener_and_process_proofs_require_live_kernel_owners",
        "direct::lan::tests::windows_lan_selection_requires_live_physical_interfaces",
        "direct::inventory::tree::tests::windows_inventory_reads_binary_bytes_and_refuses_redirects_and_hardlinks",
        "direct::inventory::merge::storage::windows::tests::windows_native_publication_recovers_capture_gap_and_preserves_every_original",
    ):
        command = ["cargo", "test", "--locked", "-p", "okilum-sync-controller", "--lib", test]
        listing = subprocess.run([*command, "--", "--exact", "--include-ignored", "--list"], text=True, stdout=subprocess.PIPE, check=True).stdout
        if f"{test}: test" not in listing or "1 test" not in listing:
            raise RuntimeError(f"Native Windows kernel control did not compile/discover: {listing}")
        with tempfile.TemporaryDirectory(prefix="okilum-first-sync-") as root:
            selected = str(Path(root).resolve())
            env = dict(os.environ, LOCALAPPDATA=selected, OKILUM_WINDOWS_FIRST_SYNC_FIXTURE=selected,
                       OKILUM_SYNC_WINDOWS_CLIENT=str(client.resolve()),
                       OKILUM_SYNC_WINDOWS_RESOURCES=str(notices.resolve()))
            subprocess.run([*command, "--", "--exact", "--include-ignored", "--nocapture"], env=env, check=True)
    command = ["cargo", "test", "--locked", "-p", "okilum-sync-controller", "--lib", "sidecar::supervisor::windows::tests::"]
    listing = subprocess.run([*command, "--", "--list"], text=True, stdout=subprocess.PIPE, check=True).stdout
    native_jobs = {line.removesuffix(": test") for line in listing.splitlines() if line.endswith(": test")}
    expected_jobs = {"sidecar::supervisor::windows::tests::" + name for name in (
        "native_job_stop_and_drop_terminate_confirmed_descendant",
        "native_job_reports_live_descendant_after_root_exit",
        "native_job_expired_deadline_refuses_termination_with_stop_positive_control",
        "native_job_tree_reports_stopped_only_for_the_whole_tree_and_stopping_on_timeout",
        "native_job_uncaptured_exit_cannot_authorize_stopped",
    )}
    if native_jobs != expected_jobs:
        raise RuntimeError(f"Complete Windows Job Object controls did not compile/discover: {listing}")
    subprocess.run([*command, "--", "--nocapture", "--test-threads=1"], check=True)
    command = ["cargo", "test", "--locked", "-p", "okilum-sync-controller", "--lib", "sidecar::supervisor::ipc::windows_peer::tests::"]
    listing = subprocess.run([*command, "--", "--list"], text=True, stdout=subprocess.PIPE, check=True).stdout
    peers = {line.removesuffix(": test") for line in listing.splitlines() if line.endswith(": test")}
    if peers != {"sidecar::supervisor::ipc::windows_peer::tests::" + name for name in (
        "native_pipe_peer_matches_both_ends_and_rejects_wrong_sid_or_role",
        "native_pipe_peer_rejects_other_process_and_exited_handle",
    )}:
        raise RuntimeError(f"Windows pipe/exit controls did not compile/discover: {listing}")
    subprocess.run([*command, "--", "--nocapture", "--test-threads=1"], check=True)
    subprocess.run(["cargo", "test", "--locked", "-p", "okilum-sync-supervisor"], check=True)
    runpy.run_path(str(Path(__file__).with_name("windows-sync-cwd-check.py")))["check"]()
    runpy.run_path(str(Path(__file__).with_name("windows-sync-readiness-check.py")))["check"]()
    runpy.run_path(str(Path(__file__).with_name("windows-sync-task-check.py")))["check"](client, notices)
    runpy.run_path(str(Path(__file__).with_name("windows-sync-shell-check.py")))["check"]()
    command = ["cargo", "test", "--locked", "-p", "okilum-sync-controller", "--lib", "direct::shared_ignores::at_template_tests::"]
    listing = subprocess.run([*command, "--", "--list"], text=True, stdout=subprocess.PIPE, check=True).stdout
    if "windows_issue2847_only_at_schema_supplies_shared_ignore_template: test" not in listing:
        raise RuntimeError("Native @Schema template control was not discovered")
    subprocess.run([*command, "--", "--nocapture", "--test-threads=1"], check=True)
    return 0

if __name__ == "__main__":
    raise SystemExit(main())
