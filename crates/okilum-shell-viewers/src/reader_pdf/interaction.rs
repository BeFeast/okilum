//! PDF pane controls and in-memory text interaction.
use super::*;

const SEARCH_LIMIT: usize = 10_000;

impl PdfViewer {
    pub(super) fn render_password(
        &mut self,
        wrong: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if std::mem::take(&mut self.focus_password) {
            window.focus(&self.password_focus, cx);
        }
        let focus = self.password_focus.clone();
        let viewer = cx.entity();
        let register_input = canvas(
            |_, _, _| {},
            move |bounds, _, window, cx| {
                window.handle_input(&focus, ElementInputHandler::new(bounds, viewer), cx);
            },
        )
        .absolute()
        .size_full();
        let bullets = self.password_entry.display();
        let empty = bullets.is_empty();
        let focused = self.password_focus.is_focused(window);
        let border = if focused {
            cx.theme().ring
        } else {
            cx.theme().border
        };
        let saving = self.save_password_prompt.is_some();
        let prompt = if let Some(copy) = &self.save_password_prompt {
            format!(
                "Enter the owner password to save a copy without encryption to {}",
                copy.destination.display()
            )
        } else if self.owner_prompt {
            "Enter the owner password to remove restrictions.".to_owned()
        } else {
            "This PDF is password-protected.".to_owned()
        };
        v_flex()
            .id("pdf-password-prompt")
            .p_6()
            .gap_3()
            .child(prompt)
            .when(wrong, |pane| pane.child("Incorrect password"))
            .child(
                div()
                    .id("pdf-password")
                    .relative()
                    .track_focus(&self.password_focus)
                    .w(px(300.))
                    .h(px(32.))
                    .px_2()
                    .flex()
                    .items_center()
                    .overflow_hidden()
                    .border_1()
                    .border_color(border)
                    .rounded_md()
                    .on_click(
                        cx.listener(|this, _, window, cx| window.focus(&this.password_focus, cx)),
                    )
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        let shortcut =
                            event.keystroke.modifiers.control || event.keystroke.modifiers.platform;
                        match (event.keystroke.key.as_str(), shortcut) {
                            ("enter", false) => this.unlock(window, cx),
                            ("backspace", false) => this.password_entry.backspace(),
                            ("a", true) => this.password_entry.select_all(),
                            ("v", true) => {
                                if let Some(text) =
                                    cx.read_from_clipboard().and_then(|item| item.text())
                                {
                                    this.password_entry
                                        .replace(None, &zeroize::Zeroizing::new(text));
                                }
                            }
                            _ => return,
                        }
                        cx.stop_propagation();
                        cx.notify();
                    }))
                    .text_color(if empty {
                        cx.theme().muted_foreground
                    } else {
                        cx.theme().foreground
                    })
                    .child(if empty {
                        "Password".to_owned()
                    } else {
                        bullets
                    })
                    .child(register_input),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("pdf-unlock")
                            .primary()
                            .label(if saving {
                                "Save unlocked copy"
                            } else {
                                "Unlock"
                            })
                            .on_click(cx.listener(|this, _, window, cx| this.unlock(window, cx))),
                    )
                    .child(
                        Button::new("pdf-default-app")
                            .label("Open with default app")
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Ok(url) = url::Url::from_file_path(&this.path) {
                                    cx.open_url(url.as_str());
                                }
                            })),
                    )
                    .when(self.owner_prompt || saving, |row| {
                        row.child(Button::new("pdf-cancel-owner").label("Cancel").on_click(
                            cx.listener(|this, _, window, cx| {
                                this.password_entry.clear();
                                if this.save_password_prompt.take().is_some() {
                                    window.focus(&this.focus, cx);
                                    cx.notify();
                                } else {
                                    this.owner_prompt = false;
                                    this.open(cx);
                                }
                            }),
                        ))
                    }),
            )
            .into_any_element()
    }

    fn unlock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.save_password_prompt.is_some() {
            if !self.password_entry.is_empty() {
                let copy = self.save_password_prompt.take().unwrap();
                let password = self.password_entry.submit();
                window.focus(&self.focus, cx);
                self.save_unlocked(copy, password, window, cx);
            }
        } else if matches!(self.state, State::Locked { .. }) {
            self.password = Some(self.password_entry.submit());
            self.open(cx);
        }
    }

    pub fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.state, State::Ready(_)) {
            self.find_open = true;
            self.find_input
                .update(cx, |input, cx| input.focus(window, cx));
            self.run_find(cx);
        }
    }

    pub(super) fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.find_open = false;
        self.search = None;
        self.matches.clear();
        self.active_match = None;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    pub(super) fn run_find(&mut self, cx: &mut Context<Self>) {
        self.search = None;
        self.matches.clear();
        self.active_match = None;
        cx.notify();
        let term: Arc<str> = self.find_input.read(cx).value().trim().into();
        let Some(document) = self
            .document
            .clone()
            .filter(|_| self.find_open && !term.is_empty())
        else {
            return;
        };
        self.search = Some(cx.spawn(async move |this, cx| {
            let mut matches = Vec::new();
            for index in 0..document.sizes().len() {
                let limit = SEARCH_LIMIT - matches.len();
                if limit == 0 {
                    break;
                }
                let document = document.clone();
                let term = term.clone();
                matches.extend(
                    cx.background_executor()
                        .spawn(async move { document.find_on_page(index, &term, limit) })
                        .await,
                );
            }
            let _ = this.update(cx, |this, cx| {
                this.search = None;
                this.matches = matches;
                this.find_step(1, cx);
            });
        }));
    }

    pub(super) fn find_step(&mut self, direction: i32, cx: &mut Context<Self>) {
        let count = self.matches.len();
        if count > 0 {
            let next = self
                .active_match
                .map_or(if direction < 0 { count - 1 } else { 0 }, |index| {
                    (index as i32 + direction).rem_euclid(count as i32) as usize
                });
            self.active_match = Some(next);
            let hit = &self.matches[next];
            let page = hit.page;
            let offset = if let State::Ready(sizes) = &self.state {
                self.geometry(sizes).map_or(px(0.), |geometry| {
                    geometry.page(page).height * hit.boxes[0].top
                })
            } else {
                px(0.)
            };
            self.restore = None;
            self.pane.list.scroll_to(ListOffset {
                item_ix: page,
                offset_in_item: (offset - px(130.)).max(px(0.)),
            });
        }
        cx.notify();
    }

    pub(super) fn render_controls(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut row = h_flex().px_3().py_1().gap_2().flex_none();
        if let Some(toggle) = self.render_outline_toggle(cx) {
            row = row.child(toggle);
        }
        if self.find_open {
            let text: SharedString = if self.search.is_some() {
                "Searching…".into()
            } else if let Some(active) = self.active_match {
                let more = if self.matches.len() == SEARCH_LIMIT {
                    "+"
                } else {
                    ""
                };
                format!("{} of {}{more}", active + 1, self.matches.len()).into()
            } else if !self.find_input.read(cx).value().trim().is_empty() {
                "No matches".into()
            } else {
                "".into()
            };
            row = row
                .child(
                    div()
                        .w(px(210.))
                        .child(Input::new(&self.find_input).small()),
                )
                .child(text)
                .child(
                    Button::new("pdf-previous")
                        .small()
                        .label("Previous")
                        .disabled(self.matches.is_empty())
                        .on_click(cx.listener(|this, _, _, cx| this.find_step(-1, cx))),
                )
                .child(
                    Button::new("pdf-next")
                        .small()
                        .label("Next")
                        .disabled(self.matches.is_empty())
                        .on_click(cx.listener(|this, _, _, cx| this.find_step(1, cx))),
                )
                .child(
                    Button::new("pdf-close-find")
                        .small()
                        .label("Close")
                        .on_click(cx.listener(|this, _, window, cx| this.close_find(window, cx))),
                );
        } else {
            row = row.child(
                Button::new("pdf-find")
                    .small()
                    .icon(IconName::Search)
                    .tooltip("Find in PDF")
                    .on_click(cx.listener(|this, _, window, cx| this.open_find(window, cx))),
            );
        }
        if self.selection.is_some() && self.copy_allowed() {
            row = row.child(
                Button::new("pdf-copy")
                    .small()
                    .label("Copy")
                    .on_click(cx.listener(|this, _, _, cx| this.copy_selection(cx))),
            );
        }
        if let Some(info) = self.encryption {
            let permissions = info.permissions;
            let mut restrictions = Vec::new();
            if !permissions.print {
                restrictions.push("printing");
            }
            if !permissions.copy {
                restrictions.push("copying");
            }
            if !permissions.modify {
                restrictions.push("editing");
            }
            if !restrictions.is_empty() {
                row = row
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("Restricted: {}", restrictions.join(", "))),
                    )
                    .child(
                        Button::new("pdf-owner-unlock")
                            .small()
                            .label("Use owner password")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.remember_position(cx);
                                this.owner_prompt = true;
                                this.focus_password = true;
                                this.state = State::Locked { wrong: false };
                                cx.notify();
                            })),
                    );
            }
        }
        row.when(self.tool_running, |row| row.child("Working…"))
            .into_any_element()
    }

    pub(super) fn copy_allowed(&self) -> bool {
        self.encryption.is_none_or(|info| info.permissions.copy)
    }

    pub(super) fn copy_selection(&self, cx: &mut App) {
        if !matches!(self.state, State::Ready(_)) || !self.copy_allowed() {
            return;
        }
        let Some((page, a, b)) = self.selection else {
            return;
        };
        let Some(glyphs) = self.glyphs.get(&page) else {
            return;
        };
        let Some(range) = glyphs.get(a.min(b)..=a.max(b)) else {
            return;
        };
        let text: String = range.iter().filter_map(|glyph| glyph.text).collect();
        if !text.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    pub(super) fn decorate_page(
        &self,
        ix: usize,
        page: Div,
        viewer: WeakEntity<Self>,
    ) -> AnyElement {
        let selection = self.selection.filter(|(page, _, _)| *page == ix);
        let glyphs = self.glyphs.get(&ix).cloned();
        let first = self.matches.partition_point(|hit| hit.page < ix);
        let end = self.matches.partition_point(|hit| hit.page <= ix);
        let matches: Vec<_> = self.matches[first..end]
            .iter()
            .enumerate()
            .flat_map(|(index, hit)| hit.boxes.iter().map(move |bounds| (first + index, *bounds)))
            .collect();
        let current = self.active_match;
        let hit_glyphs = glyphs.clone();
        let page_bounds = Rc::new(Cell::new(Bounds::default()));
        let measured = page_bounds.clone();
        let menu_viewer = viewer.clone();
        let decorated = page.relative().child(
            canvas(
                move |bounds, _, _| measured.set(bounds),
                move |bounds, _, window, _| {
                    let clip = window.content_mask().bounds;
                    if let Some(hit_glyphs) = hit_glyphs.clone() {
                        let start = viewer.clone();
                        let start_glyphs = hit_glyphs.clone();
                        window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                            if phase != DispatchPhase::Bubble
                                || event.button != MouseButton::Left
                                || !bounds.contains(&event.position)
                                || !clip.contains(&event.position)
                            {
                                return;
                            }
                            let index = nearest_glyph(&start_glyphs, bounds, event.position, true);
                            let _ = start.update(cx, |this, cx| {
                                window.focus(&this.focus, cx);
                                this.selection = index.map(|i| (ix, i, i));
                                this.dragging = index.is_some();
                                cx.notify();
                            });
                        });
                        let drag = viewer.clone();
                        window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                            if phase != DispatchPhase::Bubble
                                || event.pressed_button != Some(MouseButton::Left)
                            {
                                return;
                            }
                            let _ = drag.update(cx, |this, cx| {
                                if let Some((page, anchor, end)) =
                                    this.selection.filter(|_| this.dragging)
                                {
                                    if page == ix {
                                        if let Some(index) = nearest_glyph(
                                            &hit_glyphs,
                                            bounds,
                                            event.position,
                                            false,
                                        )
                                        .filter(|i| *i != end)
                                        {
                                            this.selection = Some((page, anchor, index));
                                            cx.notify();
                                        }
                                    }
                                }
                            });
                        });
                        let release = viewer.clone();
                        window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                            if phase == DispatchPhase::Bubble && event.button == MouseButton::Left {
                                let _ = release.update(cx, |this, _| {
                                    this.dragging = false;
                                });
                            }
                        });
                    }
                    for (index, rect) in &matches {
                        let color = if Some(*index) == current {
                            0xffdc73
                        } else {
                            0xffedb4
                        };
                        // A translucent overlay keeps the glyphs visible.
                        window.paint_quad(fill(
                            pixel_box(bounds, *rect),
                            gpui::rgba((color << 8) | 0xb0),
                        ));
                    }
                    if let (Some((_, a, b)), Some(glyphs)) = (selection, &glyphs) {
                        if let Some(range) = glyphs.get(a.min(b)..=a.max(b)) {
                            for rect in range.iter().filter_map(|glyph| glyph.bounds) {
                                window.paint_quad(fill(
                                    pixel_box(bounds, rect),
                                    gpui::rgba(0x478ef966),
                                ));
                            }
                        }
                    }
                },
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full(),
        );
        decorated
            .id(("pdf-context-page", ix))
            .context_menu(move |menu, window, cx| {
                let bounds = page_bounds.get();
                let position = window.mouse_position();
                let image = bounds.contains(&position).then(|| tools::ImagePoint {
                    page: ix,
                    x: (position.x - bounds.origin.x) / bounds.size.width,
                    y: (position.y - bounds.origin.y) / bounds.size.height,
                });
                Self::build_tools_menu(menu_viewer.clone(), menu, image, cx)
            })
            .into_any_element()
    }
}

fn pixel_box(page: Bounds<Pixels>, rect: TextBox) -> Bounds<Pixels> {
    Bounds {
        origin: point(
            page.origin.x + page.size.width * rect.left,
            page.origin.y + page.size.height * rect.top,
        ),
        size: size(
            page.size.width * (rect.right - rect.left),
            page.size.height * (rect.bottom - rect.top),
        ),
    }
}

fn nearest_glyph(
    glyphs: &[Glyph],
    page: Bounds<Pixels>,
    cursor: Point<Pixels>,
    strict: bool,
) -> Option<usize> {
    glyphs
        .iter()
        .enumerate()
        .filter_map(|(index, glyph)| {
            let rect = pixel_box(page, glyph.bounds?);
            let x = (rect.left() - cursor.x)
                .max(cursor.x - rect.right())
                .max(px(0.))
                .as_f32();
            let y = (rect.top() - cursor.y)
                .max(cursor.y - rect.bottom())
                .max(px(0.))
                .as_f32();
            (!strict || (x <= 5. && y <= 5.)).then_some((index, x * x + 4. * y * y))
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(index, _)| index)
}
