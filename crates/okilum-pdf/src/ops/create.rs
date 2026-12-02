//! In-memory PDF creation. Publish the returned bytes with [`crate::write_output`].

use crate::{with_engine, OpenError, PageSize, MAX_IMAGE_PIXELS};
use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader};
use pdfium_render::prelude::{
    PdfDocument, PdfPageImageObject, PdfPageObjectsCommon, PdfPagePaperSize, PdfPoints, PdfiumError,
};
use std::io::Cursor;
use std::sync::atomic::{AtomicBool, Ordering};

/// How an image fits its page, with a uniform margin on all four sides.
/// All margins are in PDF points (1/72 inch).
#[derive(Debug, Clone, Copy)]
pub enum PageFit {
    /// One point per source pixel, ignoring embedded print resolution.
    OriginalSize { margin: f32 },
    /// Center and scale proportionally to fit portrait ISO A4.
    A4 { margin: f32 },
    /// Center and scale proportionally to fit portrait US Letter.
    Letter { margin: f32 },
}

/// Encoded JPEG, PNG, or WebP bytes. The format is detected from the bytes.
#[derive(Debug, Clone, Copy)]
pub struct ImageSource<'a>(pub &'a [u8]);

/// An input page. The output preserves the order of the supplied pages.
#[derive(Debug, Clone, Copy)]
pub enum PageSource<'a> {
    Image(ImageSource<'a>, PageFit),
    /// A blank page with an explicit width and height in PDF points.
    Blank(PageSize),
}

#[derive(Debug)]
pub enum CreateError {
    Empty,
    InvalidLayout {
        page: usize,
    },
    UnsupportedImage {
        page: usize,
    },
    UnreadableImage {
        page: usize,
    },
    ImageTooLarge {
        page: usize,
        width: u32,
        height: u32,
    },
    Cancelled,
    Engine(OpenError),
    Pdfium(PdfiumError),
}

impl std::fmt::Display for CreateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => f.write_str("provide at least one page"),
            Self::InvalidLayout { page } => write!(f, "invalid layout for page {}", page + 1),
            Self::UnsupportedImage { page } => {
                write!(f, "page {} requires a JPEG, PNG or WebP image", page + 1)
            }
            Self::UnreadableImage { page } => {
                write!(f, "could not read image on page {}", page + 1)
            }
            Self::ImageTooLarge {
                page,
                width,
                height,
            } => {
                write!(
                    f,
                    "image on page {} is too large ({width} × {height})",
                    page + 1
                )
            }
            Self::Cancelled => f.write_str("PDF creation cancelled"),
            Self::Engine(error) => write!(f, "PDFium engine unavailable: {error:?}"),
            Self::Pdfium(error) => write!(f, "PDFium could not create the PDF: {error}"),
        }
    }
}

impl std::error::Error for CreateError {}

impl From<PdfiumError> for CreateError {
    fn from(error: PdfiumError) -> Self {
        Self::Pdfium(error)
    }
}

/// Create one PDF page per image using the same fit.
pub fn from_images(images: &[ImageSource<'_>], fit: PageFit) -> Result<Vec<u8>, CreateError> {
    let pages: Vec<_> = images
        .iter()
        .map(|&image| PageSource::Image(image, fit))
        .collect();
    create_pdf(&pages)
}

/// Create a PDF from images and blank pages, without filesystem access.
pub fn create_pdf(pages: &[PageSource<'_>]) -> Result<Vec<u8>, CreateError> {
    create_pdf_with_progress(pages, &AtomicBool::new(false), |_, _| {})
}

/// Create a PDF, checking cancellation between pages and before returning bytes.
/// The callback runs on the PDFium thread after each completed page. It receives
/// (completed, total) and must return promptly without calling the PDF engine.
pub fn create_pdf_with_progress(
    pages: &[PageSource<'_>],
    cancelled: &AtomicBool,
    mut progress: impl FnMut(usize, usize) + Send,
) -> Result<Vec<u8>, CreateError> {
    if pages.is_empty() {
        return Err(CreateError::Empty);
    }
    let check_cancel = || {
        if cancelled.load(Ordering::Relaxed) {
            Err(CreateError::Cancelled)
        } else {
            Ok(())
        }
    };
    check_cancel()?;
    with_engine(|engine| {
        let mut document = engine.pdfium().create_new_pdf()?;
        for (index, &source) in pages.iter().enumerate() {
            check_cancel()?;
            match source {
                PageSource::Image(image, fit) => append_image(&mut document, image, fit, index)?,
                PageSource::Blank(size) => {
                    document
                        .pages_mut()
                        .create_page_at_end(paper(size, index)?)?;
                }
            }
            progress(index + 1, pages.len());
        }
        check_cancel()?;
        let bytes = document.save_to_bytes()?;
        check_cancel()?;
        Ok(bytes)
    })
    .map_err(CreateError::Engine)?
}

fn append_image(
    document: &mut PdfDocument<'_>,
    ImageSource(bytes): ImageSource<'_>,
    fit: PageFit,
    index: usize,
) -> Result<(), CreateError> {
    let unreadable = || CreateError::UnreadableImage { page: index };
    let format = match image::guess_format(bytes) {
        Ok(format @ (ImageFormat::Jpeg | ImageFormat::Png | ImageFormat::WebP)) => format,
        _ => return Err(CreateError::UnsupportedImage { page: index }),
    };
    let mut decoder = ImageReader::with_format(Cursor::new(bytes), format)
        .into_decoder()
        .map_err(|_| unreadable())?;
    let (width, height) = decoder.dimensions();
    if width == 0 || height == 0 {
        return Err(unreadable());
    }
    if u64::from(width) * u64::from(height) > MAX_IMAGE_PIXELS {
        return Err(CreateError::ImageTooLarge {
            page: index,
            width,
            height,
        });
    }
    let orientation = decoder.orientation().map_err(|_| unreadable())?;
    let (width, height) = match orientation {
        Orientation::Rotate90
        | Orientation::Rotate270
        | Orientation::Rotate90FlipH
        | Orientation::Rotate270FlipH => (height, width),
        _ => (width, height),
    };
    let (size, width, height) = fit_image(fit, width as f32, height as f32, index)?;
    let mut page = document
        .pages_mut()
        .create_page_at_end(paper(size, index)?)?;
    let (mut object, placement_orientation) = if format == ImageFormat::Jpeg {
        let object = PdfPageImageObject::new_from_jpeg_reader(document, Cursor::new(bytes))
            .map_err(|_| unreadable())?;
        (object, orientation)
    } else {
        let mut decoded = DynamicImage::from_decoder(decoder).map_err(|_| unreadable())?;
        decoded.apply_orientation(orientation);
        (
            PdfPageImageObject::new(document, &decoded)?,
            Orientation::NoTransforms,
        )
    };
    let [a, b, c, d, e, f] = orientation_matrix(placement_orientation);
    object.transform(
        a * width,
        b * height,
        c * width,
        d * height,
        e * width + (size.width - width) / 2.,
        f * height + (size.height - height) / 2.,
    )?;
    page.objects_mut().add_image_object(object)?;
    Ok(())
}

// PDF image space is a unit square with Y pointing up. Include translation so
// the oriented square still occupies [0, 1] on both axes before scaling.
fn orientation_matrix(orientation: Orientation) -> [f32; 6] {
    match orientation {
        Orientation::NoTransforms => [1., 0., 0., 1., 0., 0.],
        Orientation::FlipHorizontal => [-1., 0., 0., 1., 1., 0.],
        Orientation::Rotate180 => [-1., 0., 0., -1., 1., 1.],
        Orientation::FlipVertical => [1., 0., 0., -1., 0., 1.],
        Orientation::Rotate90FlipH => [0., -1., -1., 0., 1., 1.],
        Orientation::Rotate90 => [0., -1., 1., 0., 0., 1.],
        Orientation::Rotate270FlipH => [0., 1., 1., 0., 0., 0.],
        Orientation::Rotate270 => [0., 1., -1., 0., 1., 0.],
    }
}

fn fit_image(
    fit: PageFit,
    width: f32,
    height: f32,
    index: usize,
) -> Result<(PageSize, f32, f32), CreateError> {
    let (size, margin) = match fit {
        PageFit::OriginalSize { margin } => (
            PageSize {
                width: width + 2. * margin,
                height: height + 2. * margin,
            },
            margin,
        ),
        PageFit::A4 { margin } => (
            PageSize {
                width: 210. * 72. / 25.4,
                height: 297. * 72. / 25.4,
            },
            margin,
        ),
        PageFit::Letter { margin } => (
            PageSize {
                width: 612.,
                height: 792.,
            },
            margin,
        ),
    };
    let available_width = size.width - 2. * margin;
    let available_height = size.height - 2. * margin;
    if !margin.is_finite() || margin < 0. || available_width <= 0. || available_height <= 0. {
        return Err(CreateError::InvalidLayout { page: index });
    }
    let scale = (available_width / width).min(available_height / height);
    Ok((size, width * scale, height * scale))
}

fn paper(size: PageSize, index: usize) -> Result<PdfPagePaperSize, CreateError> {
    if !size.width.is_finite() || !size.height.is_finite() || size.width <= 0. || size.height <= 0.
    {
        return Err(CreateError::InvalidLayout { page: index });
    }
    Ok(PdfPagePaperSize::new_custom(
        PdfPoints::new(size.width),
        PdfPoints::new(size.height),
    ))
}

#[cfg(test)]
#[path = "create_tests.rs"]
mod tests;
