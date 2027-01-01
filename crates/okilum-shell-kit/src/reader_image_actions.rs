//! Capture the image attached to a Reader action and track the Source editor's
//! selection independently of the menu and window lifecycles.
use okilum_core::{
    render::image_reference::{self, ImageReference},
    Vault,
};
use okilum_shell_editor::projection::{SourceSnapshot, SourceStamp};
use std::path::{Path, PathBuf};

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

pub enum Dispatch<'a> {
    CopyText(Option<&'a str>),
    Sidebar(Option<&'a str>),
    SaveAs,
    Prepare,
}

impl Command {
    pub fn dispatch<'a>(self, relative: Option<&'a str>, url: Option<&'a str>) -> Dispatch<'a> {
        match self {
            Self::CopyRelative => Dispatch::CopyText(relative),
            Self::CopyAddress => Dispatch::CopyText(url),
            Self::Sidebar => Dispatch::Sidebar(relative),
            Self::SaveAs => Dispatch::SaveAs,
            _ => Dispatch::Prepare,
        }
    }
}

pub struct CapturedPaths {
    pub url: Option<String>,
    pub local: Option<PathBuf>,
    pub relative: Option<String>,
    pub placeholder: bool,
}

impl CapturedPaths {
    pub fn capture(root: &Path, cloud_placeholders: &[PathBuf], url: Option<&str>) -> Self {
        let parsed = url.and_then(|url| url::Url::parse(url).ok());
        let local = parsed.as_ref().and_then(|url| url.to_file_path().ok());
        let relative = parsed
            .as_ref()
            .and_then(|url| image_reference::local_path(root, url))
            .as_deref()
            .and_then(|path| path.strip_prefix(root).ok())
            .map(okilum_core::vault::note_path);
        let missing = url.and_then(okilum_core::render::unavailable_target);
        let remote = parsed
            .as_ref()
            .is_some_and(|url| matches!(url.scheme(), "https" | "http"));
        let placeholder = relative.is_some()
            && local
                .as_ref()
                .is_some_and(|path| cloud_placeholders.contains(path));
        Self {
            url: url
                .filter(|_| relative.is_some() || remote)
                .map(str::to_owned),
            local,
            relative: relative.or(missing),
            placeholder,
        }
    }
}

pub fn reference_url(image: &ImageReference) -> std::borrow::Cow<'_, str> {
    match &image.url {
        Some(url) => url.as_str().into(),
        None => okilum_core::render::unavailable_file(&image.target).into(),
    }
}

pub struct SourceLocation<'a> {
    pub root: &'a Path,
    pub vault: &'a Vault,
    pub note: &'a str,
    pub generation: u64,
}

pub struct SourceFacts<T> {
    stamp: Option<SourceStamp>,
    ranges: Vec<ImageReference>,
    selected: Option<T>,
    root: PathBuf,
    note: String,
    generation: u64,
}

impl<T> Default for SourceFacts<T> {
    fn default() -> Self {
        Self {
            stamp: None,
            ranges: Vec::new(),
            selected: None,
            root: PathBuf::new(),
            note: String::new(),
            generation: 0,
        }
    }
}

impl<T> SourceFacts<T> {
    pub fn refresh(
        &mut self,
        location: SourceLocation<'_>,
        source: &SourceSnapshot,
        cursor: usize,
        markdown: bool,
        capture: impl FnOnce(&ImageReference) -> T,
    ) {
        if !markdown {
            self.selected = None;
            return;
        }
        if self.stamp != Some(source.stamp)
            || self.root != location.root
            || self.note != location.note
            || self.generation != location.generation
        {
            // SourceText flattens its rope on dereference. Check its byte length
            // before passing it to the Markdown parser.
            self.ranges = if source.text.len() <= okilum_core::source_classifier::MAX_BYTES {
                image_reference::references(&source.text, location.vault, location.note)
            } else {
                Vec::new()
            };
            self.stamp = Some(source.stamp);
            self.root = location.root.to_owned();
            self.note = location.note.to_owned();
            self.generation = location.generation;
        }
        self.selected = self
            .ranges
            .iter()
            .find(|image| image.range.contains(&cursor))
            .map(capture);
    }

    pub fn selected(&self) -> Option<&T> {
        self.selected.as_ref()
    }
}
