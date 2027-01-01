//! App-wide document text zoom. Chrome and PDF keep their existing scale.
//!
//! In normal note width the column grows with the zoom (#1652, see
//! `reader_ui_state::note_column_width`), and every change shows a small
//! Typora-like overlay: "−  110%  +  Reset". Clicking the percentage takes an
//! exact value; the overlay hides a few seconds after the last interaction.
//! Its Reader tests run from `tests/reader.rs` (`reader_text_zoom`) (#4008).
use super::*;
use gpui::{DispatchPhase, InteractiveElement, PinchEvent};

use okilum_shell_kit::reader_text_zoom as zoom;
pub(crate) use okilum_shell_text::reader_text_zoom::{
    inline_code_style, modifier, parse_percent, step, wheel_delta, Reset, ZoomIn, ZoomOut,
};

/// Entry points for the note text zoom integration harness (#4008, epic #3241).
#[cfg(all(feature = "reader-test-support", not(test)))]
pub mod fixture;

/// Fenced code has its own themed font size; scale it with the document text
/// (Settings text size times zoom), the same ratio Live Preview and code files
/// use. Inline code inherits the surrounding text size.
pub(super) fn document_style(cx: &App) -> TextViewStyle {
    let style = okilum_shell_text::reader_fonts::document_style(cx);
    #[cfg(all(feature = "reader-test-support", not(test)))]
    CODE_STYLES.with(|styles| {
        if let Some(styles) = styles.borrow_mut().as_mut() {
            styles.push(style.code_block.text.font_size);
        }
    });
    style
}

// The code block font sizes of the document styles built, while the zoom
// integration harness records them (#4008).
#[cfg(all(feature = "reader-test-support", not(test)))]
thread_local! {
    static CODE_STYLES: std::cell::RefCell<Option<Vec<Option<AbsoluteLength>>>> = const { std::cell::RefCell::new(None) };
}

pub(crate) fn bind_keys(cx: &mut App) {
    let context = Some("Reader");
    // Shift-plus belongs to whole-UI zoom. GPUI key_char matching can strip
    // Shift from "+", so do not retain a secondary-+ alias for note zoom.
    cx.bind_keys([
        gpui::key_binding("secondary-=", ZoomIn, context),
        gpui::key_binding("secondary--", ZoomOut, context),
        gpui::key_binding("secondary-0", Reset, context),
    ]);
}

pub(crate) fn reader<E: InteractiveElement>(view: E, cx: &mut Context<Reader>) -> E {
    view.on_action(cx.listener(|this, _: &ZoomIn, window, cx| {
        change(
            this,
            step(reader_ui_state::text_zoom(cx), 1.),
            None,
            window,
            cx,
        );
    }))
    .on_action(cx.listener(|this, _: &ZoomOut, window, cx| {
        change(
            this,
            step(reader_ui_state::text_zoom(cx), -1.),
            None,
            window,
            cx,
        );
    }))
    .on_action(cx.listener(|this, _: &Reset, window, cx| {
        change(this, zoom::DEFAULT_ZOOM, None, window, cx);
    }))
}

/// The overlay's state, one per Reader window.
#[derive(Default)]
pub(crate) struct Hud {
    visible: bool,
    hovered: bool,
    hide: Option<Task<()>>,
    exact: Option<Exact>,
}

/// The percentage being typed. Focus returns to `restore` afterwards.
struct Exact {
    input: Entity<InputState>,
    restore: Option<FocusHandle>,
    _subscription: Subscription,
}

/// Note text zoom applies here: notes in every mode, code and plain text
/// files. PDF keeps its own zoom; images and other previews have none.
fn applies(this: &Reader) -> bool {
    this.pane.editing.is_some()
        || this
            .pane
            .file_preview
            .as_ref()
            .is_none_or(|preview| preview.code.is_some() || preview.text.is_some())
}

fn show_hud(this: &mut Reader, window: &mut Window, cx: &mut Context<Reader>) {
    // Repeated wheel steps only push the deadline out; the overlay is not
    // re-created, so it does not flicker.
    this.zoom_hud.visible = true;
    schedule_hide(this, window, cx);
    cx.notify();
}

fn schedule_hide(this: &mut Reader, window: &mut Window, cx: &mut Context<Reader>) {
    // Replacing the task drops (cancels) the previous deadline.
    this.zoom_hud.hide = None;
    let hud = &this.zoom_hud;
    if !zoom::hud_should_auto_hide(hud.visible, hud.hovered, hud.exact.is_some()) {
        return;
    }
    this.zoom_hud.hide = Some(cx.spawn_in(window, async move |this, cx| {
        cx.background_executor().timer(zoom::HUD_TIMEOUT).await;
        let _ = this.update(cx, |this, cx| {
            let hud = &this.zoom_hud;
            if !zoom::hud_should_auto_hide(hud.visible, hud.hovered, hud.exact.is_some()) {
                return;
            }
            this.zoom_hud.visible = false;
            this.zoom_hud.hide = None;
            cx.notify();
        });
    }));
}

fn open_exact(this: &mut Reader, window: &mut Window, cx: &mut Context<Reader>) {
    if this.zoom_hud.exact.is_some() {
        return;
    }
    let restore = window.focused(cx);
    let value = zoom::format_percent_value(reader_ui_state::text_zoom(cx));
    let input = cx.new(|cx| {
        let mut input = InputState::new(window, cx);
        input.set_value(value, window, cx);
        input
    });
    let subscription = cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
        InputEvent::PressEnter { .. } => apply_exact(this, window, cx),
        // Clicking elsewhere cancels; focus already went where the user clicked.
        InputEvent::Blur => {
            this.zoom_hud.exact = None;
            schedule_hide(this, window, cx);
            cx.notify();
        }
        _ => {}
    });
    input.update(cx, |input, cx| {
        input.focus(window, cx);
        input.select_all(window, cx);
    });
    this.zoom_hud.exact = Some(Exact {
        input,
        restore,
        _subscription: subscription,
    });
    this.zoom_hud.visible = true;
    schedule_hide(this, window, cx);
    cx.notify();
}

fn close_exact(this: &mut Reader, window: &mut Window, cx: &mut Context<Reader>) {
    let Some(exact) = this.zoom_hud.exact.take() else {
        return;
    };
    // The editor, Reader or file preview gets its focus back.
    match exact.restore {
        Some(handle) => handle.focus(window, cx),
        None => this.focus_handle.focus(window, cx),
    }
    schedule_hide(this, window, cx);
    cx.notify();
}

fn apply_exact(this: &mut Reader, window: &mut Window, cx: &mut Context<Reader>) {
    let Some(exact) = &this.zoom_hud.exact else {
        return;
    };
    let zoom = parse_percent(&exact.input.read(cx).value());
    close_exact(this, window, cx);
    if let Some(zoom) = zoom {
        change(this, zoom, None, window, cx);
    }
}

/// The overlay at the bottom right of the note pane, while it is shown.
pub(crate) fn hud(this: &Reader, cx: &mut Context<Reader>) -> Option<AnyElement> {
    if !this.zoom_hud.visible || !applies(this) {
        return None;
    }
    Some(render_text_zoom_hud(this, cx))
}

fn render_text_zoom_hud(this: &Reader, cx: &mut Context<Reader>) -> AnyElement {
    use okilum_shell_text::reader_text_zoom_hud_ui::{render_hud_overlay, TextZoomHudProps};
    use std::rc::Rc;
    let weak = cx.entity().downgrade();
    let zoom = reader_ui_state::text_zoom(cx);
    let exact_input = this
        .zoom_hud
        .exact
        .as_ref()
        .map(|exact| exact.input.clone());
    let on_hover = {
        let weak = weak.clone();
        Rc::new(move |hovered: bool, window: &mut Window, cx: &mut App| {
            let _ = weak.update(cx, |this, cx| {
                this.zoom_hud.hovered = hovered;
                schedule_hide(this, window, cx);
            });
        })
    };
    let on_escape = {
        let weak = weak.clone();
        Rc::new(move |window: &mut Window, cx: &mut App| {
            weak.update(cx, |this, cx| {
                if this.zoom_hud.exact.is_some() {
                    close_exact(this, window, cx);
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false)
        })
    };
    let on_open_exact = {
        let weak = weak.clone();
        Rc::new(move |window: &mut Window, cx: &mut App| {
            let _ = weak.update(cx, |this, cx| open_exact(this, window, cx));
        })
    };
    let on_step = {
        let weak = weak.clone();
        Rc::new(move |direction: f32, window: &mut Window, cx: &mut App| {
            let _ = weak.update(cx, |this, cx| {
                let zoom = step(reader_ui_state::text_zoom(cx), direction);
                change(this, zoom, None, window, cx);
            });
        })
    };
    let on_reset = {
        let weak = weak.clone();
        Rc::new(move |window: &mut Window, cx: &mut App| {
            let _ = weak.update(cx, |this, cx| {
                change(this, zoom::DEFAULT_ZOOM, None, window, cx)
            });
        })
    };
    render_hud_overlay(
        TextZoomHudProps {
            zoom,
            exact_input,
            on_hover,
            on_escape,
            on_open_exact,
            on_step,
            on_reset,
            zoom_out_hint: reader_shortcuts::hint("Zoom out", &ZoomOut, cx),
            zoom_in_hint: reader_shortcuts::hint("Zoom in", &ZoomIn, cx),
            reset_hint: reader_shortcuts::hint("Actual size", &Reset, cx),
        },
        cx,
    )
}

pub(crate) fn document<E: ParentElement + InteractiveElement>(
    view: E,
    cx: &mut Context<Reader>,
) -> E {
    let weak = cx.entity().downgrade();
    // Register before the document's own scroll handlers: a zoom wheel event
    // must not also move its editor/list, and must respect occluding overlays.
    view.child(
        div().absolute().inset_0().child(
            canvas(
                |bounds, window, _| window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal),
                move |_, hitbox, window, _| {
                    let weak = weak.clone();
                    window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
                        if phase != DispatchPhase::Capture
                            || !hitbox.is_hovered(window)
                            || !modifier(event.modifiers, cfg!(target_os = "macos"))
                        {
                            return;
                        }
                        let Some(delta) = wheel_delta(event.delta) else {
                            return;
                        };
                        let _ = weak.update(cx, |this, cx| {
                            let zoom = reader_ui_state::text_zoom(cx) + delta;
                            change(this, zoom, Some(event.position), window, cx);
                        });
                    });
                },
            )
            .size_full(),
        ),
    )
    .capture_pinch(cx.listener(|this, event: &PinchEvent, window, cx| {
        if let Some(target) = zoom::pinch_zoom(
            reader_ui_state::text_zoom(cx),
            event.delta,
            cfg!(target_os = "macos"),
        ) {
            change(this, target, Some(event.position), window, cx);
        }
    }))
}

fn change(
    this: &mut Reader,
    zoom: f32,
    pointer: Option<Point<Pixels>>,
    window: &mut Window,
    cx: &mut Context<Reader>,
) {
    if this
        .pane
        .file_preview
        .as_ref()
        .is_some_and(|preview| preview.pdf.is_some() || preview.canvas.is_some())
    {
        cx.propagate();
        return;
    }
    let Some(zoom) = zoom::resolve_zoom_change(reader_ui_state::text_zoom(cx), zoom) else {
        // At a limit the overlay still answers, showing where zoom stands.
        if applies(this) {
            show_hud(this, window, cx);
        }
        cx.stop_propagation();
        return;
    };
    if let Some(editing) = &this.pane.editing {
        editing
            .input()
            .update(cx, |state, _| state.preserve_zoom_anchor(pointer));
    } else if let Some(preview) = &this.pane.file_preview {
        if let Some(code) = &preview.code {
            code.update(cx, |code, cx| code.preserve_zoom_anchor(pointer, cx));
        } else if let Some(text) = &preview.text {
            text.update(cx, |text, cx| text.preserve_zoom_anchor(pointer, cx));
        } else {
            cx.propagate();
            return;
        }
    } else {
        this.pane
            .content
            .update(cx, |state, _| state.preserve_zoom_anchor(pointer));
    }
    reader_ui_state::set_text_zoom(zoom, cx);
    show_hud(this, window, cx);
    cx.stop_propagation();
    cx.notify();
}
