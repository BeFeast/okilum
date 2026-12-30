//! Code-block actions. Copy is distinct from Markdown selection/copy.
use crate::prelude::*;
use gpui_base::{text::CodeBlock, POPUP_PRIORITY};
use okilum_core::code_language;
use okilum_shell_kit::file_glyph;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;

/// One active language card per rendered markdown surface.
struct LanguageCardSession {
    owner: Cell<Option<usize>>,
    glyphs: RefCell<Vec<(usize, Bounds<Pixels>)>>,
}

fn language_card_session(window: &Window) -> Rc<LanguageCardSession> {
    thread_local! {
        static SESSIONS: RefCell<HashMap<EntityId, Rc<LanguageCardSession>>> = RefCell::new(HashMap::new());
    }
    let view = window.current_view();
    SESSIONS.with(|sessions| {
        sessions
            .borrow_mut()
            .entry(view)
            .or_insert_with(|| {
                Rc::new(LanguageCardSession {
                    owner: Cell::new(None),
                    glyphs: RefCell::new(Vec::new()),
                })
            })
            .clone()
    })
}

fn register_language_glyph(session: &LanguageCardSession, offset: usize, trigger: Bounds<Pixels>) {
    let mut glyphs = session.glyphs.borrow_mut();
    if let Some(entry) = glyphs.iter_mut().find(|(o, _)| *o == offset) {
        *entry = (offset, trigger);
    } else {
        glyphs.push((offset, trigger));
    }
}

fn foreign_glyph_hovered(
    session: &LanguageCardSession,
    offset: usize,
    pointer: Point<Pixels>,
) -> bool {
    session
        .glyphs
        .borrow()
        .iter()
        .any(|(other, bounds)| *other != offset && bounds.contains(&pointer))
}

struct CopyState {
    value: SharedString,
    copied: bool,
    generation: u64,
    language_hover: Rc<Cell<LanguageHover>>,
}

#[derive(Clone, Copy, Default)]
struct LanguageHover {
    card: Option<Bounds<Pixels>>,
    pointer_exited: bool,
}

/// Where the language card sits so it stays off the code and the Copy control.
struct TooltipPlace {
    anchor: Anchor,
    position: Point<Pixels>,
}

/// Above the glyph when the card fits; otherwise below and to the right of
/// the Copy control. `None` when neither side has room.
fn place_language_tooltip(
    trigger: Bounds<Pixels>,
    viewport: Size<Pixels>,
    margin: Pixels,
    gap: Pixels,
    card: Size<Pixels>,
    rem: Pixels,
) -> Option<TooltipPlace> {
    let above = trigger.top() - gap;
    if above - card.height >= margin {
        return Some(TooltipPlace {
            anchor: Anchor::BottomRight,
            // Just past the glyph, so the card's right edge stays left of Copy.
            position: point(trigger.right() + px(8.), above),
        });
    }
    // gap_2, the xsmall Copy button, and the block's right inset.
    let right = trigger.right() + rem * 2.25 + px(4.);
    let right_space = viewport.width - right - margin;
    let below = trigger.bottom() + px(4.);
    if right_space >= card.width && below + card.height <= viewport.height - margin {
        return Some(TooltipPlace {
            anchor: Anchor::TopLeft,
            position: point(right, below),
        });
    }
    let left = trigger.left() - px(8.);
    if left - margin >= card.width && below + card.height <= viewport.height - margin {
        return Some(TooltipPlace {
            anchor: Anchor::TopRight,
            position: point(left, below),
        });
    }
    None
}

pub fn actions(block: &CodeBlock, _: &mut Window, _: &mut App) -> AnyElement {
    let Some(value) = block.copy_code() else {
        return div().into_any_element();
    };
    CodeActions {
        value,
        language: block.lang(),
        offset: block.span.map(|span| span.start).unwrap_or_default(),
    }
    .into_any_element()
}

/// Render inside the code block's element-id scope. Constructing keyed state
/// directly in the actions callback would share it between sibling blocks.
#[derive(IntoElement)]
struct CodeActions {
    value: SharedString,
    language: Option<SharedString>,
    offset: usize,
}

impl RenderOnce for CodeActions {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            value,
            offset,
            language,
        } = self;
        let state = window.use_keyed_state("reader-code-copy-state", cx, |_, _| CopyState {
            value: value.clone(),
            copied: false,
            generation: 0,
            language_hover: Rc::default(),
        });
        if state.read(cx).value != value {
            state.update(cx, |s, _| {
                s.value = value.clone();
                s.copied = false;
                s.generation += 1;
                s.language_hover.set(LanguageHover::default());
            });
        }
        let copied = state.read(cx).copied;
        div()
            .flex()
            .items_center()
            .gap_2()
            .ml_2()
            .when_some(language, |el, language| {
                el.child(language_glyph(
                    language,
                    offset,
                    state.read(cx).language_hover.clone(),
                    cx,
                ))
            })
            .tab_group()
            .child(
                Button::new("reader-code-copy")
                    .xsmall()
                    .ghost()
                    .bg(brand::reader_palette(cx).code_bg)
                    .icon(if copied {
                        IconName::Check
                    } else {
                        IconName::Copy
                    })
                    .tooltip(if copied { "Copied" } else { "Copy code" })
                    .accessibility_label(if copied { "Code copied" } else { "Copy code" })
                    // In Live Preview the editor would reveal source on this
                    // press, removing the button before its click can copy.
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .debug_selector(move || {
                        format!(
                            "reader-code-{}-{offset}",
                            if copied { "copied" } else { "copy" }
                        )
                    })
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        cx.write_to_clipboard(ClipboardItem::new_string(value.to_string()));
                        let generation = state.update(cx, |s, cx| {
                            s.copied = true;
                            s.generation += 1;
                            cx.notify();
                            s.generation
                        });
                        let state = state.downgrade();
                        cx.spawn(async move |cx| {
                            cx.background_executor()
                                .timer(std::time::Duration::from_secs(2))
                                .await;
                            let _ = state.update(cx, |s, cx| {
                                if s.generation == generation {
                                    s.copied = false;
                                    cx.notify();
                                }
                            });
                        })
                        .detach();
                    }),
            )
            .into_any_element()
    }
}

fn language_glyph(
    language: SharedString,
    offset: usize,
    hover: Rc<Cell<LanguageHover>>,
    cx: &App,
) -> impl IntoElement {
    let badge = brand::reader_palette(cx).code_language;
    let color = badge.map_or_else(|| cx.theme().muted_foreground, |badge| badge.color);
    let (name, extension) = code_language::fence_display(&language);
    let label: SharedString = name.to_owned().into();
    let extension = extension.map(ToOwned::to_owned);
    let icon = file_glyph::for_fence_language(&language);
    h_flex()
        .id("reader-code-language")
        .role(accesskit::Role::Image)
        .aria_label(label.clone())
        .relative()
        .size_4()
        .justify_center()
        .when_some(badge.and_then(|badge| badge.background), |glyph, bg| {
            glyph.rounded(px(4.)).bg(bg)
        })
        .child(icon.clone().with_size(px(14.)).text_color(color))
        .child(
            canvas(
                move |glyph, window, cx| {
                    let session = language_card_session(window);
                    let trigger = glyph.intersect(&window.content_mask().bounds);
                    if !trigger.is_empty() {
                        register_language_glyph(&session, offset, trigger);
                    }
                    let mut shown = hover.get();
                    let pointer = window.mouse_position();
                    let on_glyph = !trigger.is_empty() && trigger.contains(&pointer);
                    let over_card = shown
                        .card
                        .is_some_and(|card| trigger.union(&card).contains(&pointer));
                    let foreign_glyph = foreign_glyph_hovered(&session, offset, pointer);
                    let wants = !trigger.is_empty()
                        && (on_glyph || (!shown.pointer_exited && over_card && !foreign_glyph));
                    if on_glyph {
                        shown.pointer_exited = false;
                        session.owner.set(Some(offset));
                    }
                    let show = wants && (on_glyph || session.owner.get() == Some(offset));
                    let card = if show {
                        draw_language_card(
                            language_tooltip(offset, icon, color, label, extension, cx),
                            glyph,
                            window,
                            cx,
                        )
                    } else {
                        if session.owner.get() == Some(offset) && !wants {
                            session.owner.set(None);
                        }
                        None
                    };
                    hover.set(LanguageHover {
                        pointer_exited: shown.pointer_exited,
                        card,
                    });
                    (trigger, hover, session, offset)
                },
                |_, (trigger, hover, session, offset), window, _| {
                    let shown = hover.get();
                    let active = shown.card.map_or(trigger, |card| trigger.union(&card));
                    let view = window.current_view();
                    let state = hover.clone();
                    let claim = session.clone();
                    window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                        if phase.capture() {
                            if !trigger.is_empty() && trigger.contains(&event.position) {
                                claim.owner.set(Some(offset));
                            }
                            let state_now = state.get();
                            state.set(LanguageHover {
                                pointer_exited: false,
                                ..state_now
                            });
                            if (!trigger.is_empty() && active.contains(&event.position))
                                != state_now.card.is_some()
                            {
                                cx.notify(view);
                            }
                        }
                    });
                    let owner = session.clone();
                    window.on_mouse_event(move |_: &MouseExitEvent, phase, _, cx| {
                        if phase.capture() {
                            let shown = hover.get();
                            hover.set(LanguageHover {
                                card: None,
                                pointer_exited: true,
                            });
                            if owner.owner.get() == Some(offset) {
                                owner.owner.set(None);
                            }
                            if shown.card.is_some() {
                                cx.notify(view);
                            }
                        }
                    });
                },
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full(),
        )
        .debug_selector(move || format!("reader-code-language-{offset}"))
}

fn language_tooltip(
    offset: usize,
    icon: Icon,
    color: Hsla,
    label: SharedString,
    extension: Option<String>,
    cx: &App,
) -> impl IntoElement {
    let palette = brand::palette(cx);
    let badge = brand::reader_palette(cx).code_language;
    let chip = badge
        .and_then(|badge| badge.background)
        .unwrap_or(palette.surface_raised);
    let name = label.clone();
    h_flex()
        .id(SharedString::from(format!(
            "reader-code-language-tooltip-{offset}"
        )))
        .debug_selector(move || format!("reader-code-language-tooltip-{offset}"))
        .items_center()
        .gap_2()
        .h(px(48.))
        .max_w(px(192.))
        .px_2()
        .rounded(px(8.))
        .border_1()
        .border_color(palette.border)
        .bg(palette.surface)
        .shadow_md()
        .child(
            h_flex()
                .flex_none()
                .justify_center()
                .size(px(32.))
                .rounded(px(5.))
                .bg(chip)
                .child(icon.with_size(px(24.)).text_color(color)),
        )
        .child(
            v_flex()
                .min_w_0()
                .child(
                    div()
                        .debug_selector(move || format!("reader-code-language-name-{name}"))
                        .truncate()
                        .text_size(px(15.))
                        .line_height(px(18.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.text)
                        .child(label),
                )
                .when_some(extension, |column, extension| {
                    let shown = extension.clone();
                    column.child(
                        div()
                            .debug_selector(move || format!("reader-code-language-ext-{shown}"))
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(px(14.))
                            .line_height(px(16.))
                            .text_color(palette.text)
                            .child(format!(".{extension}")),
                    )
                }),
        )
}

fn draw_language_card(
    card: impl IntoElement,
    trigger: Bounds<Pixels>,
    window: &mut Window,
    cx: &mut App,
) -> Option<Bounds<Pixels>> {
    // Measure outside the glyph's flex layout and use its current prepaint
    // bounds for both hover and placement.
    let mut card = card.into_any_element();
    let measured = card.layout_as_root(
        size(AvailableSpace::MaxContent, AvailableSpace::MaxContent),
        window,
        cx,
    );
    let margin = px(4.) + window.client_inset().unwrap_or(px(0.));
    let viewport = window.viewport_size();
    let place = place_language_tooltip(
        trigger,
        viewport,
        margin,
        window.rem_size() * 0.5 + px(4.),
        measured,
        window.rem_size(),
    )?;
    let bounds = Bounds::from_anchor_and_size(place.anchor, place.position, measured);
    let origin = point(
        bounds
            .left()
            .clamp(
                margin,
                (viewport.width - margin - measured.width).max(margin),
            )
            .round(),
        bounds.top().round(),
    );
    window.defer_draw(card, origin, POPUP_PRIORITY + 1, None);
    Some(Bounds::new(origin, measured))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;
    use std::sync::Mutex;

    struct Fixture {
        text: Entity<TextViewState>,
        copies: Arc<Mutex<Vec<Option<SharedString>>>>,
    }
    impl Render for Fixture {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let copies = self.copies.clone();
            div().w(px(700.)).child(
                markdown_plugins(
                    TextView::new(&self.text),
                    Arc::new(|_, _, _, _| {}),
                    Arc::new(|_| None),
                    SelectionFormat::Plain,
                )
                .code_block_actions(move |block, window, cx| {
                    copies.lock().unwrap().push(block.copy_code());
                    actions(block, window, cx)
                }),
            )
        }
    }

    #[gpui::test]
    fn copy_content_preserves_endings_indentation_and_nested_blocks(cx: &mut gpui::TestAppContext) {
        cx.update(crate::test_init);
        let cases = [
            ("```rs\r\n  café\r\n\r\n```\r\n", "  café\r\n\r\n"),
            ("```\nx\n", "x\n"),
            ("```\nx", "x"),
            ("```\n", ""),
            ("```\n```\n", ""),
            ("```\n\n```", "\n"),
            ("~~~~rs\n```\n~~~~", "```\n"),
            ("```\n    ```", "    ```"),
            ("    a\r\n      b\r\n", "a\r\n  b\r\n"),
            ("    ```\n", "```\n"),
            ("    final", "final"),
            ("> ```\n>  a\n> ```\n", " a\n"),
            ("- ```\r\n  \tline\r\n  ```\r\n", "\tline\r\n"),
            ("  ```\r\n    inner\r\n  ```", "  inner\r\n"),
            ("```\rline\r```", "line\r"),
            ("> [!note]\r\n> ```\r\n>   x\r\n> ```", "  x\r\n"),
            ("> [!note]\n> ```\n> x  ", "x  "),
        ];
        for (source, expected) in cases {
            let copies = Arc::new(Mutex::new(Vec::new()));
            let (_, visual) = cx.add_window_view(|window, cx| {
                let text = cx.new(|cx| TextViewState::markdown(source, cx));
                let view = cx.new(|_| Fixture {
                    text,
                    copies: copies.clone(),
                });
                Root::new(view, window, cx)
            });
            visual.run_until_parked();
            let recorded = copies.lock().unwrap();
            assert!(
                !recorded.is_empty(),
                "positive control: rendered code action for {source:?}"
            );
            for value in recorded.iter() {
                assert_eq!(value.as_deref(), Some(expected), "{source:?}");
            }
        }
    }

    #[gpui::test]
    fn copy_glyph_is_painted_without_hover_in_both_themes(cx: &mut gpui::TestAppContext) {
        cx.update(crate::test_init);
        for mode in [
            gpui_component::ThemeMode::Light,
            gpui_component::ThemeMode::Dark,
        ] {
            let (_, visual) = cx.add_window_view(|window, cx| {
                let text = cx.new(|cx| TextViewState::markdown("```c\nint x;\n```", cx));
                let view = cx.new(|_| Fixture {
                    text,
                    copies: Default::default(),
                });
                Root::new(view, window, cx)
            });
            visual.update(|window, cx| {
                Theme::change(mode, Some(window), cx);
                brand::apply_theme(cx);
                window.refresh();
            });
            visual.simulate_mouse_move(
                point(px(690.), px(400.)),
                MouseButton::Left,
                Modifiers::default(),
            );
            visual.run_until_parked();
            let button = visual.debug_bounds("reader-code-copy-0").unwrap();
            assert_eq!(button.size.width, button.size.height, "icon-only control");
            let assert_painted =
                |visual: &mut gpui::VisualTestContext| {
                    visual.update(|window, cx| window.draw(cx).clear(cx));
                    visual.update(|window, cx| {
                        let background: gpui::Background = brand::reader_palette(cx).code_bg.into();
                        let bounds = button.scale(window.scale_factor());
                        assert!(window.painted_quads().iter().any(|quad|
                        quad.bounds == bounds && quad.background == background),
                        "button-sized opaque background must be painted without hover: {mode:?}");
                    });
                };
            assert_painted(visual);
            // Hover is a positive control for the same painted control; moving
            // away must keep it visible (geometry alone cannot detect opacity 0).
            visual.simulate_mouse_move(button.center(), MouseButton::Left, Modifiers::default());
            visual.run_until_parked();
            visual.simulate_mouse_move(
                point(px(690.), px(400.)),
                MouseButton::Left,
                Modifiers::default(),
            );
            visual.run_until_parked();
            assert_painted(visual);
            visual.update(|_, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string("sentinel".to_owned()))
            });
            visual.simulate_click(button.center(), Modifiers::default());
            visual.run_until_parked();
            let confirmed = visual.debug_bounds("reader-code-copied-0").unwrap();
            assert_eq!(
                confirmed.size, button.size,
                "confirmation has no layout shift"
            );
            visual.update(|_, cx| {
                assert_eq!(
                    cx.read_from_clipboard().unwrap().text().as_deref(),
                    Some("int x;\n")
                )
            });
            visual.simulate_mouse_move(
                point(px(690.), px(400.)),
                MouseButton::Left,
                Modifiers::default(),
            );
            visual.run_until_parked();
            assert_painted(visual);
        }
    }

    #[gpui::test]
    fn sibling_blocks_keep_independent_copy_feedback(cx: &mut gpui::TestAppContext) {
        cx.update(crate::test_init);
        let (_, visual) = cx.add_window_view(|window, cx| {
            let text = cx.new(|cx| TextViewState::markdown("```\none\n```\n\n```\ntwo\n```", cx));
            let view = cx.new(|_| Fixture {
                text,
                copies: Default::default(),
            });
            Root::new(view, window, cx)
        });
        visual.run_until_parked();
        let first = visual.debug_bounds("reader-code-copy-0").unwrap();
        let second = visual.debug_bounds("reader-code-copy-13").unwrap();
        visual.simulate_click(first.center(), Modifiers::default());
        visual.run_until_parked();
        assert!(visual.debug_bounds("reader-code-copied-0").is_some());
        assert!(visual.debug_bounds("reader-code-copy-13").is_some());
        visual.update(|_, cx| {
            assert_eq!(
                cx.read_from_clipboard().unwrap().text().as_deref(),
                Some("one\n")
            )
        });
        visual
            .executor()
            .advance_clock(std::time::Duration::from_secs(1));
        visual.simulate_click(second.center(), Modifiers::default());
        visual.run_until_parked();
        assert!(visual.debug_bounds("reader-code-copied-0").is_some());
        assert!(visual.debug_bounds("reader-code-copied-13").is_some());
        visual.update(|_, cx| {
            assert_eq!(
                cx.read_from_clipboard().unwrap().text().as_deref(),
                Some("two\n")
            )
        });
        visual
            .executor()
            .advance_clock(std::time::Duration::from_millis(1100));
        visual.run_until_parked();
        assert!(visual.debug_bounds("reader-code-copy-0").is_some());
        assert!(visual.debug_bounds("reader-code-copied-13").is_some());
    }

    #[gpui::test]
    fn copy_click_keyboard_feedback_and_document_replacement(cx: &mut gpui::TestAppContext) {
        cx.update(crate::test_init);
        let mut text = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let state = cx.new(|cx| TextViewState::markdown("```\r\n  one\r\n```", cx));
            state.read(cx).focus_handle().clone().focus(window, cx);
            text = Some(state.clone());
            let view = cx.new(|_| Fixture {
                text: state,
                copies: Default::default(),
            });
            Root::new(view, window, cx)
        });
        let text = text.unwrap();
        visual.run_until_parked();
        let button = visual.debug_bounds("reader-code-copy-0").unwrap();
        visual.simulate_mouse_move(button.center(), MouseButton::Left, Modifiers::default());
        visual.simulate_click(button.center(), Modifiers::default());
        visual.run_until_parked();
        visual.update(|_, cx| {
            assert_eq!(
                cx.read_from_clipboard().unwrap().text().as_deref(),
                Some("  one\r\n")
            )
        });
        assert!(visual.debug_bounds("reader-code-copied-0").is_some());
        visual
            .executor()
            .advance_clock(std::time::Duration::from_secs(3));
        visual.run_until_parked();
        assert!(
            visual.debug_bounds("reader-code-copy-0").is_some(),
            "feedback expires"
        );
        visual.update(|_, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string("sentinel".to_owned()))
        });
        // No mouse click: Tab reaches the action and Enter activates it.
        for _ in 0..4 {
            visual.simulate_keystrokes("tab");
            visual.run_until_parked();
            let keystroke = Keystroke::parse("enter").unwrap();
            visual.simulate_event(KeyDownEvent {
                keystroke: keystroke.clone(),
                is_held: false,
                prefer_character_input: false,
            });
            visual.simulate_event(KeyUpEvent { keystroke });
            visual.run_until_parked();
            if visual.debug_bounds("reader-code-copied-0").is_some() {
                break;
            }
        }
        visual.update(|_, cx| {
            assert_eq!(
                cx.read_from_clipboard().unwrap().text().as_deref(),
                Some("  one\r\n")
            )
        });
        text.update(visual, |v, cx| v.set_text("```\ntwo\n```", cx));
        visual.run_until_parked();
        assert!(
            visual.debug_bounds("reader-code-copy-0").is_some(),
            "new block cannot inherit Copied"
        );
        let button = visual.debug_bounds("reader-code-copy-0").unwrap();
        visual.simulate_click(button.center(), Modifiers::default());
        visual.update(|_, cx| {
            assert_eq!(
                cx.read_from_clipboard().unwrap().text().as_deref(),
                Some("two\n")
            )
        });
        // Identical rendered code and byte spans, but a different source EOL:
        // retained parsed blocks must update the clipboard payload too.
        text.update(visual, |v, cx| v.set_text("```\rtwo\r```", cx));
        visual.run_until_parked();
        let button = visual.debug_bounds("reader-code-copy-0").unwrap();
        visual.simulate_click(button.center(), Modifiers::default());
        visual.update(|_, cx| {
            assert_eq!(
                cx.read_from_clipboard().unwrap().text().as_deref(),
                Some("two\r")
            )
        });
        text.update(visual, |v, cx| v.set_text("Only `inline code` here.", cx));
        visual.run_until_parked();
        assert!(visual.debug_bounds("reader-code-copy-0").is_none());
        assert!(visual.debug_bounds("reader-code-copied-0").is_none());
    }

    #[test]
    fn language_tooltip_stays_off_the_glyph_and_the_copy_control() {
        let viewport = size(px(1366.), px(768.));
        let trigger = Bounds::new(point(px(940.), px(200.)), size(px(16.), px(16.)));
        let place = place_language_tooltip(
            trigger,
            viewport,
            px(4.),
            px(6.),
            size(px(96.), px(48.)),
            px(16.),
        )
        .unwrap();
        assert_eq!(place.anchor, Anchor::BottomRight);
        assert!(place.position.y <= trigger.top());
        assert!(place.position.x <= trigger.right() + px(8.));

        let near_top = Bounds::new(point(px(940.), px(8.)), size(px(16.), px(16.)));
        let place = place_language_tooltip(
            near_top,
            viewport,
            px(4.),
            px(6.),
            size(px(96.), px(48.)),
            px(16.),
        )
        .unwrap();
        assert_eq!(place.anchor, Anchor::TopLeft);
        assert!(place.position.x >= near_top.right() + px(16.) * 2.);
        assert!(place.position.y >= near_top.bottom());
    }

    #[gpui::test]
    fn language_card_appears_on_hover_and_hides_on_leave(cx: &mut gpui::TestAppContext) {
        cx.update(crate::test_init);
        let (_, visual) = cx.add_window_view(|window, cx| {
            let text = cx.new(|cx| TextViewState::markdown("```cpp\nAmber\n```", cx));
            let view = cx.new(|_| Fixture {
                text,
                copies: Default::default(),
            });
            Root::new(view, window, cx)
        });
        visual.run_until_parked();
        let glyph = visual.debug_bounds("reader-code-language-0").unwrap();
        visual.simulate_mouse_move(glyph.center(), MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        let card = visual
            .debug_bounds("reader-code-language-tooltip-0")
            .expect("card on the first hover frame");
        assert!(visual
            .debug_bounds("reader-code-language-name-C++")
            .is_some());
        assert!(visual
            .debug_bounds("reader-code-language-ext-cpp")
            .is_some());
        let copy = visual.debug_bounds("reader-code-copy-0").unwrap();
        assert!(
            card.bottom() <= glyph.top() || card.left() >= copy.right(),
            "card covers the code row: card={card:?} glyph={glyph:?} copy={copy:?}"
        );
        assert!(
            card.right() <= copy.left()
                || card.bottom() <= copy.top()
                || card.left() >= copy.right(),
            "card covers Copy: card={card:?} copy={copy:?}"
        );
        visual.simulate_mouse_move(
            point(px(20.), px(20.)),
            MouseButton::Left,
            Modifiers::default(),
        );
        visual.run_until_parked();
        assert!(visual
            .debug_bounds("reader-code-language-tooltip-0")
            .is_none());
    }

    #[gpui::test]
    fn unknown_language_card_has_the_fence_text_and_no_extension(cx: &mut gpui::TestAppContext) {
        cx.update(crate::test_init);
        let (_, visual) = cx.add_window_view(|window, cx| {
            let text = cx.new(|cx| TextViewState::markdown("```quuxlang\nBirch\n```", cx));
            let view = cx.new(|_| Fixture {
                text,
                copies: Default::default(),
            });
            Root::new(view, window, cx)
        });
        visual.run_until_parked();
        let glyph = visual.debug_bounds("reader-code-language-0").unwrap();
        visual.simulate_mouse_move(glyph.center(), MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        assert!(visual
            .debug_bounds("reader-code-language-name-quuxlang")
            .is_some());
        assert!(visual
            .debug_bounds("reader-code-language-ext-quuxlang")
            .is_none());
        assert!(visual
            .debug_bounds("reader-code-language-ext-txt")
            .is_none());
    }

    #[gpui::test]
    fn two_pre_blocks_with_accessibility_active_do_not_collide(cx: &mut gpui::TestAppContext) {
        cx.update(crate::test_init);
        let (_, visual) = cx.add_window_view(|window, cx| {
            let text = cx.new(|cx| {
                TextViewState::markdown(
                    "# Two pre\n\n<pre>\nalpha\n</pre>\n\nMiddle\n\n<pre>\nbravo\n</pre>\n",
                    cx,
                )
            });
            let view = cx.new(|_| Fixture {
                text,
                copies: Default::default(),
            });
            Root::new(view, window, cx)
        });
        visual.simulate_accessibility_activation();
        visual.update(|window, cx| window.draw(cx).clear(cx));
    }

    #[gpui::test]
    fn pre_blocks_keep_independent_copy_state_and_nested_ids(cx: &mut gpui::TestAppContext) {
        cx.update(crate::test_init);
        // Two top-level `<pre>` blocks must not share `CopyState`.
        let (_, visual) = cx.add_window_view(|window, cx| {
            let text = cx.new(|cx| {
                TextViewState::markdown(
                    "<pre>\nalpha\n</pre>\n\nMiddle\n\n<pre>\nbravo\n</pre>\n",
                    cx,
                )
            });
            let view = cx.new(|_| Fixture {
                text,
                copies: Default::default(),
            });
            Root::new(view, window, cx)
        });
        visual.simulate_accessibility_activation();
        visual.run_until_parked();
        let first = visual.debug_bounds("reader-code-copy-0").unwrap();
        visual.simulate_click(first.center(), Modifiers::default());
        visual.run_until_parked();
        let copied = visual
            .debug_bounds("reader-code-copied-0")
            .expect("clicked <pre> switches to Copied");
        let other = visual
            .debug_bounds("reader-code-copy-0")
            .expect("sibling <pre> must stay uncopied");
        assert_ne!(copied, other, "Copied feedback must belong to one block");
        visual.simulate_click(other.center(), Modifiers::default());
        visual.run_until_parked();
        assert!(
            visual.debug_bounds("reader-code-copy-0").is_none(),
            "clicking the second <pre> switches it to Copied too"
        );

        // `<pre>`, `<pre><code>`, and fenced blocks nested in quotes, lists,
        // and callouts must all render with accessibility active.
        let nested = concat!(
            "```\nzero\n```\n\n",
            "<pre>\ntop-one\n</pre>\n\n",
            "<pre><code>\ntop-two\n</code></pre>\n\n",
            "> <pre>\n> quote-one\n> </pre>\n>\n> <pre>\n> quote-two\n> </pre>\n\n",
            "- <pre>\n  list-one\n  </pre>\n\n  <pre>\n  list-two\n  </pre>\n",
            "- <pre>\n  list-three\n  </pre>\n\n",
            "> [!note]+\n> <pre>\n> callout-one\n> </pre>\n>\n> ```\n> fence-c1\n> ```\n\n",
            "> [!tip]+\n> <pre>\n> callout-two\n> </pre>\n>\n> ```\n> fence-c2\n> ```\n",
        );
        let (_, visual) = cx.add_window_view(|window, cx| {
            let text = cx.new(|cx| TextViewState::markdown(nested, cx));
            let view = cx.new(|_| Fixture {
                text,
                copies: Default::default(),
            });
            Root::new(view, window, cx)
        });
        visual.simulate_accessibility_activation();
        visual.update(|window, cx| window.draw(cx).clear(cx));
    }

    #[gpui::test]
    fn every_block_kind_twice_top_level_and_nested_with_accessibility_active(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(crate::test_init);
        struct FullFixture {
            text: Entity<TextViewState>,
            scrollable: bool,
        }
        impl Render for FullFixture {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let view = markdown_plugins(
                    TextView::new(&self.text).scrollable(self.scrollable),
                    Arc::new(|_, _, _, _| {}),
                    Arc::new(|url| {
                        url.starts_with("okilum://unavailable/")
                            .then_some(crate::markdown_style::MarkdownImage::Unavailable)
                    }),
                    SelectionFormat::Plain,
                )
                .table_actions(|data, _, _| {
                    h_flex().justify_end().child(
                        Button::new("expand-table")
                            .small()
                            .ghost()
                            .label(format!("{} columns", data.headers.len())),
                    )
                });
                div().w(px(700.)).h(px(2400.)).child(view)
            }
        }

        let raw = concat!(
            "```rs\nfn a() {}\n```\n\n",
            "```rs\nfn b() {}\n```\n\n",
            "<pre>\npre-a\n</pre>\n\n",
            "<pre><code>\npre-b\n</code></pre>\n\n",
            "<div><pre>inner-a</pre><pre>inner-b</pre></div>\n\n",
            "<table><tr><td>h1</td><td>h2</td></tr><tr><td>a</td><td>b</td></tr></table>\n\n",
            "<table><tr><td>h3</td><td>h4</td></tr><tr><td>c</td><td>d</td></tr></table>\n\n",
            "| A | B | C |\n| --- | --- | --- |\n| 1 | 2 | 3 |\n\n",
            "| D | E | F |\n| --- | --- | --- |\n| 4 | 5 | 6 |\n\n",
            "- [ ] Task one\n- [x] Task two\n\n",
            "![img-a](okilum://unavailable/a.png)\n\n",
            "![img-b](okilum://unavailable/b.png)\n\n",
            "![[missing-embed-a]]\n\n",
            "![[missing-embed-b]]\n\n",
            "> [!note]+ Callout one\n> <pre>\n> c1-pre\n> </pre>\n>\n> | X | Y |\n> | - | - |\n> | 1 | 2 |\n\n",
            "> [!tip]+ Callout two\n> <pre>\n> c2-pre\n> </pre>\n>\n> | P | Q |\n> | - | - |\n> | 3 | 4 |\n\n",
            "> [!warning]- Closed one\n> Hidden 1\n\n",
            "> [!warning]- Closed two\n> Hidden 2\n\n",
            "```mermaid\ngraph TD\n  A --> B\n```\n\n",
            "```mermaid\ngraph TD\n  C --> D\n```\n\n",
            "$$\nx^2 + y^2 = z^2\n$$\n\n",
            "$$\na^2 + b^2 = c^2\n$$\n\n",
            "> Quote\n>\n> <pre>\n> q-pre-1\n> </pre>\n>\n> <pre>\n> q-pre-2\n> </pre>\n>\n> <table><tr><td>q1</td></tr></table>\n>\n> <table><tr><td>q2</td></tr></table>\n\n",
            "- List item\n\n  <pre>\n  l-pre-1\n  </pre>\n\n  <pre>\n  l-pre-2\n  </pre>\n",
            "- Second item\n\n  <pre>\n  l-pre-3\n  </pre>\n\n",
            "Footnote refs[^f1] and[^f2].\n\n",
            "[^f1]: First note\n\n    ```\n    fn-code-1\n    ```\n\n",
            "[^f2]: Second note\n\n    ```\n    fn-code-2\n    ```\n",
        );
        let mut vault = okilum_core::Vault::from_note_paths([]);
        vault.root = std::env::temp_dir().join("okilum-a11y-all-blocks-empty-vault");
        let rendered =
            okilum_core::render::reader_document_from_source(&vault, "note.md", raw).rendered;

        for scrollable in [false, true] {
            let (_, visual) = cx.add_window_view(|window, cx| {
                let text = cx.new(|cx| TextViewState::markdown(&rendered, cx));
                let view = cx.new(|_| FullFixture { text, scrollable });
                Root::new(view, window, cx)
            });
            visual.simulate_accessibility_activation();
            visual.update(|window, cx| window.draw(cx).clear(cx));
        }
    }
}
