use super::{Progress, ToolError, ToolInput, ToolOutcome};
use okilum_pdf::ops::create::{
    create_pdf_with_progress, CreateError, ImageSource, PageFit, PageSource,
};
use okilum_pdf::{write_output, OutputCheck, OutputTarget, PageSize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

const OUTPUT_NAME: &str = "Images.pdf";
const MARGIN: f32 = 18.;

#[derive(Clone, Copy)]
pub enum Paper {
    A4,
    Letter,
}

impl Paper {
    pub fn label(self) -> &'static str {
        match self {
            Self::A4 => "A4",
            Self::Letter => "Letter",
        }
    }

    fn size(self) -> PageSize {
        match self {
            Self::A4 => PageSize {
                width: 210. * 72. / 25.4,
                height: 297. * 72. / 25.4,
            },
            Self::Letter => PageSize {
                width: 612.,
                height: 792.,
            },
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum ImageFit {
    #[default]
    Original,
    A4,
    Letter,
}

impl ImageFit {
    pub const ALL: [Self; 3] = [Self::Original, Self::A4, Self::Letter];

    pub fn label(self) -> &'static str {
        match self {
            Self::Original => "Original size",
            Self::A4 => "A4",
            Self::Letter => "Letter",
        }
    }

    fn layout(self) -> PageFit {
        match self {
            Self::Original => PageFit::OriginalSize { margin: MARGIN },
            Self::A4 => PageFit::A4 { margin: MARGIN },
            Self::Letter => PageFit::Letter { margin: MARGIN },
        }
    }
}

#[derive(Clone)]
pub enum QueuedPage {
    Image(PathBuf),
    Blank(Paper),
}

#[derive(Clone, Default)]
pub struct CreateRequest {
    pub pages: Vec<QueuedPage>,
    pub fit: ImageFit,
    pub output_folder: Option<PathBuf>,
}

impl CreateRequest {
    pub fn output_anchor(&self, active_pdf: Option<&Path>) -> Option<PathBuf> {
        self.pages
            .iter()
            .find_map(|page| match page {
                QueuedPage::Image(path) => Some(path.clone()),
                QueuedPage::Blank(_) => None,
            })
            .or_else(|| active_pdf.map(Path::to_path_buf))
            // NextTo uses only the anchor's parent.
            .or_else(|| self.output_folder.as_ref().map(|dir| dir.join(OUTPUT_NAME)))
    }
}

pub fn is_image_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            ["jpg", "jpeg", "png", "webp"]
                .iter()
                .any(|supported| ext.eq_ignore_ascii_case(supported))
        })
}

pub fn output_target() -> OutputTarget {
    OutputTarget::NextTo(OUTPUT_NAME.into())
}

pub fn run(
    input: ToolInput,
    progress: &Progress<'_>,
    cancel: &AtomicBool,
) -> Result<ToolOutcome, ToolError> {
    let request = input.create;
    let count = request.pages.len();
    if count == 0 {
        return Err(ToolError::Create(CreateError::Empty));
    }
    let anchor = request
        .output_anchor(input.source_path.as_deref())
        .ok_or_else(|| ToolError::Io("Choose an output folder for the new PDF.".into()))?;
    let total = count + 1;
    progress(0, total, "Preparing pages…".into());
    let mut images = Vec::with_capacity(count);
    for page in &request.pages {
        check_cancel(cancel)?;
        let image = match page {
            QueuedPage::Image(path) => std::fs::read(path).map_err(|error| {
                ToolError::Io(format!("Could not read {}: {error}", path.display()))
            })?,
            QueuedPage::Blank(_) => Vec::new(),
        };
        images.push(image);
    }
    let fit = request.fit.layout();
    let pages: Vec<_> = request
        .pages
        .iter()
        .zip(&images)
        .map(|(page, bytes)| match page {
            QueuedPage::Image(_) => PageSource::Image(ImageSource(bytes), fit),
            QueuedPage::Blank(paper) => PageSource::Blank(paper.size()),
        })
        .collect();
    let bytes = create_pdf_with_progress(&pages, cancel, |done, _| {
        progress(done, total, "Creating pages…".into());
    })
    .map_err(|error| match error {
        CreateError::Cancelled => ToolError::Cancelled,
        other => ToolError::Create(other),
    })?;
    progress(count, total, "Verifying output…".into());
    check_cancel(cancel)?;

    // The writer removes its staged file if verification rejects it.
    let mut cancelled_before_publish = false;
    let check = OutputCheck::new()
        .expected_pages(count)
        .with_post_condition(|_| {
            cancelled_before_publish = cancel.load(Ordering::Acquire);
            if cancelled_before_publish {
                Err("Operation cancelled.".into())
            } else {
                Ok(())
            }
        });
    let result = write_output(&anchor, &output_target(), None, &bytes, check);
    let published = result.map_err(|error| {
        if cancelled_before_publish {
            ToolError::Cancelled
        } else {
            ToolError::Output(error)
        }
    })?;
    progress(total, total, "PDF created".into());
    Ok(ToolOutcome::PdfWritten {
        published,
        summary: "PDF created".into(),
    })
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), ToolError> {
    if cancel.load(Ordering::Acquire) {
        Err(ToolError::Cancelled)
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::{run_tool, ToolId};
    use image::{codecs::png::PngEncoder, ExtendedColorType, ImageEncoder};
    use okilum_pdf::PdfDocument;

    fn input(dir: &Path) -> ToolInput {
        let image = dir.join("Color.png");
        let mut bytes = Vec::new();
        PngEncoder::new(&mut bytes)
            .write_image(
                &[240, 96, 64].repeat(20 * 30),
                20,
                30,
                ExtendedColorType::Rgb8,
            )
            .unwrap();
        std::fs::write(&image, bytes).unwrap();
        ToolInput {
            tool: ToolId::CreateFromImages,
            source_path: None,
            all_paths: vec![],
            page_options: Default::default(),
            password: None,
            form: Default::default(),
            create: CreateRequest {
                pages: vec![QueuedPage::Blank(Paper::Letter), QueuedPage::Image(image)],
                ..Default::default()
            },
            write_images_to_folder: false,
        }
    }

    #[test]
    fn mixed_pages_keep_order_and_publish_next_to_the_image_without_overwriting() {
        let dir = tempfile::tempdir().unwrap();
        let existing = dir.path().join(OUTPUT_NAME);
        std::fs::write(&existing, b"original").unwrap();
        let result = run_tool(input(dir.path()), &|_, _, _| {}, &AtomicBool::new(false)).unwrap();
        let ToolOutcome::PdfWritten { published, .. } = result else {
            panic!("expected PDF output");
        };
        assert_eq!(published.path, dir.path().join("Images 2.pdf"));
        assert_eq!(published.pages, 2);
        assert_eq!(std::fs::read(existing).unwrap(), b"original");

        let pdf = PdfDocument::open(std::fs::read(published.path).unwrap(), None).unwrap();
        assert_eq!(
            pdf.sizes(),
            &[
                Paper::Letter.size(),
                PageSize {
                    width: 56.,
                    height: 66.
                }
            ]
        );
    }

    #[test]
    fn cancellation_after_creating_a_page_leaves_no_output() {
        let dir = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);
        let result = run_tool(
            input(dir.path()),
            &|done, _, _| {
                if done == 1 {
                    cancel.store(true, Ordering::Release);
                }
            },
            &cancel,
        );
        assert!(matches!(result, Err(ToolError::Cancelled)), "{result:?}");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
