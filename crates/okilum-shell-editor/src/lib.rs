//! Pure Markdown editor transformations below the okilum app crate (#3515,
//! epic #3241): list continuation, list indent/outdent and code fence
//! assistance. Every function takes the source text and a selection and
//! returns minimal edits; the app crate (`okilum-shell`, binary `okilum`)
//! owns Reader actions, `EditorState`, IME, Undo and saving.
//!
//! Module names match their former paths in the app crate, so test names stay
//! the same (`reader_editor::lists::tests::…`,
//! `reader_editor::format::fences::tests::…`).
#[allow(dead_code)]
pub mod document_newlines;
pub mod editor_ext;
pub use editor_ext::host_os;
mod line_hits;
pub mod line_numbers;
pub mod live_preview_host;
pub mod projection;
pub mod reader_editor;
#[allow(dead_code)]
pub mod text_boundary;
