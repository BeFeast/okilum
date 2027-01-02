//! Pure (GPUI-free) deep-link routing, landing state and caret coordinate
//! calculations for the Reader (#1049, #3241).

use okilum_core::deep_link::Position;
use std::time::Duration;

/// How long a landing highlight stays.
pub const FLASH_DURATION: Duration = Duration::from_millis(1200);

pub const FRAGMENT_IN_EDITOR: &str =
    "Headings and blocks are found in the reading view. The note is open for editing.";

/// The editor caret a link places once its note is open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditLanding {
    /// The note preparation it waits for; `None` waits for the window's
    /// restored editor (a new window that was left editing).
    pub generation: Option<u64>,
    pub rel: String,
    pub line: Option<u32>,
    pub column: Option<u32>,
    pub fragment: bool,
}

impl EditLanding {
    pub fn for_created_note(generation: u64, rel: &str) -> Self {
        Self {
            generation: Some(generation),
            rel: rel.to_owned(),
            line: None,
            column: None,
            fragment: false,
        }
    }

    pub fn for_link(generation: Option<u64>, rel: &str, position: &Position) -> Self {
        Self {
            generation,
            rel: rel.to_owned(),
            line: position.line,
            column: position.column,
            fragment: has_fragment(position),
        }
    }

    pub fn action(&self) -> EditorLandingAction {
        match self.line {
            Some(line) => EditorLandingAction::MoveCaret {
                line,
                column: self.column,
            },
            None if self.fragment => EditorLandingAction::Notice(FRAGMENT_IN_EDITOR),
            None => EditorLandingAction::None,
        }
    }
}

/// What the editor should do once a linked note is open for editing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditorLandingAction {
    MoveCaret { line: u32, column: Option<u32> },
    Notice(&'static str),
    None,
}

/// Where the reading view should land once a linked note is rendered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReaderLanding {
    Top,
    Line(u32),
}

/// Routing decision for opening a deep link in the current Reader state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpenLinkRoute {
    /// Already editing the link's note: act in place without reloading.
    SameEditingNote(EditorLandingAction),
    /// Editing a different note: save/open the link's note, then re-enter the editor.
    SwitchEditingNote,
    /// In the reading view: open the note with its resolved fragment and landing.
    Reader {
        fragment: Option<String>,
        landing: Option<ReaderLanding>,
    },
}

/// Routing decision for the initial link of a newly opened window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FirstLinkRoute {
    /// Bare note link: already landed.
    Noop,
    /// Open immediately through the ordinary link path.
    OpenLink,
    /// Defer until the window's restored editor comes back.
    DeferRestoredEditor(EditLanding),
}

/// Resolve a link's `#heading` or `#^block` fragment, preferring `heading`.
pub fn position_fragment(position: &Position) -> Option<String> {
    position
        .heading
        .clone()
        .or_else(|| position.block.as_ref().map(|block| format!("^{block}")))
}

pub fn has_fragment(position: &Position) -> bool {
    position.heading.is_some() || position.block.is_some()
}

/// Route an external link given whether the Reader is currently editing and
/// whether the target note is already the selected file.
///
/// A fragment and a line together: the line wins.
pub fn route_open_link(is_editing: bool, same_file: bool, position: &Position) -> OpenLinkRoute {
    let fragment = position_fragment(position);
    let line = position.line;
    if is_editing {
        if same_file {
            let action = match line {
                Some(line) => EditorLandingAction::MoveCaret {
                    line,
                    column: position.column,
                },
                None if fragment.is_some() => EditorLandingAction::Notice(FRAGMENT_IN_EDITOR),
                None => EditorLandingAction::None,
            };
            OpenLinkRoute::SameEditingNote(action)
        } else {
            OpenLinkRoute::SwitchEditingNote
        }
    } else {
        let fragment = fragment.filter(|_| line.is_none());
        let landing = match line {
            Some(line) => Some(ReaderLanding::Line(line)),
            None if fragment.is_none() => Some(ReaderLanding::Top),
            None => None,
        };
        OpenLinkRoute::Reader { fragment, landing }
    }
}

/// Route a new window's first link.
pub fn route_first_link(
    rel: &str,
    position: &Position,
    retarget_restored_editor: bool,
) -> FirstLinkRoute {
    if *position == Position::default() {
        return FirstLinkRoute::Noop;
    }
    if !retarget_restored_editor {
        return FirstLinkRoute::OpenLink;
    }
    FirstLinkRoute::DeferRestoredEditor(EditLanding::for_link(None, rel, position))
}

/// Consume a generation-bound [`EditLanding`] if it matches `generation`,
/// returning it only when the Reader is ready to re-enter editing on `current_rel`.
pub fn take_prepared_edit_landing(
    pending: &mut Option<EditLanding>,
    generation: u64,
    is_editing: bool,
    current_rel: &str,
) -> Option<EditLanding> {
    let landing = pending.take_if(|l| l.generation == Some(generation))?;
    if is_editing || current_rel != landing.rel {
        return None;
    }
    Some(landing)
}

/// Consume a restored-editor [`EditLanding`] (`generation == None`), returning
/// it only when `current_rel` still matches its target note.
pub fn take_restored_edit_landing(
    pending: &mut Option<EditLanding>,
    current_rel: &str,
) -> Option<EditLanding> {
    let landing = pending.take_if(|l| l.generation.is_none())?;
    if landing.rel != current_rel {
        return None;
    }
    Some(landing)
}

/// Build a deep-link [`Position`] for a heading target.
pub fn heading_position(heading: String) -> Position {
    Position {
        heading: Some(heading),
        ..Default::default()
    }
}

/// Build a 1-based deep-link [`Position`] from a 0-based editor caret coordinate.
pub fn caret_position(line_zero_based: u32, character_zero_based: u32) -> Position {
    Position {
        line: Some(line_zero_based + 1),
        column: Some(character_zero_based + 1),
        ..Default::default()
    }
}

/// Convert a 1-based `(line, column)` link target to a 0-based editor
/// `(line, character)` coordinate, clamped to `lines_len`.
pub fn clamp_caret_position(line: u32, column: Option<u32>, lines_len: usize) -> (u32, u32) {
    let zero_line = line.saturating_sub(1);
    let character = column.unwrap_or(1).saturating_sub(1);
    let last = lines_len.saturating_sub(1) as u32;
    (zero_line.min(last), character)
}

/// Next serial number for a Reader landing flash highlight.
pub fn next_flash_serial(current: Option<(usize, u64)>) -> u64 {
    current.map_or(0, |(_, serial)| serial.wrapping_add(1))
}

/// Whether `current` still refers to the flash highlight identified by `serial`.
pub fn flash_matches_serial(current: Option<(usize, u64)>, serial: u64) -> bool {
    current.is_some_and(|(_, current_serial)| current_serial == serial)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn position_fragment_prefers_heading_and_prefixes_block() {
        let both = Position {
            heading: Some("Intro".into()),
            block: Some("blk-1".into()),
            ..Default::default()
        };
        assert_eq!(position_fragment(&both).as_deref(), Some("Intro"));

        let block_only = Position {
            block: Some("blk-1".into()),
            ..Default::default()
        };
        assert_eq!(position_fragment(&block_only).as_deref(), Some("^blk-1"));
        assert_eq!(position_fragment(&Position::default()), None);
    }

    #[test]
    fn route_open_link_in_reader_prefers_line_over_fragment() {
        assert_eq!(
            route_open_link(false, false, &Position::default()),
            OpenLinkRoute::Reader {
                fragment: None,
                landing: Some(ReaderLanding::Top),
            }
        );

        let heading = Position {
            heading: Some("Section".into()),
            ..Default::default()
        };
        assert_eq!(
            route_open_link(false, false, &heading),
            OpenLinkRoute::Reader {
                fragment: Some("Section".into()),
                landing: None,
            }
        );

        let line_and_heading = Position {
            line: Some(12),
            heading: Some("Section".into()),
            ..Default::default()
        };
        assert_eq!(
            route_open_link(false, false, &line_and_heading),
            OpenLinkRoute::Reader {
                fragment: None,
                landing: Some(ReaderLanding::Line(12)),
            }
        );
    }

    #[test]
    fn route_open_link_in_editor_handles_same_and_other_note() {
        let line = Position {
            line: Some(5),
            column: Some(3),
            ..Default::default()
        };
        assert_eq!(
            route_open_link(true, true, &line),
            OpenLinkRoute::SameEditingNote(EditorLandingAction::MoveCaret {
                line: 5,
                column: Some(3),
            })
        );

        let block = Position {
            block: Some("abc".into()),
            ..Default::default()
        };
        assert_eq!(
            route_open_link(true, true, &block),
            OpenLinkRoute::SameEditingNote(EditorLandingAction::Notice(FRAGMENT_IN_EDITOR))
        );

        assert_eq!(
            route_open_link(true, true, &Position::default()),
            OpenLinkRoute::SameEditingNote(EditorLandingAction::None)
        );
        assert_eq!(
            route_open_link(true, false, &line),
            OpenLinkRoute::SwitchEditingNote
        );
    }

    #[test]
    fn route_first_link_handles_bare_direct_and_restored_editor() {
        assert_eq!(
            route_first_link("a.md", &Position::default(), true),
            FirstLinkRoute::Noop
        );

        let pos = Position {
            line: Some(4),
            column: Some(2),
            ..Default::default()
        };
        assert_eq!(
            route_first_link("a.md", &pos, false),
            FirstLinkRoute::OpenLink
        );
        assert_eq!(
            route_first_link("a.md", &pos, true),
            FirstLinkRoute::DeferRestoredEditor(EditLanding {
                generation: None,
                rel: "a.md".into(),
                line: Some(4),
                column: Some(2),
                fragment: false,
            })
        );
    }

    #[test]
    fn take_prepared_and_restored_edit_landings_respect_generation_and_rel() {
        let mut pending = Some(EditLanding::for_created_note(7, "notes/a.md"));
        assert_eq!(
            take_prepared_edit_landing(&mut pending, 6, false, "notes/a.md"),
            None
        );
        assert!(pending.is_some());

        let taken = take_prepared_edit_landing(&mut pending, 7, false, "notes/a.md");
        assert!(taken.is_some());
        assert!(pending.is_none());

        let mut mismatch = Some(EditLanding::for_created_note(9, "notes/a.md"));
        assert_eq!(
            take_prepared_edit_landing(&mut mismatch, 9, false, "notes/b.md"),
            None
        );
        assert!(mismatch.is_none());

        let mut restored = Some(EditLanding::for_link(
            None,
            "notes/a.md",
            &Position {
                heading: Some("H".into()),
                ..Default::default()
            },
        ));
        let landing = take_restored_edit_landing(&mut restored, "notes/a.md").unwrap();
        assert_eq!(
            landing.action(),
            EditorLandingAction::Notice(FRAGMENT_IN_EDITOR)
        );
        assert!(restored.is_none());
    }

    #[test]
    fn caret_and_heading_positions_and_clamping() {
        assert_eq!(
            heading_position("Title".into()),
            Position {
                heading: Some("Title".into()),
                ..Default::default()
            }
        );
        assert_eq!(
            caret_position(0, 4),
            Position {
                line: Some(1),
                column: Some(5),
                ..Default::default()
            }
        );
        assert_eq!(clamp_caret_position(1, None, 10), (0, 0));
        assert_eq!(clamp_caret_position(0, Some(0), 10), (0, 0));
        assert_eq!(clamp_caret_position(50, Some(7), 10), (9, 6));
        assert_eq!(clamp_caret_position(3, Some(2), 0), (0, 1));
    }

    #[test]
    fn flash_serial_progression_wraps_and_matches() {
        assert_eq!(next_flash_serial(None), 0);
        assert_eq!(next_flash_serial(Some((2, 0))), 1);
        assert_eq!(next_flash_serial(Some((2, u64::MAX))), 0);
        assert!(flash_matches_serial(Some((2, 5)), 5));
        assert!(!flash_matches_serial(Some((2, 5)), 6));
        assert!(!flash_matches_serial(None, 0));
    }
}
