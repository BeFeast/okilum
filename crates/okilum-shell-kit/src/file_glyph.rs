//! Glyphs for fenced code languages and for files in lists. Aliases share the
//! extension of their canonical language. Unknown fence labels keep the generic
//! code glyph, unknown files the generic file glyph.
//!
//! Letterforms for the languages readers meet most often are original drawings
//! under Okilum's MIT license. Everything else is a Lucide icon from the
//! bundle already shipped for project icons.

use crate::lucide;
use gpui_component::Icon;
use okilum_core::code_language;
use std::path::Path;

pub(crate) const ASSET_PREFIX: &str = "file-glyph/";

/// The icon drawn in the fence chip and, larger, in its hover card.
pub fn for_fence_language(language: &str) -> Icon {
    Icon::default().path(fence_icon_asset(language))
}

/// Asset path for a fence label. Unknown labels use the generic code glyph.
pub fn fence_icon_asset(language: &str) -> String {
    let (_, extension) = code_language::fence_display(language);
    match extension.and_then(specific_asset) {
        Some(path) => path,
        None if extension.is_some() => lucide::asset_path("file-code"),
        None => "icons/code-xml.svg".into(),
    }
}

/// The icon of a file row: the file tree, Open / Drafts, Everywhere, Quick open.
pub fn for_path(path: &str) -> Icon {
    Icon::default().path(file_icon_asset(path))
}

/// Asset path for a file, from its name or extension; content is never read.
pub fn file_icon_asset(path: &str) -> String {
    let path = Path::new(path);
    let lower = |part: Option<&std::ffi::OsStr>| {
        part.and_then(|part| part.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase()
    };
    let name = lower(path.file_name());
    let extension = lower(path.extension());
    if let Some(asset) = file_only_asset(&name, &extension) {
        return asset;
    }
    let language = code_language::for_path(&name).unwrap_or(&extension);
    specific_asset(&extension)
        .or_else(|| {
            let extension = code_language::fence_display(language).1?;
            Some(specific_asset(extension).unwrap_or_else(|| lucide::asset_path("file-code")))
        })
        .unwrap_or_else(|| lucide::asset_path("file"))
}

/// Files that are not a code language. Outlines differ, not only small marks
/// inside one page shape, so that types stay apart at 14 px.
fn file_only_asset(name: &str, extension: &str) -> Option<String> {
    let icon = match extension {
        _ if matches!(name, "dockerfile" | "containerfile") => "container",
        _ if name == "justfile" => "workflow",
        _ if name == ".env" => "file-cog",
        _ if name.ends_with(".excalidraw.md") => "pen-tool",
        "txt" | "text" => "file-text",
        "log" => "scroll-text",
        "pdf" => return Some(format!("{ASSET_PREFIX}pdf.svg")),
        "png" | "apng" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" | "heic" | "heif"
        | "avif" | "tif" | "tiff" | "ico" => "image",
        "mp3" | "wav" | "flac" | "m4a" | "ogg" | "aac" | "opus" => "music",
        "mp4" | "mov" | "webm" | "mkv" | "m4v" | "avi" => "film",
        "zip" | "gz" | "tgz" | "tar" | "7z" | "rar" | "xz" | "bz2" | "zst" => "archive",
        "csv" | "tsv" | "xls" | "xlsx" | "ods" => "sheet",
        "doc" | "docx" | "odt" | "rtf" => "file-pen-line",
        "ppt" | "pptx" | "odp" => "presentation",
        "canvas" => "layout-dashboard",
        "excalidraw" => "pen-tool",
        "base" => "table",
        "ipynb" => "notebook-text",
        "epub" => "book",
        "url" | "webloc" => "link",
        "lnk" => "file-symlink",
        "eml" => "mail",
        "ics" => "calendar",
        "ttf" | "otf" | "woff" | "woff2" => "type",
        "dockerfile" => "container",
        _ => return None,
    };
    Some(lucide::asset_path(icon))
}

fn specific_asset(extension: &str) -> Option<String> {
    let name = match extension {
        "c" | "cpp" | "cs" | "go" | "js" | "jsx" | "kt" | "md" | "markdown" | "py" | "ts"
        | "tsx" => {
            return Some(format!("{ASSET_PREFIX}{}.svg", letterform(extension)));
        }
        "sh" | "bash" | "fish" | "ps1" | "bat" => "terminal",
        "rs" => "settings",
        "java" => "coffee",
        "json" | "jsonc" | "okilog" | "har" => "braces",
        "yaml" => "list-tree",
        "toml" | "ini" | "cfg" | "conf" | "env" => "file-cog",
        "html" | "htm" => "code",
        "css" | "scss" => "paintbrush",
        "sql" => "database",
        "swift" => "bird",
        "xml" | "xsd" | "xsl" => "file-code-2",
        "rb" => "gem",
        "lua" => "moon",
        "php" => "dollar-sign",
        "ex" => "flask-conical",
        "scala" => "layers",
        "zig" => "zap",
        "graphql" | "gql" => "network",
        "proto" => "binary",
        "cmake" | "mk" => "workflow",
        "diff" | "patch" => "git-compare-arrows",
        _ => return None,
    };
    Some(lucide::asset_path(name))
}

fn letterform(extension: &str) -> &'static str {
    match extension {
        "c" => "c",
        "cpp" => "cpp",
        "cs" => "cs",
        "go" => "go",
        "js" | "jsx" => "js",
        "kt" => "kt",
        "md" | "markdown" => "md",
        "py" => "py",
        "ts" | "tsx" => "ts",
        _ => "c",
    }
}

/// Original, unbranded line drawings and letterforms.
pub(crate) fn load(path: &str) -> Option<Vec<u8>> {
    let drawing = match path.strip_prefix(ASSET_PREFIX)?.strip_suffix(".svg")? {
        "c" => "M19 6a8 8 0 1 0 0 12",
        "cpp" => "M10 6a7 7 0 1 0 0 12m1-6h5m-2.5-2.5v5m4-2.5h5m-2.5-2.5v5",
        "cs" => "M10 7a6 6 0 1 0 0 10M12 10h10m-11 4h10m-2-7-2 10m-2-10-2 10",
        "go" => "M10 7a5 5 0 1 0 0 10v-5H6m13-6c5 0 5 12 0 12s-5-12 0-12Z",
        "js" => "M4 6h5v9a3 3 0 0 1-6 0m18-7c-2-4-9-3-8 1 1 3 8 2 8 6 0 4-6 4-8 1",
        "kt" => "M6 4v16m12-16L6 14m4-4 8 10",
        "md" => "M3 12V4l4 4 4-4v8m4-8h6m-6 4h6m-6 4h6M3 17h18M3 21h13",
        "pdf" => "M2 17V7h3a2.5 2.5 0 0 1 0 5H2m7-5v10h1.5a5 5 0 0 0 0-10ZM18 17V7h4.5m-4.5 5h3.5",
        "py" => "M3 20V4h5a4 4 0 0 1 0 8H3m11 0 4 7m4-7-5 10h-3",
        "ts" => "M2 6h9m-4.5 0v12m14.5-10c-2-4-9-3-8 1 1 3 8 2 8 6 0 4-6 4-8 1",
        _ => return None,
    };
    Some(format!(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="{drawing}"/></svg>"#).into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_fences_have_their_own_glyph_and_unknown_stays_generic() {
        assert_eq!(fence_icon_asset("cpp"), "file-glyph/cpp.svg");
        assert_eq!(fence_icon_asset("c++"), "file-glyph/cpp.svg");
        assert_eq!(fence_icon_asset("py"), "file-glyph/py.svg");
        assert_eq!(fence_icon_asset("python"), "file-glyph/py.svg");
        assert_eq!(fence_icon_asset("rs"), "lucide/settings.svg");
        assert_ne!(fence_icon_asset("cpp"), fence_icon_asset("py"));
        assert_eq!(fence_icon_asset("quuxlang"), "icons/code-xml.svg");
        assert_eq!(fence_icon_asset("custom-language"), "icons/code-xml.svg");
        assert!(load("file-glyph/cpp.svg").unwrap().starts_with(b"<svg "));
        assert!(load("file-glyph/py.svg").is_some());
        assert!(load("file-glyph/nope.svg").is_none());
        for name in [
            "terminal",
            "settings",
            "braces",
            "list-tree",
            "file-cog",
            "file-code",
            "file-code-2",
            "paintbrush",
            "git-compare-arrows",
            "flask-conical",
        ] {
            assert!(lucide::contains(name), "{name}");
        }
    }

    #[test]
    fn files_have_a_glyph_per_type() {
        let distinct = [
            "a.md",
            "a.rs",
            "a.py",
            "a.json",
            "a.pdf",
            "a.png",
            "a.ts",
            "a.js",
            "a.go",
            "a.sh",
            "a.yaml",
            "a.toml",
            "a.html",
            "a.css",
            "a.sql",
            "a.csv",
            "a.mp3",
            "a.mp4",
            "a.zip",
            "a.docx",
            "a.pptx",
            "a.canvas",
            "a.excalidraw",
            "a.txt",
            "a.log",
            "a.url",
            "a.lnk",
            "Dockerfile",
            "a.unknown",
        ];
        let assets: std::collections::BTreeSet<_> =
            distinct.iter().map(|path| file_icon_asset(path)).collect();
        assert_eq!(assets.len(), distinct.len(), "{assets:?}");
        for asset in &assets {
            assert!(
                load(asset).or_else(|| lucide::load(asset)).is_some(),
                "{asset} is not bundled"
            );
        }
        for (path, same_as) in [
            ("Notes/Plan.MD", "a.md"),
            ("a.markdown", "a.md"),
            ("photo.JPG", "a.png"),
            ("a.yml", "a.yaml"),
            ("a.pyi", "a.py"),
            ("a.mjs", "a.js"),
            (".env", "a.ini"),
            ("Makefile", "a.mk"),
            ("Sketch.excalidraw.md", "a.excalidraw"),
            ("no-extension", "a.unknown"),
        ] {
            assert_eq!(file_icon_asset(path), file_icon_asset(same_as), "{path}");
        }
        assert_eq!(file_icon_asset("a.rs"), fence_icon_asset("rust"));
        assert_eq!(file_icon_asset("a.dart"), "lucide/file-code.svg");
        assert_eq!(file_icon_asset("a.unknown"), "lucide/file.svg");
    }
}
