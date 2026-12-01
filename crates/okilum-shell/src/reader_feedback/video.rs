//! Completion-time selection check. Never replaces the authored selection with
//! the file currently occupying its path; only explicit attachment can do that.
use super::model;

pub(super) fn duration_seconds(path: &std::path::Path) -> anyhow::Result<f64> {
    crate::reader_media::duration_seconds(path, model::MAX_VIDEO)
}

pub(super) fn recovery_error(selected: Option<&model::Video>) -> Option<String> {
    let selected = selected?;
    match model::video_file(&selected.path) {
        Ok(current) if current == *selected => None,
        _ => Some(
            "The selected video changed, was replaced or is unavailable. Your draft and original selection are kept. Select the video again or remove it before retrying."
                .into(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feedback1575_limits_mp4_mov_duration_versions_and_malformed_timing() {
        fn movie(version: u8, ticks: u64) -> Vec<u8> {
            let mut timing = vec![0; if version == 0 { 20 } else { 32 }];
            timing[0] = version;
            if version == 0 {
                timing[12..16].copy_from_slice(&1000u32.to_be_bytes());
                timing[16..20].copy_from_slice(&(ticks as u32).to_be_bytes());
            } else {
                timing[20..24].copy_from_slice(&1000u32.to_be_bytes());
                timing[24..32].copy_from_slice(&ticks.to_be_bytes());
            }
            let mut bytes = Vec::new();
            bytes.extend_from_slice(&((timing.len() + 16) as u32).to_be_bytes());
            bytes.extend_from_slice(b"moov");
            bytes.extend_from_slice(&((timing.len() + 8) as u32).to_be_bytes());
            bytes.extend_from_slice(b"mvhd");
            bytes.extend(timing);
            bytes
        }
        let directory = tempfile::tempdir().unwrap();
        for (version, name) in [(0, "clip.mp4"), (1, "clip.mov")] {
            let path = directory.path().join(name);
            std::fs::write(&path, movie(version, 12_500)).unwrap();
            assert_eq!(duration_seconds(&path).unwrap(), 12.5);
            let limits = model::Limits {
                video_seconds: Some(12),
                ..Default::default()
            };
            assert!(model::video_file_with_limits(&path, limits)
                .unwrap_err()
                .to_string()
                .contains("configured limit is 12 seconds"));
            assert!(model::video_file_with_limits(
                &path,
                model::Limits {
                    video_seconds: Some(13),
                    ..limits
                }
            )
            .is_ok());
            std::fs::write(
                &path,
                movie(
                    version,
                    if version == 0 {
                        u32::MAX as u64
                    } else {
                        u64::MAX
                    },
                ),
            )
            .unwrap();
            assert!(
                duration_seconds(&path).is_err(),
                "unknown duration must not pass an explicit duration cap"
            );
            std::fs::write(&path, [0, 0, 0, 7, b'm', b'o', b'o', b'v']).unwrap();
            assert!(duration_seconds(&path).is_err());
        }
    }

    #[test]
    fn feedback1575_limits_webm_scale_unknown_segment_and_invalid_duration() {
        fn element(id: &[u8], data: &[u8]) -> Vec<u8> {
            assert!(data.len() < 127);
            [id, &[0x80 | data.len() as u8], data].concat()
        }
        fn webm(duration: f64, scale: u32) -> Vec<u8> {
            let mut timing = element(&[0x44, 0x89], &duration.to_be_bytes());
            timing.extend(element(&[0x2a, 0xd7, 0xb1], &scale.to_be_bytes()));
            let info = element(&[0x15, 0x49, 0xa9, 0x66], &timing);
            // Eight-byte unknown Segment size is common in streaming WebM.
            [
                &[
                    0x1a, 0x45, 0xdf, 0xa3, 0x80, 0x18, 0x53, 0x80, 0x67, 0x01, 0xff, 0xff, 0xff,
                    0xff, 0xff, 0xff, 0xff,
                ][..],
                &info,
            ]
            .concat()
        }
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("clip.webm");
        for (raw, scale, seconds) in [(12_500., 1_000_000, 12.5), (25., 1_000_000_000, 25.)] {
            std::fs::write(&path, webm(raw, scale)).unwrap();
            assert_eq!(duration_seconds(&path).unwrap(), seconds);
        }
        for bytes in [
            webm(f64::NAN, 1_000_000),
            webm(100., 0),
            vec![0],
            vec![0x18, 0x53, 0x80, 0x67, 0xff],
        ] {
            std::fs::write(&path, bytes).unwrap();
            assert!(duration_seconds(&path).is_err());
        }
    }

    #[test]
    fn failed_completion_retains_selection_and_refuses_changed_asset_until_reselected() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("recording.webm");
        std::fs::write(&path, b"original").unwrap();
        let selected = model::video_file(&path).unwrap();
        assert!(
            recovery_error(Some(&selected)).is_none(),
            "unchanged selection positive control"
        );
        let timestamp = std::fs::metadata(&path).unwrap().modified().unwrap();
        // Simulate an edit while the provider is running, even at the same
        // length and restored timestamp: the original bytes remain selected.
        std::fs::write(&path, b"replaced").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(timestamp))
            .unwrap();
        assert!(recovery_error(Some(&selected))
            .unwrap()
            .contains("before retrying"));
        assert_ne!(model::video_file(&path).unwrap(), selected);
        let explicitly_reselected = model::video_file(&path).unwrap();
        assert!(recovery_error(Some(&explicitly_reselected)).is_none());
        std::fs::remove_file(&path).unwrap();
        assert!(recovery_error(Some(&selected)).is_some());
        assert!(recovery_error(None).is_none(), "explicit remove recovers");
    }
}
