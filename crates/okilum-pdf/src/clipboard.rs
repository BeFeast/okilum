//! Copy one extracted image to the system clipboard (#3376).
//!
//! Okilum's clipboard path is `arboard` (see `okilum-shell-platform`'s
//! `rich_clipboard`). The native owner is kept for the process lifetime,
//! because on X11 the offer disappears with its owner.

use crate::images::{ExtractedImage, ImageFormat};
use std::borrow::Cow;
use std::sync::Mutex;

#[derive(Debug)]
pub enum CopyError {
    /// The image bytes could not be decoded.
    Decode(String),
    /// The system clipboard refused the image.
    Clipboard(String),
}

impl std::fmt::Display for CopyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Decode(error) => write!(f, "cannot decode image: {error}"),
            Self::Clipboard(error) => write!(f, "clipboard: {error}"),
        }
    }
}

impl std::error::Error for CopyError {}

/// The image as `arboard` clipboard data: RGBA, 8 bits per channel, rows top
/// to bottom. JPEG and opaque PNG images get alpha 255.
pub fn clipboard_image(image: &ExtractedImage) -> Result<arboard::ImageData<'static>, CopyError> {
    let format = match image.format {
        ImageFormat::Jpeg => image::ImageFormat::Jpeg,
        ImageFormat::Png => image::ImageFormat::Png,
    };
    let decoded = image::load_from_memory_with_format(&image.bytes, format)
        .map_err(|error| CopyError::Decode(error.to_string()))?
        .into_rgba8();
    Ok(arboard::ImageData {
        width: decoded.width() as usize,
        height: decoded.height() as usize,
        bytes: Cow::Owned(decoded.into_raw()),
    })
}

/// Put `image` on the system clipboard as one image.
pub fn copy_image(image: &ExtractedImage) -> Result<(), CopyError> {
    static OWNER: Mutex<Option<arboard::Clipboard>> = Mutex::new(None);
    let data = clipboard_image(image)?;
    let clipboard = |error: arboard::Error| CopyError::Clipboard(error.to_string());
    let mut owner = OWNER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if owner.is_none() {
        *owner = Some(arboard::Clipboard::new().map_err(clipboard)?);
    }
    owner
        .as_mut()
        .expect("clipboard owner was just set")
        .set_image(data)
        .map_err(clipboard)
}
