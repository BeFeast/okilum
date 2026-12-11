//! Glyphs for fenced code languages. Aliases share the extension of their
//! canonical language. Unknown fence labels keep the generic code glyph.
//!
//! Letterforms for the languages readers meet most often are original drawings
//! under Okilum's MIT license. Everything else is a Lucide icon from the
//! bundle already shipped for project icons.

use crate::lucide;
use gpui_component::Icon;
use okilum_core::code_language;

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

fn specific_asset(extension: &str) -> Option<String> {
    let name = match extension {
        "c" | "cpp" | "cs" | "go" | "js" | "jsx" | "kt" | "md" | "py" | "ts" | "tsx" => {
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
        "md" => "md",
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
}
