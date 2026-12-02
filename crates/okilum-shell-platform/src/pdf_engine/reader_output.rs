//! Vault admission and create-only publication for the PDF reader.
use super::{
    pages::PageOpOutput, security, ExtractedImages, ImageFolderSink, OutputTarget, SecretString,
};
use anyhow::{bail, ensure, Context as _, Result};
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

pub const MAX_FILE_BYTES: u64 = 512 << 20;

/// Read a bounded regular file, including when its length changes after opening.
pub fn read_source(path: &Path) -> Result<Vec<u8>> {
    read_source_bounded(path, MAX_FILE_BYTES)
}

pub fn read_source_bounded(path: &Path, max_bytes: u64) -> Result<Vec<u8>> {
    ensure!(
        fs::symlink_metadata(path)?.is_file(),
        "Choose a regular PDF file"
    );
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.len() <= max_bytes,
        "PDF is too large to open"
    );
    let mut bytes = Vec::new();
    file.take(max_bytes + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= max_bytes, "PDF is too large to open");
    Ok(bytes)
}

pub fn next_to_name(source: &Path, tag: &str) -> Result<String> {
    match OutputTarget::tagged_next_to(source, tag)? {
        OutputTarget::NextTo(name) => Ok(name),
        _ => unreachable!("tagged PDF outputs use a collision-safe sibling name"),
    }
}

/// Resolve a Tree path without opening a symlink or accepting a path escape.
pub fn tree_source(root: &Path, relative: &Path) -> Result<PathBuf> {
    ensure!(
        relative
            .components()
            .all(|c| matches!(c, Component::Normal(_))),
        "Choose a PDF inside this vault"
    );
    let parent = relative.parent().context("PDF has no parent folder")?;
    okilum_core::vault_mutation::validate_directories(root, parent, false)?;
    let source = root.join(relative);
    ensure!(
        fs::symlink_metadata(&source)?.is_file(),
        "Choose a regular PDF file"
    );
    Ok(source)
}

fn output_parent<'a>(root: &Path, source: &'a Path) -> Result<&'a Path> {
    let relative = source
        .strip_prefix(root)
        .context("The PDF is outside this vault")?;
    tree_source(root, relative)?;
    source.parent().context("PDF has no parent folder")
}

pub fn publish_pages(
    root: &Path,
    source: &Path,
    filename: &str,
    output: &PageOpOutput,
) -> Result<String> {
    let parent = output_parent(root, source)?;
    let _vault = okilum_write_authority::operation(root)?;
    let _destination = okilum_write_authority::operation_for_directory(parent)?;
    let published = output.write(source, filename)?;
    Ok(format!(
        "Saved {}",
        published
            .path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
    ))
}

pub fn preview_unlocked(source: &Path) -> Result<PathBuf> {
    Ok(OutputTarget::tagged_next_to(source, "unlocked")?.preview_path(source)?)
}

pub fn save_unlocked(
    root: &Path,
    source: &Path,
    destination: &Path,
    bytes: &[u8],
    password: &SecretString,
) -> Result<String> {
    let parent = output_parent(root, source)?;
    ensure!(
        destination.parent() == Some(parent),
        "Choose a name beside the source PDF"
    );
    let filename = destination
        .file_name()
        .and_then(|name| name.to_str())
        .context("The output PDF has no UTF-8 filename")?;
    let _vault = okilum_write_authority::operation(root)?;
    let _destination = okilum_write_authority::operation_for_directory(parent)?;
    let published = security::save_unlocked_copy_at(source, filename, bytes, Some(password))?;
    Ok(format!(
        "Saved {}",
        published
            .path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
    ))
}

pub fn save_images(root: &Path, source: &Path, images: &ExtractedImages) -> Result<String> {
    if images.images.is_empty() {
        if images.skipped.is_empty() {
            return Ok("This PDF contains no extractable images".into());
        }
        bail!(
            "Could not extract any images ({} skipped)",
            images.skipped.len()
        );
    }
    let parent = output_parent(root, source)?;
    let relative_parent = parent.strip_prefix(root)?;
    let stem = source
        .file_stem()
        .context("PDF has no filename")?
        .to_string_lossy();
    let base = format!("{stem} images");
    let _vault = okilum_write_authority::operation(root)?;
    let folder = create_image_folder(root, relative_parent, &base)?;
    let _destination = okilum_write_authority::operation_for_directory(&folder)?;
    let mut sink = ImageFolderSink::new(&folder)?;
    let saved = images.write_to(&mut sink).map_err(|error| {
        anyhow::anyhow!(
            "Saved {} of {} images in {}. {error}",
            sink.written().len(),
            images.images.len(),
            folder.display()
        )
    })?;
    let mut message = if saved == 1 {
        "1 image saved".into()
    } else {
        format!("{saved} images saved")
    };
    if !images.skipped.is_empty() {
        message.push_str(&format!(" ({} skipped)", images.skipped.len()));
    }
    Ok(message)
}

fn create_image_folder(root: &Path, parent: &Path, base: &str) -> Result<PathBuf> {
    for suffix in 1u32.. {
        let name = if suffix == 1 {
            base.into()
        } else {
            format!("{base} {suffix}")
        };
        let relative = parent.join(name);
        let folder = root.join(&relative);
        if fs::symlink_metadata(&folder).is_ok() {
            continue;
        }
        // Exclusive creation reuses the vault's descriptor-based folder writer.
        // Never write into an existing folder, including a link occupying its name.
        match okilum_core::note_files::create_folders(root, &relative, true) {
            Ok(()) => return Ok(folder),
            Err(_) if fs::symlink_metadata(&folder).is_ok() => continue,
            Err(error) => return Err(error),
        }
    }
    bail!("No available name for the image folder")
}
