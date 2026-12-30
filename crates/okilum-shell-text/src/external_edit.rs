//! Pure external-editor planning, block sync rules, and session state for
//! «Open block in external editor» (#1993, epic #3241).
use crate::code_comforts::{self, Block};
use gpui::App;
use okilum_shell_editor::reader_editor::lists;
use okilum_shell_platform::open_in;
use okilum_shell_platform::platform::labels::Os;
use std::ffi::OsString;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// How often an open block's file is checked for a save.
pub const POLL: Duration = Duration::from_millis(400);
/// A bigger file is not a code block's edit; it is not read.
pub const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;

static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);

// ---------------------------------------------------------------------------
// Which editor, and how it is started.

/// A started editor: the program, its arguments (never a shell) and its name
/// for menus and toasts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Launch {
    pub label: String,
    program: OsString,
    args: Vec<OsString>,
}

/// Editors that need a terminal: Okilum has none to give them, so `$EDITOR`
/// naming one is skipped rather than started invisibly.
const TERMINAL_EDITORS: &[&str] = &[
    "vi", "vim", "nvim", "view", "nano", "pico", "emacs", "ed", "ex", "micro", "hx", "helix",
    "kak", "joe", "ne", "mg", "jed", "mcedit", "less", "more",
];

/// `$VISUAL` / `$EDITOR` as a program and its arguments, split on spaces
/// (no shell), when it names a windowed editor.
fn env_editor(value: &OsString) -> Option<(OsString, Vec<OsString>)> {
    let value = value.to_str()?;
    let mut words = value.split_whitespace();
    let program = words.next()?;
    let name = Path::new(program)
        .file_stem()?
        .to_str()?
        .to_ascii_lowercase();
    if TERMINAL_EDITORS.contains(&name.as_str()) {
        return None;
    }
    Some((program.into(), words.map(OsString::from).collect()))
}

/// The editor for `path`: a detected one (its label, program and arguments
/// with the file), else `$VISUAL`, else `$EDITOR`, else the system's default.
pub fn plan(
    detected: Option<(&str, (PathBuf, Vec<OsString>))>,
    env: [Option<OsString>; 2],
    os: Os,
    path: &Path,
) -> Launch {
    if let Some((label, (program, args))) = detected {
        return Launch {
            label: label.into(),
            program: program.into(),
            args,
        };
    }
    if let Some((program, mut args)) = env.iter().flatten().find_map(env_editor) {
        args.push(path.into());
        let label = Path::new(&program)
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_else(|| "external editor".into());
        return Launch {
            label,
            program,
            args,
        };
    }
    let (label, program, mut args): (&str, &str, Vec<OsString>) = match os {
        Os::Mac => ("TextEdit", "/usr/bin/open", vec!["-t".into()]),
        Os::Windows => ("Notepad", "notepad.exe", Vec::new()),
        Os::Linux => ("default editor", "xdg-open", Vec::new()),
    };
    args.push(path.into());
    Launch {
        label: label.into(),
        program: program.into(),
        args,
    }
}

/// The «Open in» default editor (#1400) of this run, or none.
pub type Preferred = Option<&'static open_in::Editor>;

pub fn current_plan(preferred: Preferred, path: &Path) -> Launch {
    plan(
        preferred.map(|editor| (editor.label, editor.command(path))),
        [std::env::var_os("VISUAL"), std::env::var_os("EDITOR")],
        Os::CURRENT,
        path,
    )
}

/// The name the context menu and the toasts use for the editor.
pub fn editor_label(cx: &App) -> String {
    current_plan(open_in::preferred(cx), Path::new("block.txt")).label
}

pub fn spawn(launch: &Launch) -> anyhow::Result<()> {
    let mut command = std::process::Command::new(&launch.program);
    let mut child = okilum_shell_platform::child_dir::apply(&mut command)
        .args(&launch.args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    // Some launchers stay as long as the editor; reap off the executor.
    std::thread::Builder::new()
        .name("external-block-reaper".into())
        .spawn(move || {
            let _ = child.wait();
        })?;
    Ok(())
}

// ---------------------------------------------------------------------------
// The block and its file: pure text rules.

/// The opening fence's character and length, for a body that starts after it.
pub fn opening_fence(text: &str, body: &Range<usize>) -> Option<(char, usize)> {
    let start = lists::line_start(text, body.start.checked_sub(1)?);
    let line = &text[start..lists::line_end(text, start)];
    code_comforts::fence(line).map(|(ch, run, _)| (ch, run))
}

/// The note's newline: the first one decides, as the editor does.
pub fn newline(text: &str) -> &'static str {
    match text.find('\n') {
        Some(at) if at > 0 && text.as_bytes()[at - 1] == b'\r' => "\r\n",
        _ => "\n",
    }
}

/// The file an editor gets: the body and a final newline, as editors expect.
pub fn export(body: &str, newline: &str) -> String {
    format!("{body}{newline}")
}

/// The body a saved file stands for: without a byte-order mark and the final
/// newline, in the note's line endings.
pub fn import(file: &str, newline: &str) -> String {
    let file = file.strip_prefix('\u{feff}').unwrap_or(file);
    let file = file
        .strip_suffix("\r\n")
        .or_else(|| file.strip_suffix('\n'))
        .unwrap_or(file);
    let lf = file.replace("\r\n", "\n");
    if newline == "\r\n" {
        lf.replace('\n', "\r\n")
    } else {
        lf
    }
}

/// Whether one of `body`'s lines would close a fence of `ch` × `len`.
fn closes_fence(body: &str, (ch, len): (char, usize)) -> bool {
    body.split('\n').any(|line| {
        code_comforts::fence(line)
            .is_some_and(|(c, run, info)| c == ch && run >= len && info.is_empty())
    })
}

/// The body of the block this edit belongs to, in the note's current text:
/// where it was, unchanged; or, when text before it moved it, the one block
/// whose body is still exactly the same. `None` when it changed, is gone or
/// is no longer one block.
fn locate(text: &str, range: &Range<usize>, body: &str) -> Option<Range<usize>> {
    let is_block = |range: &Range<usize>| {
        text.get(range.clone()) == Some(body)
            && code_comforts::block_at(text, range.start).is_some_and(|block| block.body == *range)
    };
    if is_block(range) {
        return Some(range.clone());
    }
    if body.is_empty() {
        return None;
    }
    let mut found = text
        .match_indices(body)
        .map(|(at, _)| at..at + body.len())
        .filter(is_block);
    let first = found.next()?;
    found.next().is_none().then_some(first)
}

/// What a save in the editor does to the note.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The file says what the block already says.
    Unchanged,
    /// Replace the block's body at `range` with `body`.
    Apply { range: Range<usize>, body: String },
    /// The block changed in Okilum, is gone or is ambiguous.
    Conflict,
    /// A line of the edited code would end the block.
    ClosesFence,
}

pub fn decide(
    text: &str,
    range: &Range<usize>,
    body: &str,
    fence: (char, usize),
    file: &str,
) -> Outcome {
    let new = import(file, newline(text));
    if new == body {
        return Outcome::Unchanged;
    }
    let Some(range) = locate(text, range, body) else {
        return Outcome::Conflict;
    };
    // A local fence edit changes the block's boundaries even if its body
    // stayed identical. Do not validate a new save against a stale fence.
    if opening_fence(text, &range) != Some(fence) {
        return Outcome::Conflict;
    }
    if closes_fence(&new, fence) {
        return Outcome::ClosesFence;
    }
    Outcome::Apply { range, body: new }
}

/// A file name an editor shows in its tab: the note's name, safe on every
/// file system.
pub fn file_stem(note: &str) -> String {
    let stem = Path::new(note)
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    let clean: String = stem
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.') {
                c
            } else {
                '-'
            }
        })
        .take(60)
        .collect();
    let clean = clean.trim_matches(['.', ' ']).to_owned();
    if clean.is_empty() {
        "code block".into()
    } else {
        clean
    }
}

// ---------------------------------------------------------------------------
// Open blocks of one note editor.

/// One block open in an external editor.
pub struct Session {
    pub id: u64,
    /// Removed with everything in it when the session ends.
    _directory: tempfile::TempDir,
    pub file: PathBuf,
    pub label: String,
    /// The block's body in the note at the last sync, and its text then.
    pub range: Range<usize>,
    pub body: String,
    pub fence: (char, usize),
    /// The file's bytes as last written or handled: a poll that finds them
    /// again has nothing to do.
    pub seen: Vec<u8>,
}

impl Session {
    pub fn start(text: &str, block: &Block, note: &str) -> anyhow::Result<Self> {
        let fence = opening_fence(text, &block.body)
            .ok_or_else(|| anyhow::anyhow!("the code block has no opening fence"))?;
        let body = text[block.body.clone()].to_owned();
        let directory = tempfile::Builder::new().prefix("okilum-block-").tempdir()?;
        let extension = okilum_core::code_language::file_extension(block.language.as_deref());
        let file = directory
            .path()
            .join(format!("{}.{extension}", file_stem(note)));
        let contents = export(&body, newline(text));
        std::fs::write(&file, &contents)?;
        Ok(Self {
            id: NEXT_SESSION.fetch_add(1, Ordering::Relaxed),
            _directory: directory,
            file,
            label: String::new(),
            range: block.body.clone(),
            body,
            fence,
            seen: contents.into_bytes(),
        })
    }

    /// Whether this session edits the block whose body is `body` in `text`:
    /// the block it last synced, still unchanged, or one at its old place.
    pub fn edits(&self, text: &str, body: &Range<usize>) -> bool {
        locate(text, &self.range, &self.body).as_ref() == Some(body)
            || (self.range.start <= body.end && body.start <= self.range.end)
    }
}

/// The blocks a note editor has open externally.
#[derive(Default)]
pub struct Sessions(pub Vec<Session>);

impl Sessions {
    pub fn get(&mut self, id: u64) -> Option<&mut Session> {
        self.0.iter_mut().find(|session| session.id == id)
    }

    /// Whether the block whose body is `body` is open externally.
    pub fn holds(&self, text: &str, body: &Range<usize>) -> bool {
        self.0.iter().any(|session| session.edits(text, body))
    }
}

/// Facts for the editor's context menu: the caret is in a code block's body,
/// and whether that block is open externally.
pub fn menu_fact(text: &str, cursor: usize, sessions: Option<&Sessions>) -> Option<bool> {
    let block = code_comforts::block_at(text, cursor)?;
    Some(sessions.is_some_and(|sessions| sessions.holds(text, &block.body)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    const RS: (char, usize) = ('`', 3);

    #[test]
    fn the_file_round_trips_the_body_in_the_notes_line_endings() {
        assert_eq!(export("fn a() {}", "\n"), "fn a() {}\n");
        assert_eq!(import("fn a() {}\n", "\n"), "fn a() {}");
        assert_eq!(import("fn a() {}", "\n"), "fn a() {}", "no final newline");
        assert_eq!(import("a\n\n", "\n"), "a\n", "an added blank line stays");
        assert_eq!(import("\u{feff}a\r\nb\r\n", "\n"), "a\nb");
        assert_eq!(import("a\nb\n", "\r\n"), "a\r\nb");
        let body = "  a\r\n\tb";
        assert_eq!(import(&export(body, "\r\n"), "\r\n"), body);
    }

    #[test]
    fn a_save_applies_to_its_block_only() {
        let text = "# T\n\n```rust\nfn a() {}\n```\n\n```rust\nfn b() {}\n```\n";
        let range = text.find("fn a").unwrap()..text.find("fn a").unwrap() + 9;
        assert_eq!(
            decide(text, &range, "fn a() {}", RS, "fn a() {\n    1\n}\n"),
            Outcome::Apply {
                range: range.clone(),
                body: "fn a() {\n    1\n}".into()
            }
        );
        assert_eq!(
            decide(text, &range, "fn a() {}", RS, "fn a() {}\n"),
            Outcome::Unchanged,
            "a save without a change"
        );
        // Text above moved the block: the same unique body is still found.
        let moved = format!("Intro.\n{text}");
        let Outcome::Apply { range: found, .. } =
            decide(&moved, &range, "fn a() {}", RS, "fn a() { 2 }\n")
        else {
            panic!("moved block");
        };
        assert_eq!(&moved[found], "fn a() {}");
    }

    #[test]
    fn a_changed_missing_or_ambiguous_block_is_a_conflict() {
        let text = "```py\nx = 1\n```\n";
        let range = 6..11;
        assert_eq!(
            decide(text, &range, "x = 1", ('`', 3), "x = 2\n"),
            Outcome::Apply {
                range: range.clone(),
                body: "x = 2".into()
            },
            "positive control"
        );
        let changed = "```py\nx = 10\n```\n";
        assert_eq!(
            decide(changed, &range, "x = 1", RS, "x = 2\n"),
            Outcome::Conflict
        );
        assert_eq!(
            decide("x = 1\n", &range, "x = 1", RS, "x = 2\n"),
            Outcome::Conflict
        );
        let twice = "Intro\n```py\nx = 1\n```\n```py\nx = 1\n```\n";
        assert_eq!(
            decide(twice, &range, "x = 1", RS, "x = 2\n"),
            Outcome::Conflict,
            "two equal blocks: no guess"
        );
        // The same text outside a block is not the block.
        let prose = "Intro x = 1\n```py\nx = 1\n```\n";
        assert!(matches!(
            decide(prose, &range, "x = 1", RS, "x = 2\n"),
            Outcome::Apply { .. }
        ));
    }

    #[test]
    fn code_that_would_end_the_fence_is_refused() {
        let text = "```md\nx\n```\n";
        let range = 6..7;
        assert_eq!(
            decide(text, &range, "x", RS, "x\n```\nafter\n"),
            Outcome::ClosesFence
        );
        assert!(
            matches!(
                decide(text, &range, "x", RS, "x\n``\n```js\n"),
                Outcome::Apply { .. }
            ),
            "shorter runs and opening fences are code"
        );
        assert!(matches!(
            decide("~~~~\nx\n~~~~\n", &(5..6), "x", ('~', 4), "```\n~~~\n"),
            Outcome::Apply { .. }
        ));
    }

    #[test]
    fn a_changed_fence_conflicts_even_when_the_body_is_unchanged() {
        for (fence, current) in [
            (('`', 4), "```md\nx\n```\n"),
            (('`', 3), "````md\nx\n````\n"),
            (('`', 3), "~~~md\nx\n~~~\n"),
        ] {
            let at = current.find('x').unwrap();
            assert_eq!(
                decide(current, &(at..at + 1), "x", fence, "x\n```\nafter\n"),
                Outcome::Conflict,
                "a changed delimiter cannot use the session's old fence"
            );
        }
        let current = "````md\nx\n````\n";
        assert!(
            matches!(
                decide(current, &(7..8), "x", ('`', 4), "x\n```\nafter\n"),
                Outcome::Apply { .. }
            ),
            "three backticks stay code inside an unchanged four-backtick fence"
        );
    }

    #[test]
    fn the_file_name_is_safe_and_names_the_note() {
        assert_eq!(file_stem("Projects/Plan: v2.md"), "Plan- v2");
        assert_eq!(file_stem("Заметка.md"), "Заметка");
        assert_eq!(file_stem("..md"), "code block");
        assert_eq!(file_stem(""), "code block");
    }

    #[test]
    fn the_editor_is_a_detected_one_then_a_windowed_env_editor_then_the_system() {
        let path = Path::new("/tmp/x/Note.rs");
        let zed = plan(
            Some(("Zed", ("/bin/zed".into(), vec![path.into()]))),
            [Some("gedit".into()), None],
            Os::Linux,
            path,
        );
        assert_eq!(zed.label, "Zed");
        assert_eq!(zed.program, OsString::from("/bin/zed"));
        assert_eq!(zed.args, [OsString::from("/tmp/x/Note.rs")]);
        let visual = plan(
            None,
            [Some("/usr/bin/gedit -s".into()), Some("vim".into())],
            Os::Linux,
            path,
        );
        assert_eq!(visual.label, "gedit");
        assert_eq!(visual.program, OsString::from("/usr/bin/gedit"));
        assert_eq!(visual.args, ["-s", "/tmp/x/Note.rs"].map(OsString::from));
        // A terminal editor needs a terminal Okilum doesn't have.
        let system = plan(
            None,
            [Some("nvim".into()), Some("vi".into())],
            Os::Linux,
            path,
        );
        assert_eq!(system.program, OsString::from("xdg-open"));
        let mac = plan(None, [None, None], Os::Mac, path);
        assert_eq!((mac.label.as_str(), mac.args.len()), ("TextEdit", 2));
        assert_eq!(mac.args[0], OsString::from("-t"));
        assert_eq!(plan(None, [None, None], Os::Windows, path).label, "Notepad");
    }

    #[test]
    fn the_menu_fact_needs_a_code_block() {
        let text = "a\n```\nb\n```\n";
        assert_eq!(menu_fact(text, 0, None), None);
        assert_eq!(menu_fact(text, 6, None), Some(false));
    }
}
