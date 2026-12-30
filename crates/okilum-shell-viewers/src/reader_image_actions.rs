//! Pure image/attachment action types, menu capability rules, and off-thread
//! preparation helpers below the okilum app crate (epic #3241).
use gpui::{Modifiers, SharedString};
use okilum_shell_platform::{note_paste, platform};
use okilum_shell_text::reader_document::checked_path;
use std::io::Read;
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Reveal,
    Open,
    Sidebar,
    CopyPath,
    CopyRelative,
    CopyImage,
    CopyAddress,
    SaveAs,
    Download,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub root: PathBuf,
    pub note: String,
    pub generation: u64,
    pub url: Option<String>,
    pub local: Option<PathBuf>,
    pub relative: Option<String>,
    pub placeholder: bool,
    /// Exact canonical body paired with the accepted Read render at menu open.
    pub accepted_source: Option<SharedString>,
}

#[derive(Clone, PartialEq, gpui::Action)]
#[action(namespace = reader_image_actions, no_json, no_register)]
pub struct ImageCommand {
    pub target: Target,
    pub command: Command,
}

pub fn open_modifier(os: platform::labels::Os, modifiers: Modifiers) -> bool {
    match os {
        platform::labels::Os::Mac => modifiers.platform,
        _ => modifiers.control || modifiers.platform,
    }
}

pub fn reveal_label(os: platform::labels::Os) -> &'static str {
    match os {
        platform::labels::Os::Mac => "Show in Finder",
        platform::labels::Os::Windows => "Show in Explorer",
        platform::labels::Os::Linux => "Show in folder",
    }
}

impl Target {
    pub fn entries(&self) -> Vec<(&'static str, Command, bool)> {
        self.entries_for(platform::labels::Os::CURRENT)
    }

    pub fn entries_for(&self, os: platform::labels::Os) -> Vec<(&'static str, Command, bool)> {
        let available = self.url.is_some();
        let mut entries = Vec::new();
        if self.local.is_some() || !available {
            entries.push((reveal_label(os), Command::Reveal, !available));
        }
        entries.push((
            if self.local.is_none() && available {
                "Open in browser"
            } else {
                "Open in default app"
            },
            Command::Open,
            !available || self.placeholder,
        ));
        if self.local.is_some() || !available {
            entries.push(("Show in sidebar", Command::Sidebar, self.relative.is_none()));
            entries.push(("Copy path", Command::CopyRelative, self.relative.is_none()));
            entries.push(("Copy absolute path", Command::CopyPath, !available));
        }
        if self.is_image() {
            entries.push((
                "Copy image",
                Command::CopyImage,
                !available || self.placeholder,
            ));
            entries.push(("Copy image address", Command::CopyAddress, !available));
            // Source/Live Preview keep their existing menu and editing authority.
            if self.accepted_source.is_some() {
                entries.push((
                    "Save image as…",
                    Command::SaveAs,
                    !available || self.placeholder,
                ));
            }
        }
        if self.placeholder && self.is_image() {
            entries.push(("Download from iCloud", Command::Download, false));
        }
        entries
    }

    pub fn is_image(&self) -> bool {
        self.local.as_ref().is_none_or(|path| {
            path.extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| {
                    matches!(
                        ext.to_ascii_lowercase().as_str(),
                        "png"
                            | "jpg"
                            | "jpeg"
                            | "gif"
                            | "webp"
                            | "svg"
                            | "bmp"
                            | "heic"
                            | "heif"
                            | "tiff"
                            | "tif"
                            | "avif"
                    )
                })
        })
    }

    pub fn notice(&self) -> Option<&'static str> {
        if self.placeholder {
            Some(if self.is_image() {
                "Download this image from iCloud before opening or copying it."
            } else {
                "Download this file from iCloud before opening it."
            })
        } else if self.url.is_none() {
            Some("File not found, outside this vault, or ambiguous.")
        } else {
            None
        }
    }
}

pub enum Prepared {
    Path(PathBuf),
    Url(String),
    Image(Vec<u8>),
    #[cfg(target_os = "macos")]
    Downloaded,
}

pub fn prepare(target: &Target, command: Command) -> anyhow::Result<Prepared> {
    let Some(path) = &target.local else {
        let url = target
            .url
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Image file not found"))?;
        return if command == Command::Open {
            Ok(Prepared::Url(url.clone()))
        } else if command == Command::CopyImage {
            let bytes = note_paste::download::fetch_remote_image(url)
                .map_err(|error| anyhow::anyhow!("{error}"))?;
            Ok(Prepared::Image(clipboard_png(&bytes)?))
        } else {
            anyhow::bail!("This image is on the web")
        };
    };
    let relative = target
        .relative
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("The image is outside this vault"))?;
    let path = if matches!(command, Command::Reveal | Command::Download)
        && target.placeholder
        && !path.try_exists()?
    {
        let mut name = std::ffi::OsString::from(".");
        name.push(
            path.file_name()
                .ok_or_else(|| anyhow::anyhow!("Missing image name"))?,
        );
        name.push(".icloud");
        let stub = path.with_file_name(name).canonicalize()?;
        anyhow::ensure!(
            stub.starts_with(target.root.canonicalize()?),
            "The image moved outside this vault"
        );
        stub
    } else {
        checked_path(&target.root, relative)?
    };
    if command == Command::Download {
        #[cfg(target_os = "macos")]
        {
            okilum_shell_platform::reader_icloud::materialize(&path, || Ok(()))?;
            return Ok(Prepared::Downloaded);
        }
        #[cfg(not(target_os = "macos"))]
        anyhow::bail!("iCloud downloads are available on macOS");
    }
    let metadata = std::fs::metadata(&path)?;
    anyhow::ensure!(metadata.is_file(), "Image file not found");
    if command == Command::CopyPath || command == Command::Reveal {
        return Ok(Prepared::Path(path));
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt;
        anyhow::ensure!(
            metadata.st_flags() & 0x4000_0000 == 0,
            "Download this image from iCloud first"
        );
    }
    if command == Command::Open {
        return Ok(Prepared::Path(path));
    }
    let limit = note_paste::offer::MAX_IMAGE_BYTES;
    anyhow::ensure!(
        metadata.len() <= limit as u64,
        "Image exceeds the 64 MB clipboard limit"
    );
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)?;
    anyhow::ensure!(
        bytes.len() <= limit,
        "Image exceeds the 64 MB clipboard limit"
    );
    Ok(Prepared::Image(clipboard_png(&bytes)?))
}

pub fn clipboard_png(bytes: &[u8]) -> anyhow::Result<Vec<u8>> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16384);
    limits.max_image_height = Some(16384);
    limits.max_alloc = Some(256 * 1024 * 1024);
    reader.limits(limits);
    let mut decoder = reader.into_decoder()?;
    use image::ImageDecoder as _;
    let orientation = decoder.orientation()?;
    let mut image = image::DynamicImage::from_decoder(decoder)?;
    image.apply_orientation(orientation);
    let mut out = std::io::Cursor::new(Vec::new());
    image.write_to(&mut out, image::ImageFormat::Png)?;
    anyhow::ensure!(
        out.get_ref().len() <= note_paste::offer::MAX_IMAGE_BYTES,
        "Image exceeds the 64 MB clipboard limit"
    );
    Ok(out.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;
    use std::path::Path;

    fn target(root: &Path, relative: &str) -> Target {
        let path = root.join(relative);
        Target {
            root: root.to_owned(),
            note: "note.md".into(),
            generation: 4,
            url: Some(url::Url::from_file_path(&path).unwrap().into()),
            local: Some(path),
            relative: Some(relative.into()),
            placeholder: false,
            accepted_source: None,
        }
    }

    fn png() -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgba8(2, 3)
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        out.into_inner()
    }

    #[test]
    fn issue1622_attachment_menu_keeps_both_paths_and_read_only_commands() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        std::fs::create_dir(root.join("attachments")).unwrap();
        let path = "attachments/manual.pdf";
        std::fs::write(root.join(path), "synthetic pdf").unwrap();
        let file = target(&root, path);
        let entries = file.entries();
        for (label, command) in [
            ("Copy path", Command::CopyRelative),
            ("Copy absolute path", Command::CopyPath),
            ("Open in default app", Command::Open),
        ] {
            assert!(entries.contains(&(label, command, false)));
        }
        assert!(!entries
            .iter()
            .any(|(_, cmd, _)| matches!(cmd, Command::CopyImage | Command::SaveAs)));
        for command in [Command::Reveal, Command::Open, Command::CopyPath] {
            assert!(
                matches!(prepare(&file, command).unwrap(), Prepared::Path(p) if p == root.join(path))
            );
        }
        assert_eq!(std::fs::read(root.join(path)).unwrap(), b"synthetic pdf");
        let cloud_file = Target {
            placeholder: true,
            ..file.clone()
        };
        assert!(!cloud_file.entries().iter().any(|(_, command, _)| matches!(
            command,
            Command::Download | Command::SaveAs | Command::CopyImage
        )));
        assert!(cloud_file
            .entries()
            .contains(&("Open in default app", Command::Open, true)));

        for os in [
            platform::labels::Os::Mac,
            platform::labels::Os::Windows,
            platform::labels::Os::Linux,
        ] {
            assert!(file
                .entries_for(os)
                .contains(&(reveal_label(os), Command::Reveal, false)));
            assert!(file
                .entries_for(os)
                .contains(&("Copy path", Command::CopyRelative, false)));
            assert!(!open_modifier(os, Modifiers::default()));
            assert!(open_modifier(
                os,
                Modifiers {
                    platform: true,
                    ..Default::default()
                }
            ));
            assert_eq!(
                open_modifier(
                    os,
                    Modifiers {
                        control: true,
                        ..Default::default()
                    }
                ),
                os != platform::labels::Os::Mac
            );
        }
    }

    #[test]
    fn image_menu_capabilities_distinguish_local_remote_missing_and_placeholder() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        let local = target(&root, "attachments/Привет image.png");
        assert_eq!(local.entries().len(), 7);
        assert!(local.entries().iter().all(|(_, _, disabled)| !disabled));
        let remote = Target {
            url: Some("https://example.invalid/image.png".into()),
            local: None,
            relative: None,
            ..local.clone()
        };
        let entries = remote.entries();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0], ("Open in browser", Command::Open, false));
        assert_eq!(entries[1], ("Copy image", Command::CopyImage, false));
        let missing = Target {
            url: None,
            local: None,
            relative: None,
            ..local.clone()
        };
        assert_eq!(missing.entries().len(), 7);
        assert!(missing.entries().iter().all(|(_, _, disabled)| *disabled));
        assert!(missing.notice().unwrap().contains("not found"));
        let placeholder = Target {
            placeholder: true,
            ..local
        };
        let enabled = |command| {
            placeholder
                .entries()
                .iter()
                .any(|(_, c, disabled)| *c == command && !disabled)
        };
        assert!(enabled(Command::Reveal) && enabled(Command::Download));
        assert!(!enabled(Command::Open) && !enabled(Command::CopyImage));
        assert_eq!(reveal_label(platform::labels::Os::Mac), "Show in Finder");
        assert_eq!(
            reveal_label(platform::labels::Os::Windows),
            "Show in Explorer"
        );
        assert_eq!(reveal_label(platform::labels::Os::Linux), "Show in folder");
    }

    #[test]
    fn local_image_commands_keep_exact_path_and_copy_pixels_without_writing() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        let relative = "Привет image.png";
        let path = root.join(relative);
        let bytes = png();
        std::fs::write(&path, &bytes).unwrap();
        let target = target(&root, relative);
        for command in [Command::Reveal, Command::Open, Command::CopyPath] {
            let Prepared::Path(actual) = prepare(&target, command).unwrap() else {
                panic!("expected local path")
            };
            assert_eq!(actual, path);
        }
        let Prepared::Image(copied) = prepare(&target, Command::CopyImage).unwrap() else {
            panic!("expected clipboard pixels")
        };
        let image = image::load_from_memory(&copied).unwrap();
        assert_eq!((image.width(), image.height()), (2, 3));
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
        assert!(clipboard_png(b"not an image").is_err());
        std::fs::remove_file(&path).unwrap();
        assert!(prepare(&target, Command::Open).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn image_commands_recheck_containment_after_a_symlink_replacement() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("vault");
        std::fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let external = fixture.path().join("outside.png");
        std::fs::write(&external, png()).unwrap();
        let target = target(&root, "image.png");
        std::fs::write(root.join("image.png"), png()).unwrap();
        assert!(
            prepare(&target, Command::Open).is_ok(),
            "positive control before replacement"
        );
        std::fs::remove_file(root.join("image.png")).unwrap();
        std::os::unix::fs::symlink(&external, root.join("image.png")).unwrap();
        for command in [
            Command::Reveal,
            Command::Open,
            Command::CopyPath,
            Command::CopyImage,
            Command::Download,
        ] {
            assert!(prepare(&target, command)
                .is_err_and(|error| error.to_string().contains("outside this vault")));
        }
        assert!(external.exists());
    }

    #[test]
    fn execution_rejects_an_outside_file_even_without_menu_checks() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("vault");
        std::fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let inside = target(&root, "image.png");
        std::fs::write(root.join("image.png"), png()).unwrap();
        assert!(prepare(&inside, Command::CopyImage).is_ok());
        let outside = fixture.path().join("private.png");
        let bytes = png();
        std::fs::write(&outside, &bytes).unwrap();
        assert_eq!(
            std::fs::read(&outside).unwrap(),
            bytes,
            "positive control: outside file is readable"
        );
        let outside = Target {
            url: Some(url::Url::from_file_path(&outside).unwrap().into()),
            local: Some(outside.clone()),
            relative: None,
            ..inside
        };
        for command in [
            Command::Reveal,
            Command::Open,
            Command::CopyPath,
            Command::CopyImage,
            Command::Download,
        ] {
            assert!(prepare(&outside, command)
                .is_err_and(|error| error.to_string().contains("outside this vault")));
        }
        assert_eq!(std::fs::read(outside.local.unwrap()).unwrap(), bytes);
    }

    #[cfg(unix)]
    #[test]
    fn placeholder_reveal_and_download_recheck_the_stub_containment() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("vault");
        std::fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let mut target = target(&root, "image.png");
        target.placeholder = true;
        let stub = root.join(".image.png.icloud");
        std::fs::write(&stub, b"synthetic placeholder").unwrap();
        assert!(
            matches!(prepare(&target, Command::Reveal).unwrap(), Prepared::Path(path) if path == stub)
        );
        std::fs::remove_file(&stub).unwrap();
        let outside = fixture.path().join("outside-placeholder");
        std::fs::write(&outside, b"private placeholder").unwrap();
        std::os::unix::fs::symlink(&outside, &stub).unwrap();
        for command in [Command::Reveal, Command::Download] {
            assert!(prepare(&target, command)
                .is_err_and(|error| error.to_string().contains("outside this vault")));
        }
        assert_eq!(std::fs::read(outside).unwrap(), b"private placeholder");
    }
}
