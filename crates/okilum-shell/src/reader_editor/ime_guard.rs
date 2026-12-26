//! IME guard (#1637). While an input method composes, and for a short settle
//! after it commits, Enter, Space and Tab run no editor automation: no list
//! continuation, no completion accept, no wrapping. Preedit text runs no
//! transform rule. Text an input method commits is ordinary typing, so a `/`
//! or `[[` it commits still opens its menu.
//!
//! The editor input records the commit on the executor clock and keeps its
//! own Enter (indent carry, completion menu) and Tab (inline completion)
//! quiet for the settle (patch 0086). Every Okilum autoformat asks
//! [`Reader::ime_allows`] before it changes the text.
use super::*;

/// How long after an IME commit Enter, Space and Tab still belong to the
/// composition. Some input methods deliver the key that confirmed a
/// candidate after the commit; without the settle it also continued the
/// list, a doubled bullet (Tolaria #850, #1076).
pub const IME_SETTLE: std::time::Duration = std::time::Duration::from_millis(500);

/// What would start an automatic edit or open a menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code, reason = "Space is constructed by #1638")]
pub enum Trigger {
    /// List continuation, completion accept.
    Enter,
    /// Wrapping and inline autoformat.
    Space,
    /// List indent, completion accept.
    Tab,
    /// Text that arrived, typed or committed: transform rules and menu
    /// triggers such as `/` and `[[`. Held only while it is preedit.
    Text,
}

/// The policy, apart from the editor: `settling` covers the composition and
/// the settle after its commit.
pub fn allows(trigger: Trigger, composing: bool, settling: bool) -> bool {
    match trigger {
        Trigger::Text => !composing,
        Trigger::Enter | Trigger::Space | Trigger::Tab => !composing && !settling,
    }
}

impl Reader {
    /// Whether `trigger` may run editor automation in the note editor now.
    pub(crate) fn ime_allows(&self, trigger: Trigger, cx: &App) -> bool {
        let Some(editing) = &self.pane.editing else {
            return false;
        };
        let input = editing.input.read(cx);
        allows(trigger, input.ime_composing(), input.ime_settling(cx))
    }
}
