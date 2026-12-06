//! Shared file and fenced-language glyphs. Language aliases and recognized
//! file extensions use the same code-language inventory as the editor.

use crate::lucide;
use gpui_component::{Icon, IconName};
use okilum_core::code_language;
use std::path::Path;

pub fn for_language_extension(extension: Option<&str>) -> Icon {
    extension
        .and_then(specific)
        .unwrap_or_else(|| Icon::default().path("icons/code-xml.svg"))
}

pub fn for_path(path: &str) -> Icon {
    let ext = Path::new(path)
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    specific(&ext)
        .or_else(|| {
            code_language::for_path(path)
                .map(|language| for_language_extension(code_language::fence_display(language).1))
        })
        .unwrap_or_else(|| Icon::new(IconName::File))
}

fn specific(extension: &str) -> Option<Icon> {
    let name = match extension {
        "c" => return Some(original("c")),
        "cpp" => return Some(original("cpp")),
        "cs" => return Some(original("cs")),
        "go" => return Some(original("go")),
        "js" | "jsx" => return Some(original("js")),
        "kt" => return Some(original("kt")),
        "py" => return Some(original("py")),
        "ts" | "tsx" => return Some(original("ts")),
        "md" | "markdown" => return Some(original("md")),
        "txt" => return Some(Icon::new(IconName::FileText)),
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
        "csv" | "tsv" => "file-spreadsheet",
        "png" | "jpeg" | "jpg" | "webp" | "gif" | "svg" | "heic" | "heif" => "file-image",
        "mp3" | "wav" | "flac" | "m4a" | "ogg" => "file-audio",
        "mp4" | "mov" | "webm" | "mkv" => "file-video",
        _ => return None,
    };
    Some(Icon::default().path(lucide::asset_path(name)))
}

fn original(name: &str) -> Icon {
    Icon::default().path(format!("file-glyph/{name}.svg"))
}

pub(crate) const ASSET_PREFIX: &str = "file-glyph/";

/// Original, unbranded line drawings and letterforms, under Okilum's MIT license.
pub(crate) fn load(path: &str) -> Option<Vec<u8>> {
    let drawing = match path.strip_prefix(ASSET_PREFIX)?.strip_suffix(".svg")? {
        "c" => "M19 6a8 8 0 1 0 0 12",
        "cpp" => "M10 6a7 7 0 1 0 0 12m1-6h5m-2.5-2.5v5m4-2.5h5m-2.5-2.5v5",
        "cs" => "M10 7a6 6 0 1 0 0 10M12 10h10m-11 4h10m-2-7-2 10m-2-10-2 10",
        "go" => "M10 7a5 5 0 1 0 0 10v-5H6m13-6c5 0 5 12 0 12s-5-12 0-12Z",
        "js" => "M4 6h5v9a3 3 0 0 1-6 0m18-7c-2-4-9-3-8 1 1 3 8 2 8 6 0 4-6 4-8 1",
        "kt" => "M6 4v16m12-16L6 14m4-4 8 10",
        "md" => "M3 12V4l4 4 4-4v8m4-8h6m-6 4h6m-6 4h6M3 17h18M3 21h13",
        "py" => "M3 20V4h5a4 4 0 0 1 0 8H3m11 0 4 7m4-7-5 10h-3",
        "ts" => "M2 6h9m-4.5 0v12m14.5-10c-2-4-9-3-8 1 1 3 8 2 8 6 0 4-6 4-8 1",
        _ => return None,
    };
    Some(format!(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="{drawing}"/></svg>"#).into_bytes())
}
