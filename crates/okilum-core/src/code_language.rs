//! Display/highlighting language names shared by Reader and Live Preview.

pub const ALIASES: &[(&str, &str)] = &[
    ("c#", "csharp"),
    ("cs", "csharp"),
    ("c-sharp", "csharp"),
    ("c_sharp", "csharp"),
    ("c++", "cpp"),
    ("sh", "bash"),
    ("shell", "bash"),
    ("yml", "yaml"),
    ("js", "javascript"),
    ("ts", "typescript"),
    ("py", "python"),
    ("rs", "rust"),
];

/// An explicit unknown language remains explicit; never infer another grammar.
pub fn canonical(language: &str) -> String {
    let lower = language.trim().to_ascii_lowercase();
    if let Some((_, canonical)) = ALIASES.iter().find(|(alias, _)| *alias == lower) {
        (*canonical).to_owned()
    } else {
        lower
    }
}

/// The human name of a canonical language id for menus and labels (#2909):
/// `cpp` → `C++`, `bash` → `Shell (bash)`. An unknown id is shown as written.
pub fn display_name(language: &str) -> &str {
    match language {
        "astro" => "Astro",
        "bash" => "Shell (bash)",
        "c" => "C",
        "cmake" => "CMake",
        "cpp" => "C++",
        "csharp" => "C#",
        "css" => "CSS",
        "diff" => "Diff",
        "ejs" => "EJS",
        "elixir" => "Elixir",
        "erb" => "ERB",
        "go" => "Go",
        "graphql" => "GraphQL",
        "html" => "HTML",
        "java" => "Java",
        "javascript" => "JavaScript",
        "jsdoc" => "JSDoc",
        "json" => "JSON",
        "jsonc" => "JSON with comments",
        "jsx" => "JavaScript (JSX)",
        "kotlin" => "Kotlin",
        "lua" => "Lua",
        "make" => "Makefile",
        "markdown" => "Markdown",
        "markdown_inline" => "Markdown (inline)",
        "php" => "PHP",
        "proto" => "Protocol Buffers",
        "python" => "Python",
        "ruby" => "Ruby",
        "rust" => "Rust",
        "scala" => "Scala",
        "scss" => "SCSS",
        "sql" => "SQL",
        "svelte" => "Svelte",
        "swift" => "Swift",
        "text" | "plaintext" => "Plain text",
        "toml" => "TOML",
        "tsx" => "TypeScript (TSX)",
        "typescript" => "TypeScript",
        "xml" => "XML",
        "yaml" => "YAML",
        "zig" => "Zig",
        other => other,
    }
}

/// Canonical language name → the file extension an editor recognises it by.
/// Keyed by [`canonical`] names, so every alias in [`ALIASES`] shares it.
const EXTENSIONS: &[(&str, &str)] = &[
    ("bash", "sh"),
    ("c", "c"),
    ("cmake", "cmake"),
    ("cpp", "cpp"),
    ("csharp", "cs"),
    ("css", "css"),
    ("dart", "dart"),
    ("diff", "diff"),
    ("dockerfile", "dockerfile"),
    ("elixir", "ex"),
    ("go", "go"),
    ("graphql", "graphql"),
    ("haskell", "hs"),
    ("html", "html"),
    ("ini", "ini"),
    ("java", "java"),
    ("javascript", "js"),
    ("json", "json"),
    ("jsx", "jsx"),
    ("kotlin", "kt"),
    ("lua", "lua"),
    ("make", "mk"),
    ("markdown", "md"),
    ("perl", "pl"),
    ("php", "php"),
    ("plaintext", "txt"),
    ("powershell", "ps1"),
    ("proto", "proto"),
    ("python", "py"),
    ("r", "r"),
    ("ruby", "rb"),
    ("rust", "rs"),
    ("scala", "scala"),
    ("scss", "scss"),
    ("sql", "sql"),
    ("svelte", "svelte"),
    ("swift", "swift"),
    ("text", "txt"),
    ("toml", "toml"),
    ("tsx", "tsx"),
    ("typescript", "ts"),
    ("vue", "vue"),
    ("xml", "xml"),
    ("yaml", "yaml"),
    ("zig", "zig"),
];

/// A known extension for a canonical language name, if the inventory has one.
fn known_file_extension(language: &str) -> Option<&'static str> {
    EXTENSIONS
        .iter()
        .find_map(|&(name, extension)| (name == language).then_some(extension))
}

/// Name and extension shown on a fence glyph's card (#3690).
///
/// A known language, including one named by its extension (`md`, `py`), gets
/// its display name and extension. An unknown label is shown as written and
/// has no extension line. This is separate from [`file_extension`], which
/// still invents a temporary-file suffix for the external editor.
pub fn fence_display(language: &str) -> (&str, Option<&'static str>) {
    let canonical = canonical(language);
    EXTENSIONS
        .iter()
        .find(|(name, _)| *name == canonical)
        .or_else(|| {
            EXTENSIONS
                .iter()
                .find(|(_, extension)| *extension == canonical)
        })
        .map_or((language, None), |&(name, extension)| {
            (display_name(name), Some(extension))
        })
}

/// The file extension for a code block's language, for a temporary file an
/// external editor opens (#1993). A known language (by any alias) gets its
/// usual extension; an unknown one that is a short plain word is used as
/// written (`rb`, `kt`); anything else, or no language, is plain text.
pub fn file_extension(language: Option<&str>) -> String {
    let Some(language) = language.map(canonical).filter(|l| !l.is_empty()) else {
        return "txt".into();
    };
    if let Some(extension) = known_file_extension(&language) {
        return extension.into();
    }
    if language.len() <= 16 && language.bytes().all(|b| b.is_ascii_alphanumeric()) {
        language
    } else {
        "txt".into()
    }
}

/// The tree-sitter grammar for a source file, from its name or extension.
/// `text` means a known code file without a compiled grammar. Content is
/// never sniffed: a wrong guess would colour prose as code.
pub fn for_path(rel: &str) -> Option<&'static str> {
    let path = std::path::Path::new(rel);
    let name = path.file_name()?.to_str()?.to_ascii_lowercase();
    match name.as_str() {
        "makefile" | "gnumakefile" => return Some("make"),
        "cmakelists.txt" => return Some("cmake"),
        "dockerfile" | "containerfile" | "justfile" | ".env" => return Some("text"),
        _ => {}
    }
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "py" | "pyw" | "pyi" => "python",
        "rs" => "rust",
        "js" | "mjs" | "cjs" | "jsx" => "javascript",
        "ts" | "mts" | "cts" => "typescript",
        "tsx" => "tsx",
        "go" => "go",
        "sh" | "bash" | "zsh" => "bash",
        "json" | "jsonc" | "okilog" | "har" => "json",
        "yaml" | "yml" => "yaml",
        "toml" => "toml",
        "xml" | "xsd" | "xsl" => "xml",
        "txt" | "csv" | "tsv" => "text",
        "sql" => "sql",
        "c" | "h" => "c",
        "cc" | "cpp" | "cxx" | "hh" | "hpp" | "hxx" => "cpp",
        "cs" => "csharp",
        "swift" => "swift",
        "kt" | "kts" => "kotlin",
        "java" => "java",
        "rb" => "ruby",
        "php" => "php",
        "lua" => "lua",
        "html" | "htm" => "html",
        "css" | "scss" => "css",
        "scala" => "scala",
        "zig" => "zig",
        "ex" | "exs" => "elixir",
        "proto" => "proto",
        "graphql" | "gql" => "graphql",
        "diff" | "patch" => "diff",
        "cmake" => "cmake",
        "mk" => "make",
        "ini" | "cfg" | "conf" | "env" | "fish" | "ps1" | "bat" | "dockerfile" => "text",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_extensions_follow_the_shared_alias_table() {
        for (language, expected) in [
            (Some("rust"), "rs"),
            (Some("rs"), "rs"),
            (Some("RS"), "rs"),
            (Some("py"), "py"),
            (Some("python"), "py"),
            (Some("C#"), "cs"),
            (Some("cs"), "cs"),
            (Some("c++"), "cpp"),
            (Some("shell"), "sh"),
            (Some("yml"), "yaml"),
            (Some("ts"), "ts"),
            (Some("js"), "js"),
            (Some("rb"), "rb"),
            (Some("text"), "txt"),
            (None, "txt"),
            (Some(""), "txt"),
            (Some("../etc"), "txt"),
            (Some("objective-c"), "txt"),
        ] {
            assert_eq!(file_extension(language), expected, "{language:?}");
        }
        // Every alias resolves to the same extension as its canonical name.
        for (alias, canonical_name) in ALIASES {
            assert_eq!(
                file_extension(Some(alias)),
                file_extension(Some(canonical_name)),
                "{alias}"
            );
        }
    }

    #[test]
    fn fence_cards_name_known_languages_and_omit_unknown_extensions() {
        for (language, expected) in [
            ("cpp", ("C++", Some("cpp"))),
            ("c++", ("C++", Some("cpp"))),
            ("py", ("Python", Some("py"))),
            ("python", ("Python", Some("py"))),
            ("rs", ("Rust", Some("rs"))),
            ("md", ("Markdown", Some("md"))),
            ("sh", ("Shell (bash)", Some("sh"))),
            ("quuxlang", ("quuxlang", None)),
            ("Quuxlang", ("Quuxlang", None)),
            ("custom-language", ("custom-language", None)),
        ] {
            assert_eq!(fence_display(language), expected, "{language}");
        }
    }

    #[test]
    fn display_names_are_human_and_unknown_ids_stay_as_written() {
        for (language, expected) in [
            ("cpp", "C++"),
            ("csharp", "C#"),
            ("bash", "Shell (bash)"),
            ("javascript", "JavaScript"),
            ("xml", "XML"),
            ("text", "Plain text"),
            ("custom-language", "custom-language"),
        ] {
            assert_eq!(display_name(language), expected);
        }
    }

    #[test]
    fn csharp_and_popular_aliases_share_canonical_names() {
        for (language, expected) in [
            ("csharp", "csharp"),
            ("cs", "csharp"),
            ("C#", "csharp"),
            (" c_sharp ", "csharp"),
            ("C++", "cpp"),
            ("RS", "rust"),
            ("py", "python"),
            ("js", "javascript"),
            ("typescript", "typescript"),
            ("custom-language", "custom-language"),
        ] {
            assert_eq!(canonical(language), expected);
        }
    }
}
