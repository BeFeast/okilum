use super::{Progress, ToolError, ToolInput, ToolOutcome};
use okilum_pdf::ops::compress::{
    save_compressed_copy_with_cancel, save_scan_compressed_copy_with_cancel, CompressError,
    CompressOutcome, ScanCompressOutcome, MAX_COMPRESS_BYTES,
};
use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) fn run(
    input: ToolInput,
    progress: &Progress<'_>,
    cancel: &AtomicBool,
) -> Result<ToolOutcome, ToolError> {
    run_with_limit(input, MAX_COMPRESS_BYTES, progress, cancel)
}

pub(super) fn run_scan(
    input: ToolInput,
    progress: &Progress<'_>,
    cancel: &AtomicBool,
) -> Result<ToolOutcome, ToolError> {
    run_scan_with_limit(input, MAX_COMPRESS_BYTES, progress, cancel)
}

fn read_pdf_bounded(path: &Path, max_bytes: u64) -> Result<Vec<u8>, ToolError> {
    let file = std::fs::File::open(path)
        .map_err(|error| ToolError::Io(format!("{}: {error}", path.display())))?;
    let metadata = file
        .metadata()
        .map_err(|error| ToolError::Io(format!("{}: {error}", path.display())))?;
    if !metadata.is_file() {
        return Err(ToolError::Io(format!(
            "{}: Expected a PDF file",
            path.display()
        )));
    }
    let file_len = metadata.len();
    if file_len > max_bytes {
        return Err(ToolError::Compress(CompressError::TooLarge {
            bytes: file_len,
            max_bytes,
        }));
    }
    let mut bytes = Vec::with_capacity(file_len as usize);
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| ToolError::Io(format!("{}: {error}", path.display())))?;
    if bytes.len() as u64 > max_bytes {
        return Err(ToolError::Compress(CompressError::TooLarge {
            bytes: bytes.len() as u64,
            max_bytes,
        }));
    }
    Ok(bytes)
}

fn run_with_limit(
    input: ToolInput,
    max_bytes: u64,
    progress: &Progress<'_>,
    cancel: &AtomicBool,
) -> Result<ToolOutcome, ToolError> {
    let source = input.source_path.ok_or(ToolError::NoDocument)?;
    progress(0, 2, "Reading PDF…".into());
    let bytes = read_pdf_bounded(&source, max_bytes)?;
    if cancel.load(Ordering::Acquire) {
        return Err(ToolError::Cancelled);
    }
    progress(1, 2, "Compressing streams…".into());
    let outcome =
        save_compressed_copy_with_cancel(&source, &bytes, cancel).map_err(|error| match error {
            CompressError::Cancelled => ToolError::Cancelled,
            other => ToolError::Compress(other),
        })?;
    match outcome {
        CompressOutcome::Compressed {
            published,
            original_bytes,
            compressed_bytes,
        } => {
            progress(2, 2, "Compressed copy verified".into());
            let saved_pct = (original_bytes.saturating_sub(compressed_bytes) * 100)
                .checked_div(original_bytes)
                .unwrap_or(0);
            Ok(ToolOutcome::PdfWritten {
                published,
                summary: format!(
                    "Compressed copy saved ({} → {}, -{saved_pct}%)",
                    format_bytes(original_bytes),
                    format_bytes(compressed_bytes)
                ),
            })
        }
        CompressOutcome::NoSavings {
            original_bytes,
            candidate_bytes,
        } => {
            progress(2, 2, "Already optimized".into());
            Ok(ToolOutcome::CompressNoSavings {
                original_bytes,
                candidate_bytes,
            })
        }
    }
}

fn run_scan_with_limit(
    input: ToolInput,
    max_bytes: u64,
    progress: &Progress<'_>,
    cancel: &AtomicBool,
) -> Result<ToolOutcome, ToolError> {
    let source = input.source_path.ok_or(ToolError::NoDocument)?;
    progress(0, 2, "Reading PDF…".into());
    let bytes = read_pdf_bounded(&source, max_bytes)?;
    if cancel.load(Ordering::Acquire) {
        return Err(ToolError::Cancelled);
    }
    progress(1, 2, "Compressing scan images…".into());
    let outcome = save_scan_compressed_copy_with_cancel(&source, &bytes, cancel).map_err(
        |error| match error {
            CompressError::Cancelled => ToolError::Cancelled,
            other => ToolError::Compress(other),
        },
    )?;
    match outcome {
        ScanCompressOutcome::Compressed {
            published,
            original_bytes,
            compressed_bytes,
            images,
        } => {
            progress(2, 2, "Compressed scan copy verified".into());
            let saved_pct = (original_bytes.saturating_sub(compressed_bytes) * 100)
                .checked_div(original_bytes)
                .unwrap_or(0);
            let image_note = if images.unchanged_images > 0 {
                format!(
                    " · {} recompressed, {} unchanged",
                    images.recompressed_images, images.unchanged_images
                )
            } else {
                format!(" · {} images recompressed", images.recompressed_images)
            };
            Ok(ToolOutcome::PdfWritten {
                published,
                summary: format!(
                    "Compressed copy saved ({} → {}, -{saved_pct}%){image_note}",
                    format_bytes(original_bytes),
                    format_bytes(compressed_bytes)
                ),
            })
        }
        ScanCompressOutcome::NoSavings {
            original_bytes,
            candidate_bytes,
            ..
        } => {
            progress(2, 2, "Already optimized".into());
            Ok(ToolOutcome::CompressNoSavings {
                original_bytes,
                candidate_bytes,
            })
        }
    }
}

pub(crate) fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / MB)
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / KB)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::{run_tool, ToolId};

    #[test]
    fn compress_tool_reports_sizes_and_keeps_source_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let source = parent.join("Bloated.pdf");
        let original = okilum_pdf::fixture::pdf(&[
            (612.0, 792.0, [0.2, 0.4, 0.8]),
            (612.0, 792.0, [0.8, 0.4, 0.2]),
        ]);
        std::fs::write(&source, &original).unwrap();
        let input = ToolInput {
            tool: ToolId::Compress,
            source_path: Some(source.clone()),
            all_paths: vec![],
            page_options: Default::default(),
            password: None,
            form: Default::default(),
            create: Default::default(),
            write_images_to_folder: false,
        };
        let outcome = run_tool(input, &|_, _, _| {}, &AtomicBool::new(false)).unwrap();
        match outcome {
            ToolOutcome::CompressNoSavings { original_bytes, .. } => {
                assert_eq!(original_bytes, original.len() as u64);
                assert_eq!(std::fs::read_dir(&parent).unwrap().count(), 1);
            }
            ToolOutcome::PdfWritten { published, summary } => {
                assert!(summary.contains("Compressed copy saved"), "{summary}");
                assert!(std::fs::metadata(&published.path).unwrap().len() < original.len() as u64);
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
        assert_eq!(std::fs::read(&source).unwrap(), original);
    }

    #[test]
    fn compress_tool_refuses_file_over_limit_before_allocating() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let source = parent.join("Oversized.pdf");
        let original = okilum_pdf::fixture::pdf(&[(612.0, 792.0, [0.2, 0.4, 0.8])]);
        std::fs::write(&source, &original).unwrap();
        let limit = (original.len() as u64) - 1;
        let input = ToolInput {
            tool: ToolId::Compress,
            source_path: Some(source.clone()),
            all_paths: vec![],
            page_options: Default::default(),
            password: None,
            form: Default::default(),
            create: Default::default(),
            write_images_to_folder: false,
        };

        let err = run_with_limit(input, limit, &|_, _, _| {}, &AtomicBool::new(false)).unwrap_err();
        assert!(
            matches!(
                err,
                ToolError::Compress(CompressError::TooLarge { bytes, max_bytes })
                    if bytes == original.len() as u64 && max_bytes == limit
            ),
            "expected TooLarge before reading, got {err:?}"
        );
        assert_eq!(std::fs::read_dir(&parent).unwrap().count(), 1);
        assert_eq!(std::fs::read(&source).unwrap(), original);
    }

    #[test]
    fn compress_scan_tool_reports_no_savings_on_plain_pdf_and_honours_cancel() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let source = parent.join("Plain.pdf");
        let original = okilum_pdf::fixture::pdf(&[(612.0, 792.0, [1.0, 1.0, 1.0])]);
        std::fs::write(&source, &original).unwrap();

        let input = ToolInput {
            tool: ToolId::CompressScan,
            source_path: Some(source.clone()),
            all_paths: vec![],
            page_options: Default::default(),
            password: None,
            form: Default::default(),
            create: Default::default(),
            write_images_to_folder: false,
        };
        let outcome = run_tool(input, &|_, _, _| {}, &AtomicBool::new(false)).unwrap();
        assert!(matches!(outcome, ToolOutcome::CompressNoSavings { .. }));
        assert_eq!(std::fs::read_dir(&parent).unwrap().count(), 1);
        assert_eq!(std::fs::read(&source).unwrap(), original);

        let cancelled = ToolInput {
            tool: ToolId::CompressScan,
            source_path: Some(source.clone()),
            all_paths: vec![],
            page_options: Default::default(),
            password: None,
            form: Default::default(),
            create: Default::default(),
            write_images_to_folder: false,
        };
        let err = run_tool(cancelled, &|_, _, _| {}, &AtomicBool::new(true)).unwrap_err();
        assert!(matches!(err, ToolError::Cancelled));
        assert_eq!(std::fs::read_dir(&parent).unwrap().count(), 1);
    }

    #[test]
    fn format_bytes_scales_units() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(2048), "2.0 KB");
        assert_eq!(format_bytes(1_572_864), "1.5 MB");
    }
}
