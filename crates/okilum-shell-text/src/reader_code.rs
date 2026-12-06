//! Code-block actions. Copy is distinct from Markdown selection/copy.
use crate::prelude::*;
use gpui_base::{text::CodeBlock, ElementExt as _, Positioner};
use gpui_component::tooltip::Tooltip;
use okilum_core::code_language;
use okilum_shell_kit::file_glyph;

struct ActionsState {
    value: SharedString,
    copied: bool,
    generation: u64,
    language_hovered: bool,
}

pub fn actions(block: &CodeBlock, _: &mut Window, _: &mut App) -> AnyElement {
    actions_for_mode(block, false)
}

pub(crate) fn actions_for_mode(block: &CodeBlock, live: bool) -> AnyElement {
    let Some(value) = block.copy_code() else {
        return div().into_any_element();
    };
    CodeActions {
        value,
        language: block.lang(),
        offset: block.span.map(|span| span.start).unwrap_or_default(),
        live,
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
    live: bool,
}

impl RenderOnce for CodeActions {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            value,
            offset,
            language,
            live,
        } = self;
        let state = window.use_keyed_state("reader-code-copy-state", cx, |_, _| ActionsState {
            value: value.clone(),
            copied: false,
            generation: 0,
            language_hovered: false,
        });
        if state.read(cx).value != value {
            state.update(cx, |s, _| {
                s.value = value.clone();
                s.copied = false;
                s.generation += 1;
            });
        }
        let copied = state.read(cx).copied;
        div()
            .flex()
            .items_center()
            .gap_2()
            .ml_2()
            .when_some(language, |el, language| {
                el.child(language_glyph(language, offset, live, &state, cx))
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
    live: bool,
    state: &Entity<ActionsState>,
    cx: &App,
) -> impl IntoElement {
    let badge = brand::reader_palette(cx).code_language;
    let color = badge.map_or_else(|| cx.theme().muted_foreground, |badge| badge.color);
    let hover = brand::palette(cx).selected;
    let (name, extension) = code_language::fence_display(&language);
    let label = if name == language.as_ref() {
        language.clone()
    } else {
        SharedString::from(name.to_owned())
    };
    let icon = file_glyph::for_language_extension(extension);
    let state = state.clone();
    let hovered = state.read(cx).language_hovered;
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
        .child(icon.clone().size(px(16.)).text_color(color))
        .when(live, |glyph| {
            glyph.tooltip(move |window, cx| Tooltip::new(language.clone()).build(window, cx))
        })
        .when(!live, |glyph| {
            glyph
                .rounded(px(4.))
                .hover(move |style| style.bg(hover))
                .on_hover(move |hovered, _, cx| {
                    state.update(cx, |state, cx| {
                        state.language_hovered = *hovered;
                        cx.notify();
                    });
                })
                .when(hovered, |glyph| {
                    glyph.on_prepaint(move |bounds, window, cx| {
                        if bounds
                            .intersect(&window.content_mask().bounds)
                            .contains(&window.mouse_position())
                        {
                            draw_language_tooltip(
                                bounds, icon, color, label, extension, window, cx,
                            );
                        }
                    })
                })
        })
        .debug_selector(move || format!("reader-code-language-{offset}"))
}

fn draw_language_tooltip(
    trigger: Bounds<Pixels>,
    icon: Icon,
    color: Hsla,
    label: SharedString,
    extension: Option<&str>,
    window: &mut Window,
    cx: &mut App,
) {
    let height = px(48.);
    let margin = px(4.) + window.client_inset().unwrap_or(px(0.));
    // Leave the code block's top inset and its Copy control clear.
    let gap = window.rem_size() * 0.5 + px(4.);
    let above = trigger.top() - gap;
    let pane_top = window.content_mask().bounds.top().max(margin);
    let above_anchor = (
        Anchor::BottomRight,
        point(trigger.right() + px(8.), above),
        px(192.),
    );
    let (anchor, position, max_width) = if above - height >= pane_top {
        above_anchor
    } else {
        // Below the controls, in the gutter to the right of the code. Its
        // edge is past gap_2, the xsmall Copy button, and the block's right inset.
        let right = trigger.right() + window.rem_size() * 2.25 + px(4.);
        let right_space = window.viewport_size().width - right - margin;
        let left = window.content_mask().bounds.left() - px(4.);
        let below = trigger.bottom() + px(4.);
        if right_space >= px(96.) {
            (
                Anchor::TopLeft,
                point(right, below),
                right_space.min(px(192.)),
            )
        } else if left - margin >= px(96.) {
            (
                Anchor::TopRight,
                point(left, below),
                (left - margin).min(px(192.)),
            )
        } else if above - height >= margin {
            above_anchor
        } else {
            return;
        }
    };
    let palette = brand::palette(cx);
    let badge = brand::reader_palette(cx).code_language;
    let chip = badge
        .and_then(|badge| badge.background)
        .unwrap_or(palette.surface_raised);
    let content = gpui_base::Tooltip::new("reader-code-language-tooltip")
        .flex()
        .items_center()
        .gap_2()
        .h(height)
        .max_w(max_width)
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
                .child(icon.size(px(24.)).text_color(color)),
        )
        .child(
            v_flex()
                .min_w_0()
                .font_family(cx.theme().font_family.clone())
                .child(
                    div()
                        .truncate()
                        .text_size(px(13.))
                        .line_height(px(16.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.text)
                        .child(label),
                )
                .when_some(extension, |el, extension| {
                    el.child(
                        div()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(px(12.))
                            .line_height(px(16.))
                            .text_color(palette.text_muted)
                            .child(format!(".{extension}")),
                    )
                }),
        );
    let mut tooltip = Positioner::corner(anchor, position)
        .child(content)
        .into_any_element();
    tooltip.layout_as_root(
        size(AvailableSpace::MaxContent, AvailableSpace::MaxContent),
        window,
        cx,
    );
    window.defer_draw(tooltip, point(px(0.), px(0.)), 200, None);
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
}
