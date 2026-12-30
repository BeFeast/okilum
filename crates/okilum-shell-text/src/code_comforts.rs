//! Editing comforts for short snippets in a Markdown note's fenced code
//! blocks (#1992). Inside the body of a fenced block, and only there:
//! brackets and quotes close themselves (Settings → Editor → brackets), wrap
//! a selection and type over their closer; Enter keeps the line's
//! indentation and opens a level after `{`, `(`, `[` (and `:` in Python);
//! Tab and Shift+Tab indent or outdent the selected lines; Cmd/Ctrl+/
//! toggles the line comment of the block's language.
//!
//! The fence lines and everything outside the block keep their Markdown
//! behaviour: a key that does not apply falls through to the list keys, the
//! formatting hook and the input's own handling. A selection that leaves
//! the block changes only the block's lines. A block whose language is
//! unknown or missing stays editable but gets no comment syntax: Okilum does
//! not guess one. Every change is one exact source edit set, one Undo step
//! through the editor's own history (patch 0087); the shell decides when
//! these edits may run.
use gpui::App;
use gpui_base::input::{TypedEdit, TypedText, TypedTextHook};
use okilum_core::source_projection::revision::Text;
use okilum_shell_editor::reader_editor::{
    lists::{self, Edit, ListEdit},
    rope_text,
};
use okilum_shell_kit::reader_ui_state;
use std::{ops::Range, rc::Rc};

/// The body of a fenced code block: whole lines between the fences.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    /// From the first body line's start to the last body line's end (before
    /// its newline). An unclosed fence runs to the end of the note, as in
    /// CommonMark.
    pub body: Range<usize>,
    /// The canonical language the info string names, if any.
    pub language: Option<String>,
}

impl Block {
    pub fn contains(&self, offset: usize) -> bool {
        self.body.start <= offset && offset <= self.body.end
    }
}

/// A fence line: its character, length and info string. The same rule as
/// [`lists::in_code`]: up to three spaces, three or more marks.
pub fn fence(line: &str) -> Option<(char, usize, &str)> {
    let indent = line.len() - line.trim_start_matches(' ').len();
    if indent >= 4 {
        return None;
    }
    let body = line[indent..].trim_end_matches(['\r', ' ', '\t']);
    let ch = body.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let run = body.chars().take_while(|&c| c == ch).count();
    if run < 3 {
        return None;
    }
    Some((ch, run, body[run..].trim()))
}

/// The front matter's end: a `---` first line up to `---` or `...`.
fn front_matter_end(text: &str) -> usize {
    let from = lists::bom(text);
    if !(text[from..].starts_with("---") && lists::line_end(text, from) - from == 3) {
        return from;
    }
    let mut at = lists::line_end(text, from);
    for _ in 0..lists::SCAN_LINES {
        let Some(newline) = text[at..].find('\n') else {
            break;
        };
        let next = at + newline + 1;
        at = lists::line_end(text, next);
        let raw = text[next..at].trim_end();
        if raw == "---" || raw == "..." {
            return at;
        }
    }
    from
}

/// The language a fence's info string names, through the shared alias map
/// (`rs`, `py`, `cs`, `C#` …).
fn language(info: &str) -> Option<String> {
    let word = info.split_whitespace().next()?;
    let word = word.trim_start_matches('{').trim_start_matches('.');
    (!word.is_empty()).then(|| okilum_core::code_language::canonical(word))
}

/// The fenced block whose body holds `offset`, if any. Fence lines are not
/// body. Indented code, blockquote and list-marker fences are not seen as
/// fences here, as in [`lists::in_code`].
pub fn block_at(text: &str, offset: usize) -> Option<Block> {
    let mut start = front_matter_end(text);
    if offset < start {
        return None;
    }
    // (character, length, body start, language)
    let mut open: Option<(char, usize, usize, Option<String>)> = None;
    loop {
        let end = lists::line_end(text, start);
        let line = &text[start..end];
        let next = text[end..].find('\n').map(|at| end + at + 1);
        match &open {
            Some((ch, len, body, lang)) => {
                if fence(line)
                    .is_some_and(|(c, run, info)| c == *ch && run >= *len && info.is_empty())
                {
                    if offset < start {
                        // The last body line ends before its newline.
                        let body_end = lists::line_end(text, lists::line_start(text, start - 1));
                        return (*body < start && offset >= *body).then(|| Block {
                            body: *body..body_end,
                            language: lang.clone(),
                        });
                    }
                    open = None;
                }
            }
            None => {
                if start > offset {
                    return None;
                }
                if let Some((ch, len, info)) = fence(line) {
                    // A backtick fence's info string has no backtick.
                    if !(ch == '`' && info.contains('`')) {
                        open = Some((ch, len, next.unwrap_or(text.len() + 1), language(info)));
                    }
                }
            }
        }
        match next {
            Some(next) => start = next,
            None => break,
        }
    }
    let (_, _, body, language) = open?;
    (body <= text.len() && offset >= body).then_some(Block {
        body: body..text.len(),
        language,
    })
}

/// Ordinary fence inventory for background code-operation metadata. Unlike
/// repeated block_at calls this walks the document once; it never runs from
/// the foreground caret/render path.
pub fn blocks(text: &str) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut start = front_matter_end(text);
    let mut open: Option<(char, usize, usize, Option<String>)> = None;
    loop {
        let end = lists::line_end(text, start);
        let line = &text[start..end];
        let next = text[end..].find('\n').map(|at| end + at + 1);
        if let Some((ch, len, body, language)) = &open {
            if fence(line).is_some_and(|(c, run, info)| c == *ch && run >= *len && info.is_empty())
            {
                if *body < start {
                    blocks.push(Block {
                        body: *body..lists::line_end(text, lists::line_start(text, start - 1)),
                        language: language.clone(),
                    });
                }
                open = None;
            }
        } else if let Some((ch, len, info)) = fence(line) {
            if !(ch == '`' && info.contains('`')) {
                open = Some((ch, len, next.unwrap_or(text.len() + 1), language(info)));
            }
        }
        match next {
            Some(next) => start = next,
            None => break,
        }
    }
    if let Some((_, _, body, language)) = open.filter(|(_, _, body, _)| *body <= text.len()) {
        blocks.push(Block {
            body: body..text.len(),
            language,
        });
    }
    blocks
}

/// The line comment of a language Okilum highlights, if it has one. Unknown
/// and comment-less languages (JSON, CSS, HTML, plain text) get none.
fn line_comment(language: &str) -> Option<&'static str> {
    let token = match language {
        "rust" | "c" | "cpp" | "csharp" | "go" | "java" | "javascript" | "typescript" | "tsx"
        | "kotlin" | "scala" | "swift" | "zig" | "proto" | "php" => "//",
        "python" | "bash" | "ruby" | "yaml" | "toml" | "elixir" | "cmake" | "make" | "graphql" => {
            "#"
        }
        "sql" | "lua" => "--",
        _ => return None,
    };
    // Only a language the embedded highlighter registry knows.
    crate::source_presentation::code_languages::install();
    gpui_component::highlighter::LanguageRegistry::singleton()
        .language(language)
        .map(|_| token)
}

/// One indentation level of the block: a tab when its lines use tabs, else
/// its smallest space indentation (2 to 8), else four spaces.
fn indent_unit(text: &str, block: &Block) -> String {
    let body = &text[block.body.clone()];
    if body.split('\n').any(|line| line.starts_with('\t')) {
        return "\t".into();
    }
    let width = body
        .split('\n')
        .filter(|line| !line.trim().is_empty())
        .map(|line| line.len() - line.trim_start_matches(' ').len())
        .filter(|&width| width > 0)
        .min()
        .map_or(4, |width| width.clamp(2, 8));
    " ".repeat(width)
}

/// One active fenced-code indentation policy per editor session. Source
/// generations deliberately are not the identity: body edits and Undo/Redo
/// must not reinterpret an indentation level we just inserted ourselves.
#[derive(Default)]
pub struct Indentation {
    active: Option<(IndentationKey, String)>,
}

#[derive(PartialEq, Eq)]
struct IndentationKey {
    document: u64,
    prefix: [u8; 32],
    suffix: [u8; 32],
    preference: Option<(usize, bool)>,
}

impl Indentation {
    pub fn clear(&mut self) {
        self.active = None;
    }

    /// Current Reader has no explicit indentation setting and supplies None.
    /// A future explicit Input TabSize must be supplied here too; changing or
    /// unsetting it invalidates the inferred policy, without persisting a new
    /// preference. Soft-tab widths have the Input contract: positive columns.
    pub fn resolve(
        &mut self,
        document: u64,
        text: &str,
        block: &Block,
        preference: Option<gpui_component::input::TabSize>,
    ) -> String {
        use sha2::{Digest, Sha256};
        let preference = preference.map(|tab| {
            assert!(
                tab.hard_tabs || tab.tab_size > 0,
                "soft tab width must be positive"
            );
            (tab.tab_size, tab.hard_tabs)
        });
        // Keep no source text and no global cache. Both sides of the editable
        // body identify this fence: an inserted/deleted closer, changed opener
        // or outside structural edit cannot inherit an earlier fence's unit.
        let key = IndentationKey {
            document,
            prefix: Sha256::digest(&text.as_bytes()[..block.body.start]).into(),
            suffix: Sha256::digest(&text.as_bytes()[block.body.end..]).into(),
            preference,
        };
        if let Some((current, unit)) = &self.active {
            if current == &key {
                return unit.clone();
            }
        }
        let unit = match preference {
            Some((_, true)) => "\t".into(),
            Some((columns, false)) => " ".repeat(columns),
            None => indent_unit(text, block),
        };
        self.active = Some((key, unit.clone()));
        unit
    }
}

/// The document's newline: the first one decides, as the editor does.
fn newline(text: &str) -> &'static str {
    match text.find('\n') {
        Some(at) if at > 0 && text.as_bytes()[at - 1] == b'\r' => "\r\n",
        _ => "\n",
    }
}

fn leading_whitespace(line: &str) -> &str {
    &line[..line.len() - line.trim_start_matches([' ', '\t']).len()]
}

fn closer(open: char) -> Option<char> {
    Some(match open {
        '(' => ')',
        '[' => ']',
        '{' => '}',
        '"' | '\'' | '`' => open,
        _ => return None,
    })
}

/// Characters the typed-text hook looks at in a code block.
fn code_pair_char(ch: char) -> bool {
    matches!(ch, '(' | '[' | '{' | ')' | ']' | '}' | '"' | '\'' | '`')
}

/// What typing `ch` at `selection` inside a block of `language` does instead of plain
/// typing: wrap the selection, type over the closer at the caret, or close a
/// pair. One Undo step takes the whole change back.
///
/// Reads only the caret's line, never the whole note (#3564).
fn typed(
    text: &Text,
    language: Option<&str>,
    selection: Range<usize>,
    ch: char,
) -> Option<TypedEdit> {
    // JS/TS template strings and Go raw strings use backtick delimiters.
    // In other languages backticks remain literal, not a guessed string.
    if ch == '`' && !matches!(language, Some("javascript" | "typescript" | "tsx" | "go")) {
        return None;
    }
    let width = ch.len_utf8();
    if !selection.is_empty() {
        let close = closer(ch)?;
        return Some(TypedEdit {
            insert_typed: false,
            edits: vec![
                (selection.start..selection.start, ch.to_string()),
                (selection.end..selection.end, close.to_string()),
            ],
            selection: selection.start + width..selection.end + width,
        });
    }
    let at = selection.start;
    let prev = rope_text::char_before(text, rope_text::line_start(text, at), at);
    let next = text
        .rope()
        .slice(at..)
        .chars()
        .next()
        .filter(|&c| c != '\r' && c != '\n');
    let over = TypedEdit {
        insert_typed: false,
        edits: Vec::new(),
        selection: at + width..at + width,
    };
    // Go raw strings have no escape sequences: a backslash before their
    // closing backtick must not prevent type-over. Other quotes/pairs keep
    // their existing escape handling.
    let backslashes = rope_text::run_before(text, at, b'\\');
    let raw_go_quote = ch == '`' && language == Some("go");
    if backslashes % 2 == 1 && !raw_go_quote {
        return None;
    }
    if matches!(ch, ')' | ']' | '}') {
        return (next == Some(ch)).then_some(over);
    }
    let close = closer(ch)?;
    // A pair closes only before a space, the line end or closing punctuation.
    let free = next.is_none_or(|c| c.is_whitespace() || ")]},;:".contains(c));
    if matches!(ch, '"' | '\'' | '`') {
        if next == Some(ch) {
            return Some(over);
        }
        // A quote after a word closes a string or is an apostrophe; a Rust
        // lifetime (`&'a`, `<'a>`) is not a quote.
        let rust_lifetime =
            ch == '\'' && language == Some("rust") && matches!(prev, Some('&' | '<'));
        if prev.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == ch)
            || rust_lifetime
            || !free
        {
            return None;
        }
    } else if !free {
        return None;
    }
    Some(TypedEdit {
        insert_typed: false,
        edits: vec![(at..at, format!("{ch}{close}"))],
        selection: at + width..at + width,
    })
}

/// [`typed`] in the language that allows the most: `None` here means no edit
/// in a block of any language. Go is the one whose backtick ignores a
/// backslash; for every other character a named language only refuses more.
fn typed_in_any_language(text: &Text, selection: Range<usize>, ch: char) -> Option<TypedEdit> {
    typed(text, (ch == '`').then_some("go"), selection, ch)
}

/// The fenced block that takes a character typed over `selection`.
fn typing_block(text: &Text, selection: &Range<usize>) -> Option<rope_text::CodeBlock> {
    rope_text::block_at(text, selection.start).filter(|block| block.contains(selection.end))
}

/// Snippet pairing inside a fenced block's body, `markdown` everywhere else.
/// Finding the block scans the note from its start, so it runs only when one
/// of the two has an edit to choose (#3564).
fn typed_in_note(
    text: &Text,
    selection: Range<usize>,
    ch: char,
    markdown: impl FnOnce() -> Option<TypedEdit>,
) -> Option<TypedEdit> {
    if typed_in_any_language(text, selection.clone(), ch).is_none() {
        let edit = markdown()?;
        return typing_block(text, &selection).is_none().then_some(edit);
    }
    match typing_block(text, &selection) {
        Some(block) => typed(text, block.language.as_deref(), selection, ch),
        None => markdown(),
    }
}

/// Whether a Python colon belongs to code, rather than a string/comment.
/// Reuse the pinned component's grammar only for this explicit Enter action,
/// bounded to short snippets and a parse budget. An unavailable/uncertain tree
/// means keep the existing indentation, never guess an additional level.
fn python_code_colon(text: &str, block: &Block, at: usize) -> Option<bool> {
    const MAX_SNIPPET_BYTES: usize = 64 * 1024;
    let body = &text[block.body.clone()];
    if body.len() > MAX_SNIPPET_BYTES || !block.body.contains(&at) {
        return None;
    }
    crate::source_presentation::code_languages::install();
    let config = gpui_component::highlighter::LanguageRegistry::singleton().language("python")?;
    config.language.as_ref()?;
    let mut syntax = gpui_component::highlighter::SyntaxHighlighter::new("python");
    if !syntax.update(
        None,
        &gpui_component::Rope::from_str(body),
        Some(std::time::Duration::from_millis(20)),
    ) {
        return None;
    }
    let local = at - block.body.start;
    let mut node = syntax
        .tree()?
        .root_node()
        .descendant_for_byte_range(local, local + 1)?;
    loop {
        let kind = node.kind();
        // An f-string expression is code even though its outer node is a
        // string. Format specifiers, in contrast, are part of the literal.
        if kind == "interpolation" {
            return Some(true);
        }
        if kind.contains("string") || kind == "comment" || kind == "format_specifier" {
            return Some(false);
        }
        if node.is_error() || node.is_missing() {
            return None;
        }
        let Some(parent) = node.parent() else {
            return Some(true);
        };
        node = parent;
    }
}

/// Enter in a code block: the new line keeps the indentation; after an
/// opening bracket (or `:` in Python) it goes one level deeper, and a closer
/// right at the caret moves to its own line at the old indentation.
pub fn enter(text: &str, block: &Block, selection: Range<usize>, unit: &str) -> Option<ListEdit> {
    let start = lists::line_start(text, selection.start);
    let line_end_offset = lists::line_end(text, lists::line_start(text, selection.end));
    let before = &text[start..selection.start];
    let indent = leading_whitespace(before);
    let after = &text[selection.end..line_end_offset];
    let nl = newline(text);
    let trimmed = before.trim_end();
    let opened = trimmed.chars().next_back();
    let python_opens = opened == Some(':')
        && block.language.as_deref() == Some("python")
        && python_code_colon(text, block, start + trimmed.len() - 1).unwrap_or(false);
    let deeper = matches!(opened, Some('{' | '(' | '[')) || python_opens;
    if !deeper {
        let insert = format!("{nl}{indent}");
        let caret = selection.start + insert.len();
        return Some(ListEdit {
            edits: vec![(selection, insert)],
            selection: caret..caret,
            revert: None,
        });
    }
    let inner = format!("{indent}{unit}");
    let gap = after.len() - after.trim_start_matches([' ', '\t']).len();
    let closes = opened
        .and_then(closer)
        .is_some_and(|close| after[gap..].starts_with(close));
    let (range, insert) = if closes {
        (
            selection.start..selection.end + gap,
            format!("{nl}{inner}{nl}{indent}"),
        )
    } else {
        (selection.clone(), format!("{nl}{inner}"))
    };
    let caret = selection.start + nl.len() + inner.len();
    Some(ListEdit {
        edits: vec![(range, insert)],
        selection: caret..caret,
        revert: None,
    })
}

/// The starts of the lines a command acts on: every line the selection
/// touches (not one it only ends at the start of), only inside the block.
fn selected_lines(text: &str, block: &Block, selection: &Range<usize>) -> Vec<usize> {
    let from = lists::line_start(text, selection.start.max(block.body.start));
    let mut last = selection.end.min(block.body.end);
    if selection.end > selection.start
        && selection.end <= block.body.end
        && last > from
        && lists::line_start(text, last) == last
    {
        last -= 1;
    }
    let mut lines = Vec::new();
    let mut start = from;
    loop {
        lines.push(start);
        let end = lists::line_end(text, start);
        let Some(newline) = text[end..].find('\n') else {
            break;
        };
        start = end + newline + 1;
        if start > last || start > block.body.end {
            break;
        }
    }
    lines
}

/// The selection after `edits`: it keeps covering the same text, the
/// inserted indentation or comment included.
fn mapped(edits: &[Edit], selection: &Range<usize>) -> Range<usize> {
    if selection.is_empty() {
        let at = lists::map_offset(edits, selection.start, true);
        return at..at;
    }
    lists::map_offset(edits, selection.start, false)..lists::map_offset(edits, selection.end, true)
}

/// Tab and Shift+Tab in a code block. With a caret, Tab inserts one level
/// and Shift+Tab outdents its line; with a selection both act on every
/// selected line of the block.
pub fn indent(
    text: &str,
    block: &Block,
    selection: Range<usize>,
    outdent: bool,
    unit: &str,
) -> Option<ListEdit> {
    if selection.is_empty() && !outdent {
        let caret = selection.start + unit.len();
        return Some(ListEdit {
            edits: vec![(selection, unit.to_owned())],
            selection: caret..caret,
            revert: None,
        });
    }
    let mut edits: Vec<Edit> = Vec::new();
    for start in selected_lines(text, block, &selection) {
        let line = &text[start..lists::line_end(text, start)];
        if outdent {
            let remove = if line.starts_with('\t') {
                1
            } else {
                let spaces = line.len() - line.trim_start_matches(' ').len();
                spaces.min(unit.len().max(1))
            };
            if remove > 0 {
                edits.push((start..start + remove, String::new()));
            }
        } else {
            // Input's selected-line indent includes blank lines too. Keeping
            // their indentation lets the next typed line stay at this level.
            edits.push((start..start, unit.to_owned()));
        }
    }
    if edits.is_empty() {
        // Nothing to outdent: the key is still the block's.
        return Some(ListEdit {
            edits,
            selection: selection.clone(),
            revert: None,
        });
    }
    Some(ListEdit {
        selection: mapped(&edits, &selection),
        edits,
        revert: None,
    })
}

/// Cmd/Ctrl+/ in a code block of a known language: comment the selected
/// lines at their common indentation, or uncomment them when every line
/// with text already is. Blank lines stay as they are.
pub fn toggle_comment(text: &str, block: &Block, selection: Range<usize>) -> Option<ListEdit> {
    let token = line_comment(block.language.as_deref()?)?;
    let lines: Vec<(usize, &str)> = selected_lines(text, block, &selection)
        .into_iter()
        .map(|start| (start, &text[start..lists::line_end(text, start)]))
        .filter(|(_, line)| !line.trim().is_empty())
        .collect();
    if lines.is_empty() {
        return None;
    }
    let commented = lines
        .iter()
        .all(|(_, line)| line.trim_start_matches([' ', '\t']).starts_with(token));
    let edits: Vec<Edit> = if commented {
        lines
            .iter()
            .map(|(start, line)| {
                let at = start + leading_whitespace(line).len();
                let mut end = at + token.len();
                if text[end..].starts_with(' ') {
                    end += 1;
                }
                (at..end, String::new())
            })
            .collect()
    } else {
        let column = lines
            .iter()
            .map(|(_, line)| leading_whitespace(line).len())
            .min()
            .unwrap_or(0);
        lines
            .iter()
            .map(|(start, _)| (start + column..start + column, format!("{token} ")))
            .collect()
    };
    Some(ListEdit {
        selection: mapped(&edits, &selection),
        edits,
        revert: None,
    })
}

/// The note editor's typed-text hook: code-block pairing inside a fenced
/// block's body, the Markdown `hook` everywhere else.
pub fn typed_hook(markdown: TypedTextHook) -> TypedTextHook {
    Rc::new(move |input: &TypedText<'_>, cx: &App| {
        let mut chars = input.typed.chars();
        let ch = chars.next()?;
        if chars.next().is_none() && code_pair_char(ch) && reader_ui_state::auto_pair(cx).0 {
            let text = Text::from_rope(input.text.clone());
            return typed_in_note(&text, input.selection.clone(), ch, || markdown(input, cx));
        }
        // Plain typing stays the editor's own: patch 0088 keeps Kit auto-close
        // off while this hook is installed, and claiming the character here
        // would reset the selection after each one and split Undo per key.
        markdown(input, cx)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use okilum_core::source_projection::revision::{reset_work, take_work, Work};
    use okilum_shell_editor::reader_editor::format::pairs::Pairing;

    /// The scanner only: which offsets are a block's body.
    #[test]
    fn the_body_is_between_the_fences_only() {
        let text = "intro\n```rust\nlet a = 1;\n```\nafter";
        let block = block_at(text, text.find("let").unwrap()).unwrap();
        assert_eq!(&text[block.body.clone()], "let a = 1;");
        assert_eq!(block.language.as_deref(), Some("rust"));
        assert_eq!(block_at(text, 0), None, "prose");
        assert_eq!(
            block_at(text, text.find("```rust").unwrap() + 3),
            None,
            "opener"
        );
        assert_eq!(block_at(text, text.rfind("```").unwrap()), None, "closer");
        assert_eq!(block_at(text, text.find("after").unwrap()), None);
        // Aliases and the alias map's canonical names.
        for (fence, language) in [
            ("rs", "rust"),
            ("py", "python"),
            ("cs", "csharp"),
            ("C#", "csharp"),
        ] {
            let text = format!("```{fence} title\nx\n```");
            assert_eq!(
                block_at(&text, text.len() - 5).unwrap().language.as_deref(),
                Some(language)
            );
        }
        // An unclosed fence runs to the end; two backticks are no fence.
        let text = "```js\nfoo(";
        assert_eq!(&text[block_at(text, text.len()).unwrap().body], "foo(");
        assert_eq!(block_at("``\nfoo", 5), None);
        // Front matter is not a fence; an empty block has no body.
        assert_eq!(block_at("---\na: 1\n---\nx", 9), None);
        assert_eq!(block_at("```\n```", 3), None);
        // CRLF: the body ends before the carriage return.
        let text = "```py\r\nx = 1\r\n```\r\n";
        assert_eq!(&text[block_at(text, 9).unwrap().body], "x = 1");
    }

    const ALL_PAIRS: Pairing = Pairing {
        fences: true,
        brackets: true,
        markdown: true,
    };

    /// The hook's decision before #3564 (`ffa3ed098`), verbatim but for its
    /// inputs: it copied the note and walked it again inside a block.
    fn typed_before_3564(text: &Text, selection: Range<usize>, ch: char) -> Option<TypedEdit> {
        if code_pair_char(ch) && rope_text::block_at(text, selection.start).is_some() {
            let flat: &str = text;
            if let Some(block) =
                block_at(flat, selection.start).filter(|block| block.contains(selection.end))
            {
                return typed_before_3564_in(flat, &block, selection, ch);
            }
        }
        crate::reader_editor_format::typed_text(text, selection, ch, ALL_PAIRS)
    }

    fn typed_before_3564_in(
        text: &str,
        block: &Block,
        selection: Range<usize>,
        ch: char,
    ) -> Option<TypedEdit> {
        if ch == '`'
            && !matches!(
                block.language.as_deref(),
                Some("javascript" | "typescript" | "tsx" | "go")
            )
        {
            return None;
        }
        let width = ch.len_utf8();
        if !selection.is_empty() {
            let close = closer(ch)?;
            return Some(TypedEdit {
                insert_typed: false,
                edits: vec![
                    (selection.start..selection.start, ch.to_string()),
                    (selection.end..selection.end, close.to_string()),
                ],
                selection: selection.start + width..selection.end + width,
            });
        }
        let at = selection.start;
        let before = &text[lists::line_start(text, at)..at];
        let prev = before.chars().next_back();
        let next = text[at..]
            .chars()
            .next()
            .filter(|&c| c != '\r' && c != '\n');
        let over = TypedEdit {
            insert_typed: false,
            edits: Vec::new(),
            selection: at + width..at + width,
        };
        let backslashes = before.chars().rev().take_while(|&c| c == '\\').count();
        let raw_go_quote = ch == '`' && block.language.as_deref() == Some("go");
        if backslashes % 2 == 1 && !raw_go_quote {
            return None;
        }
        if matches!(ch, ')' | ']' | '}') {
            return (next == Some(ch)).then_some(over);
        }
        let close = closer(ch)?;
        let free = next.is_none_or(|c| c.is_whitespace() || ")]},;:".contains(c));
        if matches!(ch, '"' | '\'' | '`') {
            if next == Some(ch) {
                return Some(over);
            }
            let rust_lifetime = ch == '\''
                && block.language.as_deref() == Some("rust")
                && matches!(prev, Some('&' | '<'));
            if prev.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == ch)
                || rust_lifetime
                || !free
            {
                return None;
            }
        } else if !free {
            return None;
        }
        Some(TypedEdit {
            insert_typed: false,
            edits: vec![(at..at, format!("{ch}{close}"))],
            selection: at + width..at + width,
        })
    }

    fn typed_now(text: &Text, selection: Range<usize>, ch: char) -> Option<TypedEdit> {
        typed_in_note(text, selection.clone(), ch, || {
            crate::reader_editor_format::typed_text(text, selection, ch, ALL_PAIRS)
        })
    }

    #[test]
    fn issue3564_typed_pairs_decide_as_before_at_every_offset() {
        type Parts = (bool, Vec<Edit>, Range<usize>);
        let parts = |edit: Option<TypedEdit>| -> Option<Parts> {
            edit.map(|edit| (edit.insert_typed, edit.edits, edit.selection))
        };
        let body = "f(a) \\\" x' &'a <' \\` `r` [é]. {} \"s\";\n\n  don't\\\\' (";
        let mut notes: Vec<String> = ["", "rust", "go", "js", "tsx", "py", "nope"]
            .iter()
            .map(|info| format!("it's (a). \"b\"\n```{info}\n{body}\n```\nend) 'q' *m* `c`"))
            .collect();
        notes.push(notes[2].replace('\n', "\r\n"));
        notes.push(format!("\u{feff}{}", notes[1]));
        notes.push(format!("---\nk: (v)\n---\n~~~go\n{body}"));
        // `in_code` reads the first line as an opener, `block_at` does not.
        notes.push("``` a`b\n```\nx .y (.z\n```\nx .y (.z".into());
        let (mut edits, mut none) = (0, 0);
        for note in &notes {
            let text = Text::from(note.as_str());
            let offsets: Vec<usize> = (0..=note.len())
                .filter(|&at| note.is_char_boundary(at))
                .collect();
            for (ix, &start) in offsets.iter().enumerate() {
                let far = offsets[(ix + 40).min(offsets.len() - 1)];
                let near = offsets[(ix + 2).min(offsets.len() - 1)];
                for selection in [start..start, start..near, start..far] {
                    for ch in ['(', '[', '{', ')', ']', '}', '"', '\'', '`'] {
                        let before = parts(typed_before_3564(&text, selection.clone(), ch));
                        let now = parts(typed_now(&text, selection.clone(), ch));
                        assert_eq!(now, before, "{ch:?} at {selection:?} in {note:?}");
                        if now.is_some() {
                            edits += 1;
                        } else {
                            none += 1;
                        }
                    }
                }
            }
        }
        assert!(edits > 1000 && none > 1000, "{edits} edits, {none} none");
    }

    /// Bytes the installed hook scans and copies for `ch` typed at `at`.
    fn hook_work(note: &str, at: usize, ch: char, cx: &mut gpui::TestAppContext) -> (bool, Work) {
        cx.update(|cx| {
            let rope = gpui_component::Rope::from_str(note);
            let hook = typed_hook(crate::reader_editor_format::typed_hook());
            let typed = ch.to_string();
            reset_work();
            let edit = hook(
                &TypedText {
                    typed: &typed,
                    selection: at..at,
                    text: &rope,
                },
                cx,
            );
            (edit.is_some(), take_work())
        })
    }

    #[gpui::test]
    fn issue3564_a_quote_or_bracket_that_pairs_nothing_scans_no_note(
        cx: &mut gpui::TestAppContext,
    ) {
        let prose = "plain prose line\n".repeat(8 * 1024);
        for (tail, ch) in [("don", '\''), ("say \"hi", '"'), ("f(x", ')')] {
            let note = format!("{prose}{tail}");
            let (edited, work) = hook_work(&note, note.len(), ch, cx);
            assert!(!edited, "{tail}{ch}");
            assert!(work.scanned_bytes < 256, "{tail}{ch}: {work:?}");
        }
        // Inside a block too, where the note was also copied.
        let note = format!("{prose}```rust\nlet a = b");
        let (edited, work) = hook_work(&note, note.len(), '\'', cx);
        assert!(!edited);
        assert!(work.scanned_bytes < 256, "{work:?}");
        // Control: a pair needs to know where it is, and the scan is counted.
        let note = format!("{prose}call");
        let (edited, work) = hook_work(&note, note.len(), '(', cx);
        assert!(edited);
        assert!(work.scanned_bytes >= prose.len(), "{work:?}");
    }

    #[test]
    fn issue3564_pairing_in_a_block_never_copies_the_note() {
        let prose = "plain prose line\n".repeat(8 * 1024);
        let note = format!("{prose}```rust\ncall\n```\n{prose}");
        let at = prose.len() + "```rust\ncall".len();
        let text = Text::from_rope(gpui_component::Rope::from_str(&note));
        reset_work();
        let now = typed_now(&text, at..at, '(').unwrap();
        let work = take_work();
        assert_eq!(now.edits, [(at..at, "()".to_owned())]);
        assert_eq!(work.flattened_bytes, 0);
        assert!(work.scanned_bytes < note.len(), "one scan: {work:?}");
        // Control: the old path copied all of it, and the counter sees that.
        reset_work();
        assert!(typed_before_3564(&text, at..at, '(').is_some());
        assert_eq!(take_work().flattened_bytes, note.len());
    }

    fn marked(text: &str) -> (String, Range<usize>) {
        if let Some(at) = text.find('|') {
            return (text.replacen('|', "", 1), at..at);
        }
        let start = text.find('[').unwrap();
        let end = text.find(']').unwrap() - 1;
        (text.replacen('[', "", 1).replacen(']', "", 1), start..end)
    }

    /// Replace the note (no history) and place the marked caret or selection.
    #[test]
    fn python_literal_enter_uses_grammar_with_code_and_unknown_controls() {
        for (body, expected) in [
            ("# note:|", Some(false)),
            ("value = \"label:|tail\"", Some(false)),
            ("value = \"\"\"first\nlabel:|tail\n\"\"\"", Some(false)),
            ("value = f\"{item:|>10}\"", Some(false)),
            ("if ready:|", Some(true)),
            ("def run():|", Some(true)),
            ("value = f\"{call({'key':|1})}\"", Some(true)),
        ] {
            let (text, selection) = marked(&format!("```py\n{body}\n```"));
            let at = selection.start - 1;
            let block = block_at(&text, at).unwrap();
            assert_eq!(python_code_colon(&text, &block, at), expected, "{body}");
        }
        let body = format!("{}# note:", " ".repeat(64 * 1024));
        let text = format!("```py\n{body}\n```");
        let at = text.rfind(':').unwrap();
        let block = block_at(&text, at).unwrap();
        assert_eq!(
            python_code_colon(&text, &block, at),
            None,
            "oversized snippets do not parse on Enter"
        );
    }

    fn stable_unit(
        state: &mut Indentation,
        document: u64,
        text: &str,
        preference: Option<gpui_component::input::TabSize>,
    ) -> String {
        let block = block_at(text, text.find("act()").unwrap()).unwrap();
        state.resolve(document, text, &block, preference)
    }

    #[test]
    fn stable_code_indent_identity_covers_document_and_fence_structure() {
        let original = "# Identity\n```py\nif ok:\n  act()\n```\n";
        let indented = original.replace("  act()", "    act()");
        let mut state = Indentation::default();
        assert_eq!(stable_unit(&mut state, 1, original, None), "  ");
        assert_eq!(
            stable_unit(&mut state, 1, &indented, None),
            "  ",
            "own indentation is not a new policy"
        );
        assert_eq!(
            stable_unit(&mut state, 2, &indented, None),
            "    ",
            "document session changed"
        );
        state.clear();
        assert_eq!(stable_unit(&mut state, 1, original, None), "  ");
        let changed_opener = indented.replacen("```py", "```python", 1);
        assert_eq!(
            stable_unit(&mut state, 1, &changed_opener, None),
            "    ",
            "opener changed"
        );
        state.clear();
        assert_eq!(stable_unit(&mut state, 1, original, None), "  ");
        let changed_closer = indented.replace("\n```\n", "\n````\n");
        assert_eq!(
            stable_unit(&mut state, 1, &changed_closer, None),
            "    ",
            "closer changed"
        );
        state.clear();
        assert_eq!(stable_unit(&mut state, 1, original, None), "  ");
        let inserted_closer = indented.replace("    act()", "    act()\n```\nprose");
        assert_eq!(
            stable_unit(&mut state, 1, &inserted_closer, None),
            "    ",
            "an inserted closer cannot borrow the old boundary"
        );
    }

    #[test]
    fn stable_code_indent_explicit_preference_changes_invalidate_inference() {
        use gpui_component::input::TabSize;
        let original = "```py\nif ok:\n  act()\n```\n";
        let indented = original.replace("  act()", "    act()");
        let mut state = Indentation::default();
        assert_eq!(stable_unit(&mut state, 1, original, None), "  ");
        assert_eq!(
            stable_unit(
                &mut state,
                1,
                &indented,
                Some(TabSize {
                    tab_size: 3,
                    hard_tabs: false
                })
            ),
            "   "
        );
        assert_eq!(
            stable_unit(
                &mut state,
                1,
                &indented,
                Some(TabSize {
                    tab_size: 8,
                    hard_tabs: true
                })
            ),
            "\t"
        );
        assert_eq!(
            stable_unit(&mut state, 1, &indented, None),
            "    ",
            "clearing the override re-detects current source"
        );
    }
}
