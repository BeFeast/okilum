//! Read mode LanguageTool highlights (#3928) and corrections via Edit (#3930).
use super::*;
use gpui_component::menu::PopupMenu;
use okilum_core::spellcheck::{wants_check, Action, Mode};
use okilum_shell_text::reader_spellcheck::{
    add_offer_items, apply_in_editor, build_offer_popup, validate_pre_edit, ReadCorrection,
    ReadIgnore, ReadOffer, ReadSpelling, Refused, Shown, STALE_TOAST,
};

fn pick_cb(
    r: WeakEntity<Reader>,
) -> impl Fn(ReadCorrection, &mut Window, &mut App) + Clone + 'static {
    move |c, w, cx| {
        let _ = r.update(cx, |r, cx| r.apply_read_correction(&c, w, cx));
    }
}

fn ignore_cb(r: WeakEntity<Reader>) -> impl Fn(ReadIgnore, &mut Window, &mut App) + 'static {
    move |i, _, cx| {
        let _ = r.update(cx, |r, cx| r.ignore_read_spelling(&i, cx));
    }
}

pub(super) fn context_menu(
    menu: PopupMenu,
    r: &WeakEntity<Reader>,
    pos: Point<Pixels>,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let offer = r.upgrade().and_then(|e| {
        let s = e.read(cx);
        let (seg, off) = s.pressed_text_segment(pos)?;
        s.read_spelling_offer(seg, off, cx)
    });
    match offer {
        Some(o) => add_offer_items(menu, o, pick_cb(r.clone()), ignore_cb(r.clone())).separator(),
        None => menu,
    }
}

impl Reader {
    pub(super) fn sync_reader_spellcheck(&mut self, cx: &mut Context<Self>) {
        let s = okilum_shell_kit::reader_ui_state::spellcheck(cx);
        let p = &self.pane;
        let shown = (!p.editing.is_some() && !p.use_html && wants_check(&s, Mode::Read))
            .then(|| {
                Some(Shown {
                    path: p.current_rel.clone(),
                    checked: p
                        .link_original_source
                        .clone()
                        .or_else(|| p.note_canonical_source.clone())?,
                    shown: p.link_rendered_source.clone()?,
                    content: p.content.clone(),
                    color: s
                        .active(Mode::Read, Action::Show)
                        .then(|| okilum_shell_kit::brand::palette(cx).warning),
                })
            })
            .flatten();
        ReadSpelling::sync(self, |this| &mut this.spellcheck, shown, cx);
    }

    fn read_spelling_offer(&self, seg: usize, off: usize, cx: &App) -> Option<ReadOffer> {
        let p = &self.pane;
        if p.editing.is_some() || p.use_html {
            return None;
        }
        self.spellcheck.offer_for_press(
            &p.current_rel,
            p.note_canonical_source.as_ref(),
            &p.content,
            seg,
            off,
            cx,
        )
    }

    pub(super) fn open_read_spelling_menu(
        &mut self,
        pos: Point<Pixels>,
        seg: usize,
        off: usize,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(offer) = self.read_spelling_offer(seg, off, cx) else {
            return;
        };
        let popup = build_offer_popup(
            offer,
            pick_cb(cx.entity().downgrade()),
            ignore_cb(cx.entity().downgrade()),
            |r: &mut Self, cx| {
                r.file_menu = None;
                cx.notify();
            },
            w,
            cx,
        );
        self.file_menu = Some((popup, pos));
        cx.notify();
    }

    /// Ignore: hide this rule on this word for the session, here and in Edit
    /// (#3947). Nothing is sent and the note is not changed.
    pub(crate) fn ignore_read_spelling(&mut self, ignore: &ReadIgnore, cx: &mut Context<Self>) {
        okilum_shell_kit::spellcheck_service::ignore(&ignore.rule_id, &ignore.word, cx);
        self.file_menu = None;
        self.spellcheck.drop_ignored(cx);
        cx.notify();
    }

    pub(crate) fn apply_read_correction(
        &mut self,
        c: &ReadCorrection,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), Refused> {
        let res = (|| {
            validate_pre_edit(
                c,
                self.pane.editing.is_some(),
                &self.pane.current_rel,
                self.pane.note_canonical_source.as_deref(),
            )?;
            self.file_menu = None;
            self.toggle_source(w, cx);
            let input = self
                .pane
                .editing
                .as_ref()
                .filter(|e| e.is_markdown())
                .ok_or(Refused::NotEditable)?
                .input()
                .clone();
            input.update(cx, |s, cx| apply_in_editor(c, s, w, cx))
        })();
        if let Err(why) = res {
            if !matches!(why, Refused::NotEditable | Refused::Editing) {
                diagnostic_error!("Spelling: Read correction refused ({why:?})");
                reader_toast::transient(STALE_TOAST, w, cx);
            }
        }
        res
    }
}

#[cfg(all(feature = "reader-test-support", not(test)))]
impl reader_outline::fixture::ReaderMut<'_, '_> {
    pub fn seed_read_spelling(
        &mut self,
        checked: okilum_core::spellcheck::languagetool::Checked,
    ) -> (usize, Option<String>, Option<String>) {
        self.reader.sync_reader_spellcheck(self.cx);
        self.reader.spellcheck.set_result_for_test(checked);
        self.reader.sync_reader_spellcheck(self.cx);
        let p = &self.reader.pane;
        (
            p.content.read(self.cx).spell_mark_ranges().len(),
            p.link_original_source.as_deref().map(str::to_owned),
            p.link_rendered_source.as_deref().map(str::to_owned),
        )
    }
    pub fn read_spelling_offer_at(&mut self, off: usize) -> Option<ReadOffer> {
        let p = &self.reader.pane;
        self.reader.spellcheck.offer_at(
            &p.current_rel,
            p.note_canonical_source.as_ref()?,
            p.link_rendered_source.as_deref()?,
            off,
        )
    }
    pub fn apply_read_spelling(&mut self, c: &ReadCorrection) -> Result<(), Refused> {
        self.reader.apply_read_correction(c, self.window, self.cx)
    }
}
