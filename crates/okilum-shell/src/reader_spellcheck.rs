//! Read mode LanguageTool highlights (#3928); see
//! `okilum_shell_text::reader_spellcheck`.
use super::*;
use okilum_core::spellcheck::{Action, Mode};
use okilum_shell_text::reader_spellcheck::{ReadSpelling, Shown};

impl Reader {
    pub(super) fn sync_reader_spellcheck(&mut self, cx: &mut Context<Self>) {
        let shown = self.reader_spelling_shown(cx);
        ReadSpelling::sync(self, |this| &mut this.spellcheck, shown, cx);
    }

    fn reader_spelling_shown(&self, cx: &App) -> Option<Shown> {
        let settings = okilum_shell_kit::reader_ui_state::spellcheck(cx);
        if self.pane.editing.is_some()
            || self.pane.use_html
            || !settings.active(Mode::Read, Action::Show)
        {
            return None;
        }
        Some(Shown {
            path: self.pane.current_rel.clone(),
            checked: (self.pane.link_original_source.clone())
                .or_else(|| self.pane.note_canonical_source.clone())?,
            shown: self.pane.link_rendered_source.clone()?,
            content: self.pane.content.clone(),
            color: okilum_shell_kit::brand::palette(cx).warning,
        })
    }
}
