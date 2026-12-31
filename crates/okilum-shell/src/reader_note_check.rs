use super::*;
use okilum_shell_text::note_check;

impl Reader {
    pub(super) fn can_check_note(&self) -> bool {
        self.project_navigation.section == reader_project_navigation::Section::Reader
            && self.pane.file_preview.is_none()
            && !self.pane.built_in_document
            && self
                .active_timeline()
                .is_none_or(|timeline| timeline.selected.is_none())
            && self
                .pane
                .editing
                .as_ref()
                .map_or(self.pane.note_canonical_source.is_some(), |editing| {
                    editing.is_markdown()
                })
    }

    pub(super) fn check_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_check_note() {
            return;
        }
        let editing = self.source_input();
        let snapshot = editing
            .as_ref()
            .map(|input| input.read(cx).source_snapshot());
        let stamp = snapshot.as_ref().map(|snapshot| snapshot.stamp);
        let displayed = self.pane.note_canonical_source.clone();
        let rope = snapshot.map(|snapshot| snapshot.text.rope().clone());
        let vault = self.vault.clone();
        let paths_complete = vault.paths_complete();
        let from = self.pane.current_rel.clone();
        let ticket = self.pane.navigation_ticket();
        let same_source = move |reader: &Reader, cx: &App| {
            reader.pane.navigation_ticket() == ticket
                && reader.can_check_note()
                && match (&editing, stamp, reader.source_input()) {
                    (Some(input), Some(stamp), Some(current)) => {
                        *input == current && current.read(cx).source_stamp() == stamp
                    }
                    (None, None, None) => displayed
                        .as_ref()
                        .zip(reader.pane.note_canonical_source.as_ref())
                        .is_some_and(|(before, now)| Arc::ptr_eq(before, now)),
                    _ => false,
                }
        };
        let displayed = self.pane.note_canonical_source.clone();
        reader_toast::transient("Checking note…", window, cx);
        self.pane.note_check_task = Some(cx.spawn_in(window, async move |reader, cx| {
            let (source, findings) = cx
                .background_executor()
                .spawn(async move {
                    let source: Arc<str> = rope
                        .map(|rope| Arc::from(rope.to_string()))
                        .or(displayed)
                        .unwrap_or_default();
                    let findings = note_check::check(&source, &vault, &from);
                    (source, findings)
                })
                .await;
            let _ = reader.update_in(cx, |this, window, cx| {
                if !same_source(this, cx) {
                    return;
                }
                let reader = cx.weak_entity();
                note_check::show(
                    findings,
                    paths_complete,
                    window,
                    cx,
                    move |finding, window, cx| {
                        let _ = reader.update(cx, |this, cx| {
                            if !same_source(this, cx) {
                                reader_toast::transient(
                                    "The note changed. Check it again.",
                                    window,
                                    cx,
                                );
                                return;
                            }
                            if let Some(editing) = &this.pane.editing {
                                editing.input().update(cx, |input, cx| {
                                    input.set_selected_range(finding.range.clone(), cx)
                                });
                                editing.scroll_line_to_top(finding.line - 1, cx);
                            } else {
                                note_check::show_source(&source, finding, window, cx);
                                if let (Some(rendered), Ok(line)) = (
                                    this.pane.link_rendered_source.clone(),
                                    u32::try_from(finding.line),
                                ) {
                                    let source = source.clone();
                                    let reader = cx.weak_entity();
                                    cx.spawn(async move |_, cx| {
                                        let block = cx
                                            .background_executor()
                                            .spawn(async move {
                                                okilum_core::deep_link::reader_block(
                                                    &source, &rendered, line,
                                                )
                                            })
                                            .await;
                                        if let Some(block) = block {
                                            let _ = reader.update(cx, |this, cx| {
                                                if this.pane.navigation_ticket() == ticket
                                                    && this.pane.editing.is_none()
                                                {
                                                    this.jump_to_block(block, cx);
                                                }
                                            });
                                        }
                                    })
                                    .detach();
                                }
                            }
                        });
                    },
                );
            });
        }));
    }
}
