use super::{ToolError, ToolInput, ToolOutcome};
use okilum_pdf::pages::{self, Dropped, OpControl, PageOpError, PageOpOutput, Rotation, Split};
use okilum_pdf::replace::{prepare_replace, PageEdit, ReplaceError};
use okilum_pdf::{BoundSource, OpenError, OutputError, OutputTarget, PdfDocument};
use std::ops::Range;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PageMode {
    #[default]
    Merge,
    Extract,
    Split,
    Rotate,
    Reorder,
    Delete,
}

impl PageMode {
    pub const ALL: [Self; 6] = [
        Self::Merge,
        Self::Extract,
        Self::Split,
        Self::Rotate,
        Self::Reorder,
        Self::Delete,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Merge => "Merge",
            Self::Extract => "Extract",
            Self::Split => "Split",
            Self::Rotate => "Rotate",
            Self::Reorder => "Reorder",
            Self::Delete => "Delete",
        }
    }

    pub fn can_replace(self) -> bool {
        matches!(self, Self::Rotate | Self::Reorder | Self::Delete)
    }

    pub fn preview_tag(self) -> &'static str {
        match self {
            Self::Merge => "merged",
            Self::Extract => "extracted",
            Self::Split => "split 1",
            Self::Rotate => "rotated",
            Self::Reorder => "reordered",
            Self::Delete => "pages removed",
        }
    }
}

pub struct PageOptions {
    pub mode: PageMode,
    pub selection: String,
    pub selected_page: usize,
    pub rotation: Rotation,
    pub replace_original: Option<Arc<PdfDocument>>,
}

impl Default for PageOptions {
    fn default() -> Self {
        Self {
            mode: PageMode::Merge,
            selection: String::new(),
            selected_page: 0,
            rotation: Rotation::Clockwise90,
            replace_original: None,
        }
    }
}

pub(super) fn run_pages(
    input: ToolInput,
    progress: &dyn Fn(usize, usize, String),
    cancel: &AtomicBool,
) -> Result<ToolOutcome, ToolError> {
    let options = input.page_options;
    if let Some(preview) = &options.replace_original {
        return replace_original(
            &input.source_path.ok_or(ToolError::NoDocument)?,
            &options,
            preview,
            progress,
            cancel,
        );
    }
    let mode = options.mode;
    let paths = if mode == PageMode::Merge {
        if input.all_paths.len() < 2 {
            return Err(ToolError::PageSelection("Open at least two PDFs to merge."));
        }
        input.all_paths
    } else {
        vec![input.source_path.ok_or(ToolError::NoDocument)?]
    };
    let mut sources = Vec::with_capacity(paths.len());
    for path in &paths {
        progress(sources.len(), paths.len(), "Reading PDFs…".into());
        check_cancel(cancel)?;
        sources.push(
            crate::doc_worker::read_pdf(path)
                .map_err(|error| ToolError::Io(format!("{}: {error}", path.display())))?,
        );
    }
    check_cancel(cancel)?;

    progress(0, 1, "Preparing page operations…".into());
    check_cancel(cancel)?;
    let mut control = OpControl::new()
        .with_cancel(cancel)
        .with_progress(|p| progress(p.done, p.total, "Processing pages…".into()));
    let outputs = if mode == PageMode::Merge {
        vec![pages::merge(sources, &mut control).map_err(page_error)?]
    } else {
        operate_on_document(sources.remove(0), &options, &mut control)?
    };

    // Resolve every name before publishing the first split part. Publication is
    // atomic per file. If a later part fails or is cancelled, report the files
    // already published alongside the error.
    let source = &paths[0];
    let names = (0..outputs.len())
        .map(|index| {
            let tag = if mode == PageMode::Split {
                format!("split {}", index + 1)
            } else {
                mode.preview_tag().to_owned()
            };
            match OutputTarget::tagged_next_to(source, &tag).map_err(ToolError::Output)? {
                OutputTarget::NextTo(name) => Ok(name),
                _ => unreachable!("tagged_next_to returns NextTo"),
            }
        })
        .collect::<Result<Vec<_>, ToolError>>()?;

    let total = outputs.len();
    let mut files = Vec::with_capacity(total);
    let mut incomplete = None;
    for (output, name) in outputs.into_iter().zip(names) {
        progress(files.len(), total, "Verifying and saving PDFs…".into());
        match publish(source, output, &name, cancel) {
            Ok(file) => files.push(file),
            Err(error) if files.is_empty() => return Err(error),
            Err(error) => {
                incomplete = Some(format!("Saved {} of {total} PDFs. {error}", files.len()));
                break;
            }
        }
    }
    Ok(ToolOutcome::PdfsWritten { files, incomplete })
}

fn replace_original(
    path: &Path,
    options: &PageOptions,
    preview: &PdfDocument,
    progress: &dyn Fn(usize, usize, String),
    cancel: &AtomicBool,
) -> Result<ToolOutcome, ToolError> {
    if !options.mode.can_replace() {
        return Err(ToolError::PageSelection(
            "Replace is only available for Rotate, Reorder and Delete.",
        ));
    }
    if preview.encryption().is_some() {
        return Err(page_error(PageOpError::Encrypted { source: 0 }));
    }
    if preview.has_form().map_err(ToolError::Open)? {
        return Err(ToolError::PageSelection(
            "This PDF contains a form. Save a new file instead.",
        ));
    }

    progress(0, 1, "Reading original PDF…".into());
    check_cancel(cancel)?;
    crate::doc_worker::check_pdf_size(path)
        .map_err(|error| ToolError::Io(format!("{}: {error}", path.display())))?;
    let source = BoundSource::read(path).map_err(ToolError::Output)?;
    if !preview
        .matches_source_bytes(source.bytes())
        .map_err(ToolError::Open)?
    {
        return Err(ToolError::Output(OutputError::RevisionConflict));
    }
    let ranges = selected_ranges(options, preview.sizes().len())?;
    let indices = page_indices(ranges, preview.sizes().len())?;
    let edit = match options.mode {
        PageMode::Rotate => PageEdit::Rotate(indices, options.rotation),
        PageMode::Reorder => PageEdit::Reorder(indices),
        PageMode::Delete => PageEdit::Delete(indices),
        _ => unreachable!("checked replace mode"),
    };

    let mut control = OpControl::new()
        .with_cancel(cancel)
        .with_progress(|p| progress(p.done, p.total, "Processing pages…".into()));
    let plan = prepare_replace(&source, &edit, &mut control).map_err(replace_error)?;
    let dropped = dropped_summary(plan.output().dropped);
    progress(0, 1, "Verifying and replacing original…".into());
    let published = plan.replace(&mut control).map_err(replace_error)?;
    Ok(ToolOutcome::PdfsWritten {
        files: vec![super::WrittenPdf {
            published,
            summary: "Replaced original".into(),
            dropped,
        }],
        incomplete: None,
    })
}

fn replace_error(error: ReplaceError) -> ToolError {
    match error {
        ReplaceError::PageOp(PageOpError::Cancelled) => ToolError::Cancelled,
        other => ToolError::Replace(other),
    }
}

fn publish(
    source: &Path,
    output: PageOpOutput,
    name: &str,
    cancel: &AtomicBool,
) -> Result<super::WrittenPdf, ToolError> {
    check_cancel(cancel)?;
    let published = okilum_pdf::write_output(
        source,
        &OutputTarget::NextTo(name.to_owned()),
        None,
        &output.bytes,
        output.output_check().with_cancel(cancel),
    )?;
    Ok(super::WrittenPdf {
        published,
        summary: "Saved PDF".into(),
        dropped: dropped_summary(output.dropped),
    })
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), ToolError> {
    if cancel.load(Ordering::Acquire) {
        return Err(ToolError::Cancelled);
    }
    Ok(())
}

fn page_error(error: PageOpError) -> ToolError {
    match error {
        PageOpError::Cancelled => ToolError::Cancelled,
        other => ToolError::PageOp(other),
    }
}

fn operate_on_document(
    bytes: Vec<u8>,
    options: &PageOptions,
    control: &mut OpControl<'_>,
) -> Result<Vec<PageOpOutput>, ToolError> {
    // Use the current on-disk page count to bound range expansion. An open
    // viewer may have an earlier revision of the file.
    let document = PdfDocument::open(bytes.clone(), None).map_err(|error| {
        page_error(match error {
            OpenError::NeedsPassword => PageOpError::Encrypted { source: 0 },
            error => PageOpError::Open { source: 0, error },
        })
    })?;
    if document.encryption().is_some() {
        return Err(page_error(PageOpError::Encrypted { source: 0 }));
    }
    let count = document.sizes().len();
    drop(document);
    let ranges = selected_ranges(options, count)?;
    if options.mode == PageMode::Split {
        return pages::split(bytes, &Split::Ranges(ranges), control).map_err(page_error);
    }
    let indices = page_indices(ranges, count)?;
    let output = match options.mode {
        PageMode::Extract => pages::extract(bytes, &indices, control),
        PageMode::Rotate => pages::rotate(bytes, &indices, options.rotation, control),
        PageMode::Reorder => pages::reorder(bytes, &indices, control),
        PageMode::Delete => pages::delete(bytes, &indices, control),
        PageMode::Merge | PageMode::Split => unreachable!("handled separately"),
    };
    output.map(|output| vec![output]).map_err(page_error)
}

fn selected_ranges(options: &PageOptions, count: usize) -> Result<Vec<Range<usize>>, ToolError> {
    if options.mode == PageMode::Rotate && options.selection.trim().is_empty() {
        let page = options.selected_page;
        if page >= count {
            return Err(page_error(PageOpError::PageOutOfRange {
                source: 0,
                page,
                pages: count,
            }));
        }
        return Ok(std::iter::once(page..page + 1).collect());
    }
    parse_page_ranges(&options.selection, options.mode, count)
}

fn page_indices(ranges: Vec<Range<usize>>, count: usize) -> Result<Vec<usize>, ToolError> {
    if ranges.iter().map(ExactSizeIterator::len).sum::<usize>() > count {
        return Err(ToolError::PageSelection("List each page at most once."));
    }
    Ok(ranges.into_iter().flatten().collect())
}

fn parse_page_ranges(
    selection: &str,
    mode: PageMode,
    count: usize,
) -> Result<Vec<Range<usize>>, ToolError> {
    let invalid = || {
        ToolError::PageSelection(if mode == PageMode::Reorder {
            "Enter every page number in the new order, separated by commas."
        } else {
            "Enter page numbers or ascending ranges, for example 1-2, 4."
        })
    };
    let number = |text: &str| -> Result<usize, ToolError> {
        let page = text.trim().parse::<usize>().ok().filter(|&n| n > 0);
        let page = page.ok_or_else(invalid)?;
        if page > count {
            return Err(page_error(PageOpError::PageOutOfRange {
                source: 0,
                page: page - 1,
                pages: count,
            }));
        }
        Ok(page)
    };

    selection
        .split(',')
        .map(|item| {
            let (start, end) = match item.split_once('-') {
                Some((start, end)) if mode != PageMode::Reorder => (number(start)?, number(end)?),
                _ => {
                    let page = number(item)?;
                    (page, page)
                }
            };
            if start > end {
                return Err(invalid());
            }
            Ok(start - 1..end)
        })
        .collect()
}

fn dropped_summary(dropped: Dropped) -> Option<String> {
    let Dropped {
        outlines,
        form,
        signatures,
        attachments,
        tagged,
        page_labels,
        metadata,
        xmp_metadata,
        lang,
        viewer_preferences,
        output_intents,
        internal_links,
        unmapped_links: _,
        inert_links,
    } = dropped;
    let mut items: Vec<_> = [
        (outlines, "bookmarks"),
        (form, "fillable form fields"),
        (signatures, "digital signatures"),
        (attachments, "attachments"),
        (tagged, "accessibility tags"),
        (page_labels, "custom page labels"),
        (metadata, "document metadata"),
        (xmp_metadata, "XMP metadata"),
        (lang, "document language"),
        (viewer_preferences, "viewer preferences"),
        (output_intents, "output color profiles"),
    ]
    .into_iter()
    .filter(|(dropped, _)| *dropped)
    .map(|(_, label)| label.to_owned())
    .collect();
    let links = internal_links + inert_links;
    if links > 0 {
        items.push(format!("{links} page link(s)"));
    }
    (!items.is_empty()).then(|| format!("Dropped: {}", items.join(", ")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::{run_tool, ToolId};
    use std::path::PathBuf;

    fn fixture(dir: &Path, name: &str, widths: &[f32]) -> PathBuf {
        let path = dir.join(name);
        let pages: Vec<_> = widths.iter().map(|&width| (width, 500., [1.; 3])).collect();
        std::fs::write(&path, okilum_pdf::fixture::pdf(&pages)).unwrap();
        path
    }

    fn input(source: &Path, mode: PageMode, selection: &str) -> ToolInput {
        ToolInput {
            tool: ToolId::PageOps,
            source_path: Some(source.to_owned()),
            all_paths: vec![],
            password: None,
            form: Default::default(),
            create: Default::default(),
            write_images_to_folder: false,
            page_options: PageOptions {
                mode,
                selection: selection.into(),
                ..PageOptions::default()
            },
        }
    }

    fn read_outputs(input: ToolInput) -> Vec<super::super::WrittenPdf> {
        let result = run_tool(input, &|_, _, _| {}, &AtomicBool::new(false)).unwrap();
        let ToolOutcome::PdfsWritten {
            files,
            incomplete: None,
        } = result
        else {
            panic!("expected all files, got {result:?}");
        };
        files
    }

    fn reopen(path: &Path) -> PdfDocument {
        PdfDocument::open(std::fs::read(path).unwrap(), None).unwrap()
    }

    fn widths(document: &PdfDocument) -> Vec<f32> {
        document.sizes().iter().map(|size| size.width).collect()
    }

    #[test]
    fn merge_uses_sidebar_order_and_keeps_existing_files() {
        let dir = tempfile::tempdir().unwrap();
        let first = fixture(dir.path(), "First.pdf", &[300., 310.]);
        let second = fixture(dir.path(), "Second.pdf", &[400., 410.]);
        let existing = fixture(dir.path(), "First (merged).pdf", &[250.]);
        let original_first = std::fs::read(&first).unwrap();
        let original_second = std::fs::read(&second).unwrap();
        let original_existing = std::fs::read(&existing).unwrap();
        let mut job = input(&second, PageMode::Merge, "");
        job.all_paths = vec![first.clone(), second.clone()];
        let files = read_outputs(job);
        let output = &files[0].published.path;
        assert_eq!(output, &dir.path().join("First (merged) 2.pdf"));
        assert_eq!(widths(&reopen(output)), [300., 310., 400., 410.]);
        for (path, original) in [
            (first, original_first),
            (second, original_second),
            (existing, original_existing),
        ] {
            assert_eq!(std::fs::read(path).unwrap(), original);
        }
    }

    #[test]
    fn extract_split_reorder_and_delete_use_one_based_pages() {
        let dir = tempfile::tempdir().unwrap();
        let path = fixture(dir.path(), "Pages.pdf", &[300., 310., 320., 330.]);
        for (mode, selection, expected) in [
            (PageMode::Extract, "1-2, 4", vec![vec![300., 310., 330.]]),
            (
                PageMode::Split,
                "1-2, 4",
                vec![vec![300., 310.], vec![330.]],
            ),
            (
                PageMode::Reorder,
                "4, 1, 2, 3",
                vec![vec![330., 300., 310., 320.]],
            ),
            (PageMode::Delete, "2-3", vec![vec![300., 330.]]),
        ] {
            let files = read_outputs(input(&path, mode, selection));
            let actual: Vec<_> = files
                .iter()
                .map(|file| widths(&reopen(&file.published.path)))
                .collect();
            assert_eq!(actual, expected, "{mode:?}");
        }

        for (mode, selection) in [
            (PageMode::Extract, "0"),
            (PageMode::Split, "3-2"),
            (PageMode::Delete, "1-4"),
            (PageMode::Extract, "1-999999999"),
            (PageMode::Reorder, "1-4"),
            (PageMode::Reorder, "1,2,3,3"),
        ] {
            assert!(matches!(
                run_tool(
                    input(&path, mode, selection),
                    &|_, _, _| {},
                    &AtomicBool::new(false)
                ),
                Err(ToolError::PageOp(_) | ToolError::PageSelection(_)),
            ));
        }
    }

    #[test]
    fn rotate_applies_the_angle_to_the_selected_page_or_range() {
        let dir = tempfile::tempdir().unwrap();
        let path = fixture(dir.path(), "Pages.pdf", &[300., 310., 320.]);
        for (selection, turn, expected) in [
            ("", Rotation::Clockwise90, [0, 90, 0]),
            ("1-2", Rotation::Rotate180, [180, 180, 0]),
            ("2-3", Rotation::CounterClockwise90, [0, 270, 270]),
        ] {
            let mut job = input(&path, PageMode::Rotate, selection);
            job.page_options.selected_page = 1;
            job.page_options.rotation = turn;
            let files = read_outputs(job);
            let document = reopen(&files[0].published.path);
            for (index, angle) in expected.into_iter().enumerate() {
                assert_eq!(document.page_rotation(index), Some(angle));
            }
        }
    }

    fn replace_input(source: &Path, mode: PageMode, selection: &str) -> ToolInput {
        let mut job = input(source, mode, selection);
        job.page_options.replace_original = Some(Arc::new(reopen(source)));
        job
    }

    #[test]
    fn replace_uses_page_edits_and_retains_the_exact_original() {
        for (mode, selection, expected) in [
            (PageMode::Delete, "1", vec![310.]),
            (PageMode::Reorder, "2,1", vec![310., 300.]),
            (PageMode::Rotate, "1", vec![500., 310.]),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = fixture(dir.path(), "Original.pdf", &[300., 310.]);
            let original = std::fs::read(&path).unwrap();
            let files = read_outputs(replace_input(&path, mode, selection));
            let published = &files[0].published;
            assert_eq!(published.path, path);
            assert_eq!(widths(&reopen(&path)), expected, "{mode:?}");
            if mode == PageMode::Rotate {
                assert_eq!(reopen(&path).page_rotation(0), Some(90));
            }
            let backup = published.displaced_backup.as_ref().unwrap();
            assert_eq!(std::fs::read(backup).unwrap(), original);
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
        }
    }

    #[test]
    fn replace_refuses_unsupported_modes_and_invalid_selection_without_writing() {
        let dir = tempfile::tempdir().unwrap();
        let path = fixture(dir.path(), "Original.pdf", &[300., 310.]);
        let original = std::fs::read(&path).unwrap();
        for (mode, selection) in [
            (PageMode::Merge, ""),
            (PageMode::Split, "1,2"),
            (PageMode::Extract, "1"),
            (PageMode::Delete, "1-2"),
        ] {
            let result = run_tool(
                replace_input(&path, mode, selection),
                &|_, _, _| {},
                &AtomicBool::new(false),
            );
            if mode == PageMode::Delete {
                assert!(matches!(
                    result,
                    Err(ToolError::Replace(ReplaceError::PageOp(_)))
                ));
            } else {
                assert!(matches!(result, Err(ToolError::PageSelection(_))));
            }
            assert_eq!(std::fs::read(&path).unwrap(), original);
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        }
    }

    #[test]
    fn replace_cancellation_after_preparation_keeps_the_original() {
        let dir = tempfile::tempdir().unwrap();
        let path = fixture(dir.path(), "Original.pdf", &[300., 310.]);
        let original = std::fs::read(&path).unwrap();
        let cancel = AtomicBool::new(false);
        let result = run_tool(
            replace_input(&path, PageMode::Delete, "1"),
            &|_, _, message| {
                if message == "Verifying and replacing original…" {
                    cancel.store(true, Ordering::Release);
                }
            },
            &cancel,
        );
        assert!(cancel.load(Ordering::Acquire));
        assert!(matches!(result, Err(ToolError::Cancelled)), "{result:?}");
        assert_eq!(std::fs::read(&path).unwrap(), original);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn replace_preserves_a_revision_newer_than_the_preview() {
        let dir = tempfile::tempdir().unwrap();
        let path = fixture(dir.path(), "Original.pdf", &[300., 310.]);
        let job = replace_input(&path, PageMode::Delete, "1");
        fixture(dir.path(), "Original.pdf", &[400., 410.]);
        let current = std::fs::read(&path).unwrap();
        let result = run_tool(job, &|_, _, _| {}, &AtomicBool::new(false));
        assert!(matches!(
            result,
            Err(ToolError::Output(OutputError::RevisionConflict))
        ));
        assert_eq!(std::fs::read(&path).unwrap(), current);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn cancel_after_core_progress_leaves_no_output() {
        let dir = tempfile::tempdir().unwrap();
        let first = fixture(dir.path(), "First.pdf", &[300., 310.]);
        let second = fixture(dir.path(), "Second.pdf", &[400., 410.]);
        let mut job = input(&first, PageMode::Merge, "");
        job.all_paths = vec![first, second];
        let cancel = AtomicBool::new(false);
        let result = run_tool(
            job,
            &|done, total, message| {
                if message == "Processing pages…" && done > 0 {
                    assert_eq!(total, 4);
                    cancel.store(true, Ordering::Release);
                }
            },
            &cancel,
        );
        assert!(cancel.load(Ordering::Acquire));
        assert!(matches!(result, Err(ToolError::Cancelled)), "{result:?}");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn cancel_between_split_publications_reports_the_file_already_saved() {
        let dir = tempfile::tempdir().unwrap();
        let path = fixture(dir.path(), "Split.pdf", &[300., 310.]);
        let cancel = AtomicBool::new(false);
        let result = run_tool(
            input(&path, PageMode::Split, "1, 2"),
            &|done, total, message| {
                if message == "Verifying and saving PDFs…" && done == 1 {
                    assert_eq!(total, 2);
                    cancel.store(true, Ordering::Release);
                }
            },
            &cancel,
        )
        .unwrap();
        let ToolOutcome::PdfsWritten {
            files,
            incomplete: Some(message),
        } = result
        else {
            panic!("expected a partial result, got {result:?}");
        };
        assert_eq!(message, "Saved 1 of 2 PDFs. Operation cancelled.");
        assert_eq!(
            files[0].published.path,
            dir.path().join("Split (split 1).pdf")
        );
        assert!(files[0].published.path.is_file());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn encrypted_inputs_prompt_for_unlock_even_with_a_viewer_password() {
        let dir = tempfile::tempdir().unwrap();
        let plain = fixture(dir.path(), "Plain.pdf", &[300.]);
        let locked = dir.path().join("Locked.pdf");
        std::fs::write(
            &locked,
            include_bytes!("../../../okilum-shell/tests/fixtures/pdf/locked.pdf"),
        )
        .unwrap();

        for (mode, source) in [(PageMode::Merge, 1), (PageMode::Rotate, 0)] {
            let mut job = input(&locked, mode, "");
            job.all_paths = vec![plain.clone(), locked.clone()];
            job.password = Some(okilum_pdf::SecretString::from("okilum"));
            let error = run_tool(job, &|_, _, _| {}, &AtomicBool::new(false)).unwrap_err();
            assert!(
                matches!(error, ToolError::PageOp(PageOpError::Encrypted { source: actual }) if actual == source)
            );
            assert!(error.to_string().contains("Run Unlock first"));
        }
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn result_reports_dropped_bookmarks_and_form_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Structure.pdf");
        std::fs::write(&path, okilum_pdf::fixture::structure()).unwrap();
        let files = read_outputs(input(&path, PageMode::Extract, "1"));
        let summary = files[0].dropped.as_deref().unwrap();
        assert!(summary.contains("bookmarks"), "{summary}");
        assert!(summary.contains("fillable form fields"), "{summary}");
    }
}
