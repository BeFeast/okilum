"""Native viewer checks with a required, non-empty production-path inventory."""
import subprocess
import sys

GROUPS = {
    "audio": ("okilum-shell-viewers", "--lib", "reader_audio::tests", [
        "mp3_and_wav_decode_non_silence_and_seek_without_an_output_device",
        "expanded_audio_formats_decode_seek_and_probe_duration",
        "real_sink_controls_pause_seek_volume_end_and_replay",
        "real_sink_mute_and_relative_seek_for_expanded_formats",
        "playback_keeps_the_waveform_duration_when_the_header_has_none",
        "single_active_player_coordinator_pauses_previous_player",
        "audio_view_probes_duration_in_background_and_handles_keys",
    ]),
    "media": ("okilum-shell-viewers", "--lib", "reader_media::tests", [
        "media_file_urls_share_the_canonical_vault_identity_and_reject_outside_files",
        "video_extensions_do_not_capture_audio_or_images",
        "video_card_only_opens_its_checked_file_after_an_explicit_click",
        "showcase_images_use_the_shipping_decoder_and_apply_exif",
    ] + (["video_files_and_embeds_offer_inline_play"]
         if sys.platform != "win32" else [])),
    # Both native backends decode the synthetic fixtures headlessly.
    "video": ("okilum-shell-viewers", "--lib", "reader_media::playback::backend::tests", [
        "letterbox_keeps_aspect_and_fills_bars_with_opaque_black",
        "avfoundation_opens_mp4_and_reports_audio_tracks",
        "avfoundation_reads_a_poster_from_a_real_mp4",
        "avfoundation_backend_accepts_mp4_mov_and_m4v_only",
    ] if sys.platform == "darwin" else [
        "windows_media_foundation_decodes_poster_and_seeks",
        "windows_video_crop_keeps_the_padded_stride_and_row_order",
    ]),
    # Reader integration harness against the reader-test-support library (#3988, #4016).
    "reader": ("okilum-shell", "reader", "reader_viewer_tests::", [
        "local_viewers_dispatch_inline_and_as_files_and_canvas_navigates_without_writes",
        "cold_start_canvas_opens_its_exact_note_before_another_document",
        "audio_file_preview_space_is_not_intercepted_by_quick_look",
    ]),
    "canvas": ("okilum-core", "--lib", "canvas::tests", [
        "json_canvas_sample_preserves_card_types_edges_and_negative_geometry",
        "malformed_duplicate_and_unbounded_scenes_fail_but_missing_edges_stay_visible",
        "fit_contains_the_scene_and_zoom_keeps_the_pointer_anchor",
    ]),
    "showcase": ("okilum-core", "viewer_showcase", "", [
        "showcase_virtual_log_selects_both_sources_without_mutating_them",
        "showcase_jpeg_and_bmp_embeds_resolve_to_real_files",
    ]),
    # HEIC/HEIF platform decoders (#2177): macOS sips/ImageIO decodes real
    # pixels; the hosted Windows runner has no Store HEIF/HEVC extensions, so
    # the workflow pins the named missing-codec fallback.
    "heic": (
        [
            ("okilum-shell-platform", "--lib", "heic::tests"),
            ("okilum-shell", "reader", "heic"),
        ],
        [
            "issue2177_non_heif_bytes_never_reach_a_decoder",
            "issue2177_missing_decoder_messages_name_the_component",
            "issue2177_primary_only_hides_every_other_item",
            "issue2984_oversized_source_is_rejected_before_decoding",
            "issue2984_heic_and_heif_open_the_image_viewer_and_embed_decoder",
        ] + ([
            "issue2177_windows_wic_decodes_or_names_the_missing_extensions",
            "issue2177_windows_job_child_failure_and_timeout_are_errors",
        ] if sys.platform == "win32" else [
            "issue2984_real_decoder_reads_hevc_without_changing_the_source",
            "issue2984_decoder_failure_and_timeout_are_errors",
            "issue2984_native_heic_preview_reports_errors_and_refreshes_assets",
        ] + ([
            "issue2984_multi_image_container_uses_first_still",
            "issue2177_multi_image_container_shows_the_primary",
            "issue2984_bundled_decoder_wins_over_the_host",
        ] if sys.platform.startswith("linux") else [])),
    ),
}


# okilum-shell integration targets that need the fixture library (#3241).
READER_TEST_SUPPORT_TARGETS = {"reader", "reader_incremental"}


def build_command(package, target, prefix):
    command = ["cargo", "test", "--locked", "-p", package]
    if target == "--lib":
        command.append(target)
    elif target:
        if package == "okilum-shell" and target in READER_TEST_SUPPORT_TARGETS:
            command += ["--features", "reader-test-support"]
        command += ["--test", target]
    if prefix:
        command.append(prefix)
    return command


def check(group):
    entry = GROUPS[group]
    if len(entry) == 2:
        specs, expected = entry
    else:
        package, target, prefix, expected = entry
        specs = [(package, target, prefix)]
    commands = [build_command(*spec) for spec in specs]
    inventory = set()
    for command in commands:
        listed = subprocess.run(command + ["--", "--list"], check=True,
                                stdout=subprocess.PIPE, text=True).stdout
        print(listed, flush=True)
        inventory.update(line.removesuffix(": test").rsplit("::", 1)[-1]
                         for line in listed.splitlines() if line.endswith(": test"))
    if inventory != set(expected):
        raise RuntimeError(f"{group}: expected {expected}, discovered {sorted(inventory)}")
    for command in commands:
        subprocess.run(command + ["--", "--test-threads=1"], check=True)


if __name__ == "__main__":
    check(sys.argv[1])
