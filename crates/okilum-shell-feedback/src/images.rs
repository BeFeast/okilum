//! Multi-image feedback attachments (#3801): up to 6 images, labelled grid PNG
//! composition within the 8 MiB intake ceiling, and BGRA thumbnails for GPUI.
use crate::model::{image_bytes, image_file, MAX_IMAGE};
use anyhow::{ensure, Context, Result};
use image::{imageops::FilterType, DynamicImage, GenericImageView, ImageFormat, Rgba, RgbaImage};
use std::{io::Cursor, path::Path, sync::Arc};

/// Maximum number of images in a single feedback report.
pub const MAX_IMAGES: usize = 6;

const THUMB_MAX_W: u32 = 180;
const THUMB_MAX_H: u32 = 120;
const PREVIEW_MAX_W: u32 = 640;
const PREVIEW_MAX_H: u32 = 280;

const CELL_MIN_W: u32 = 140;
const CELL_MIN_H: u32 = 100;
const CELL_MAX_W: u32 = 960;
const CELL_MAX_H: u32 = 640;
const HEADER_H: u32 = 26;
const PAD: u32 = 12;

/// One normalized PNG attachment and its BGRA thumbnail for GPUI `RenderImage`.
#[derive(Clone, Debug)]
pub struct AttachedImage {
    pub png: Arc<Vec<u8>>,
    pub thumb_bgra: RgbaImage,
    pub width: u32,
    pub height: u32,
}

/// The exact PNG payload that will be uploaded as the `screenshot` multipart
/// field, together with its BGRA preview for GPUI `RenderImage`.
#[derive(Clone, Debug)]
pub struct ComposedUpload {
    pub png: Arc<Vec<u8>>,
    pub preview_bgra: RgbaImage,
}

fn to_bgra_preview(image: &DynamicImage, max_w: u32, max_h: u32) -> RgbaImage {
    let mut preview = image
        .thumbnail(
            image.width().min(max_w).max(1),
            image.height().min(max_h).max(1),
        )
        .into_rgba8();
    for pixel in preview.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    preview
}

/// Normalize user-supplied image bytes (PNG/JPEG, or clipboard BMP) into an
/// `AttachedImage`.
pub fn decode_attached_image(bytes: &[u8], clipboard: bool) -> Result<AttachedImage> {
    let (png, _) = image_bytes(bytes, clipboard)?;
    let decoded = image::load_from_memory(&png).context("Decode normalized screenshot PNG")?;
    let (width, height) = decoded.dimensions();
    let thumb_bgra = to_bgra_preview(&decoded, THUMB_MAX_W, THUMB_MAX_H);
    Ok(AttachedImage {
        png,
        thumb_bgra,
        width,
        height,
    })
}

/// Read and normalize a user-selected image file into an `AttachedImage`.
pub fn decode_attached_file(path: &Path) -> Result<AttachedImage> {
    let (png, _) = image_file(path)?;
    let decoded = image::load_from_memory(&png).context("Decode normalized screenshot PNG")?;
    let (width, height) = decoded.dimensions();
    let thumb_bgra = to_bgra_preview(&decoded, THUMB_MAX_W, THUMB_MAX_H);
    Ok(AttachedImage {
        png,
        thumb_bgra,
        width,
        height,
    })
}

/// Restore already-normalized PNG bytes from a saved draft without re-encoding.
pub fn decode_saved_png(bytes: Vec<u8>) -> Result<AttachedImage> {
    ensure!(
        !bytes.is_empty() && bytes.len() <= MAX_IMAGE,
        "Saved screenshot exceeds its size limit."
    );
    let decoded = image::load_from_memory(&bytes).context("Decode saved screenshot PNG")?;
    let (width, height) = decoded.dimensions();
    let thumb_bgra = to_bgra_preview(&decoded, THUMB_MAX_W, THUMB_MAX_H);
    Ok(AttachedImage {
        png: Arc::new(bytes),
        thumb_bgra,
        width,
        height,
    })
}

/// Input source for attaching one image to the strip.
pub enum RawImageInput {
    File(std::path::PathBuf),
    Bytes { bytes: Vec<u8>, clipboard: bool },
}

/// Decode one or more new images, append to `existing`, compose the upload PNG,
/// and enforce `limits`.
pub fn append_and_compose(
    mut existing: Vec<AttachedImage>,
    inputs: Vec<RawImageInput>,
    limits: crate::model::Limits,
) -> Result<(Vec<AttachedImage>, Option<ComposedUpload>)> {
    ensure!(
        existing.len() + inputs.len() <= MAX_IMAGES,
        "A report can include at most {MAX_IMAGES} images. Remove one before adding another."
    );
    for input in inputs {
        let image = match input {
            RawImageInput::File(path) => decode_attached_file(&path)?,
            RawImageInput::Bytes { bytes, clipboard } => decode_attached_image(&bytes, clipboard)?,
        };
        existing.push(image);
    }
    let composed = compose_upload(&existing, limits.screenshot_bytes as usize)?;
    limits.check_sizes(composed.as_ref().map(|c| c.png.len() as u64), None, None)?;
    Ok((existing, composed))
}

/// Remove image at `index` from `existing` and recompose the remaining upload PNG.
pub fn remove_and_recompose(
    mut existing: Vec<AttachedImage>,
    index: usize,
    max_bytes: usize,
) -> Result<(Vec<AttachedImage>, Option<ComposedUpload>)> {
    if index < existing.len() {
        existing.remove(index);
    }
    let composed = compose_upload(&existing, max_bytes)?;
    Ok((existing, composed))
}

/// Compose 0..=6 attached images into the single `screenshot` PNG payload
/// accepted by pomoi. A single image is passed through byte-for-byte unchanged;
/// 2..=6 images are laid out in a labelled 2-column grid (`#1`..`#6`) and
/// scaled down if needed to stay within `max_bytes`.
pub fn compose_upload(
    images: &[AttachedImage],
    max_bytes: usize,
) -> Result<Option<ComposedUpload>> {
    ensure!(
        images.len() <= MAX_IMAGES,
        "A report can include at most {MAX_IMAGES} images."
    );
    let cap = max_bytes.min(MAX_IMAGE);
    match images {
        [] => Ok(None),
        [single] => {
            ensure!(
                single.png.len() <= cap,
                "Screenshot is {} bytes; the configured limit is {cap} bytes.",
                single.png.len()
            );
            let decoded =
                image::load_from_memory(&single.png).context("Decode attached screenshot")?;
            let preview_bgra = to_bgra_preview(&decoded, PREVIEW_MAX_W, PREVIEW_MAX_H);
            Ok(Some(ComposedUpload {
                png: single.png.clone(),
                preview_bgra,
            }))
        }
        many => {
            let decoded: Vec<DynamicImage> = many
                .iter()
                .map(|img| {
                    image::load_from_memory(&img.png).context("Decode attached image for grid")
                })
                .collect::<Result<Vec<_>>>()?;
            let max_w = decoded
                .iter()
                .map(|d| d.width())
                .max()
                .unwrap_or(CELL_MIN_W);
            let max_h = decoded
                .iter()
                .map(|d| d.height())
                .max()
                .unwrap_or(CELL_MIN_H);
            let mut cell_w = max_w.clamp(CELL_MIN_W, CELL_MAX_W);
            let mut cell_h = max_h.clamp(CELL_MIN_H, CELL_MAX_H);

            for attempt in 0..8 {
                let canvas = render_labelled_grid(&decoded, cell_w, cell_h);
                let mut png = Cursor::new(Vec::new());
                DynamicImage::ImageRgba8(canvas.clone()).write_to(&mut png, ImageFormat::Png)?;
                let png_bytes = png.into_inner();
                if png_bytes.len() <= cap {
                    let preview_bgra = to_bgra_preview(
                        &DynamicImage::ImageRgba8(canvas),
                        PREVIEW_MAX_W,
                        PREVIEW_MAX_H,
                    );
                    return Ok(Some(ComposedUpload {
                        png: Arc::new(png_bytes),
                        preview_bgra,
                    }));
                }
                if attempt == 7 || (cell_w <= 80 && cell_h <= 60) {
                    anyhow::bail!(
                        "Combined image exceeds {} bytes after compression. Remove an image or choose smaller screenshots.",
                        cap
                    );
                }
                cell_w = ((cell_w * 3) / 4).max(80);
                cell_h = ((cell_h * 3) / 4).max(60);
            }
            unreachable!()
        }
    }
}

fn render_labelled_grid(images: &[DynamicImage], cell_w: u32, cell_h: u32) -> RgbaImage {
    let cols = 2u32;
    let rows = (images.len() as u32).div_ceil(cols);
    let tile_w = cell_w + 2;
    let tile_h = HEADER_H + cell_h + 2;
    let canvas_w = PAD + cols * tile_w + (cols.saturating_sub(1)) * PAD + PAD;
    let canvas_h = PAD + rows * tile_h + (rows.saturating_sub(1)) * PAD + PAD;

    let bg = Rgba([244, 244, 245, 255]);
    let tile_bg = Rgba([255, 255, 255, 255]);
    let border = Rgba([212, 212, 216, 255]);
    let header_bg = Rgba([24, 24, 27, 255]);
    let label_fg = Rgba([255, 255, 255, 255]);

    let mut canvas = RgbaImage::from_pixel(canvas_w, canvas_h, bg);

    for (index, img) in images.iter().enumerate() {
        let col = (index as u32) % cols;
        let row = (index as u32) / cols;
        let ox = PAD + col * (tile_w + PAD);
        let oy = PAD + row * (tile_h + PAD);

        // Border rectangle.
        fill_rect(&mut canvas, ox, oy, tile_w, tile_h, border);
        // Inner tile background.
        fill_rect(
            &mut canvas,
            ox + 1,
            oy + 1,
            cell_w,
            HEADER_H + cell_h,
            tile_bg,
        );
        // Header bar.
        fill_rect(&mut canvas, ox + 1, oy + 1, cell_w, HEADER_H, header_bg);
        // Crisp bitmap label `#1`..`#6`.
        let label = format!("#{}", index + 1);
        draw_text(&mut canvas, ox + 10, oy + 7, &label, 2, label_fg);

        // Fit image inside (cell_w, cell_h) preserving aspect ratio.
        let (src_w, src_h) = img.dimensions();
        let (dst_w, dst_h) = fit_within(src_w, src_h, cell_w, cell_h);
        let resized = if dst_w == src_w && dst_h == src_h {
            img.to_rgba8()
        } else {
            img.resize_exact(dst_w, dst_h, FilterType::Triangle)
                .into_rgba8()
        };
        let dx = ox + 1 + (cell_w - dst_w) / 2;
        let dy = oy + 1 + HEADER_H + (cell_h - dst_h) / 2;
        image::imageops::overlay(&mut canvas, &resized, dx as i64, dy as i64);
    }

    canvas
}

fn fit_within(src_w: u32, src_h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    if src_w == 0 || src_h == 0 {
        return (1, 1);
    }
    if src_w <= max_w && src_h <= max_h {
        return (src_w, src_h);
    }
    let scale_w = max_w as f64 / src_w as f64;
    let scale_h = max_h as f64 / src_h as f64;
    let scale = scale_w.min(scale_h);
    (
        ((src_w as f64 * scale).round() as u32).clamp(1, max_w),
        ((src_h as f64 * scale).round() as u32).clamp(1, max_h),
    )
}

fn fill_rect(canvas: &mut RgbaImage, x: u32, y: u32, w: u32, h: u32, color: Rgba<u8>) {
    let x_end = (x + w).min(canvas.width());
    let y_end = (y + h).min(canvas.height());
    for py in y..y_end {
        for px in x..x_end {
            canvas.put_pixel(px, py, color);
        }
    }
}

/// Tiny deterministic 5×7 pixel font for `#` and digits `0`..`9`.
fn glyph(ch: char) -> [u8; 7] {
    match ch {
        '#' => [
            0b01010, 0b01010, 0b11111, 0b01010, 0b11111, 0b01010, 0b01010,
        ],
        '0' => [
            0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110,
        ],
        '1' => [
            0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
        '2' => [
            0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111,
        ],
        '3' => [
            0b01110, 0b10001, 0b00001, 0b00110, 0b00001, 0b10001, 0b01110,
        ],
        '4' => [
            0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010,
        ],
        '5' => [
            0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110,
        ],
        '6' => [
            0b01110, 0b10000, 0b11110, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
        _ => [0; 7],
    }
}

fn draw_text(canvas: &mut RgbaImage, mut x: u32, y: u32, text: &str, scale: u32, color: Rgba<u8>) {
    for ch in text.chars() {
        let bits = glyph(ch);
        for (row, &mask) in bits.iter().enumerate() {
            for col in 0..5u32 {
                if (mask >> (4 - col)) & 1 != 0 {
                    fill_rect(
                        canvas,
                        x + col * scale,
                        y + (row as u32) * scale,
                        scale,
                        scale,
                        color,
                    );
                }
            }
        }
        x += 6 * scale;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid_png(w: u32, h: u32, rgb: [u8; 3]) -> Vec<u8> {
        let img = RgbaImage::from_pixel(w, h, Rgba([rgb[0], rgb[1], rgb[2], 255]));
        let mut buf = Cursor::new(Vec::new());
        DynamicImage::ImageRgba8(img)
            .write_to(&mut buf, ImageFormat::Png)
            .unwrap();
        buf.into_inner()
    }

    fn count_color(img: &RgbaImage, rgb: [u8; 3]) -> usize {
        img.pixels()
            .filter(|p| {
                (p[0] as i32 - rgb[0] as i32).abs() <= 4
                    && (p[1] as i32 - rgb[1] as i32).abs() <= 4
                    && (p[2] as i32 - rgb[2] as i32).abs() <= 4
            })
            .count()
    }

    #[test]
    fn empty_and_single_image_passthrough() {
        assert!(compose_upload(&[], MAX_IMAGE).unwrap().is_none());
        let raw = solid_png(40, 30, [200, 50, 50]);
        let attached = decode_attached_image(&raw, false).unwrap();
        let composed = compose_upload(std::slice::from_ref(&attached), MAX_IMAGE)
            .unwrap()
            .unwrap();
        assert_eq!(composed.png.as_slice(), attached.png.as_slice());
    }

    #[test]
    fn compose_three_images_then_remove_middle_updates_grid() {
        let red = [220, 40, 40];
        let green = [40, 200, 60];
        let blue = [40, 90, 220];
        let mut items = vec![
            decode_attached_image(&solid_png(160, 120, red), false).unwrap(),
            decode_attached_image(&solid_png(160, 120, green), false).unwrap(),
            decode_attached_image(&solid_png(160, 120, blue), false).unwrap(),
        ];

        let three = compose_upload(&items, MAX_IMAGE).unwrap().unwrap();
        assert!(three.png.len() <= MAX_IMAGE);
        let decoded3 = image::load_from_memory(&three.png).unwrap().into_rgba8();
        assert!(count_color(&decoded3, red) >= 10_000);
        assert!(count_color(&decoded3, green) >= 10_000);
        assert!(count_color(&decoded3, blue) >= 10_000);

        items.remove(1);
        let two = compose_upload(&items, MAX_IMAGE).unwrap().unwrap();
        let decoded2 = image::load_from_memory(&two.png).unwrap().into_rgba8();
        assert!(count_color(&decoded2, red) >= 10_000);
        assert_eq!(count_color(&decoded2, green), 0);
        assert!(count_color(&decoded2, blue) >= 10_000);
    }

    #[test]
    fn rejects_more_than_six_images() {
        let one = decode_attached_image(&solid_png(16, 16, [10, 20, 30]), false).unwrap();
        let seven = vec![one; MAX_IMAGES + 1];
        assert!(compose_upload(&seven, MAX_IMAGE).is_err());
    }
}
