//! Isolated shared-editor acceptance fixture. Never reads or saves user notes.
#[allow(dead_code)] // Shared module contains app-only palette and diagnostics APIs.
#[path = "../../okilum-shell-text/src/source_presentation.rs"]
mod adapter;
use gpui::*;
use gpui_component::{
    input::{Editor, EditorState, WrappingIndent},
    Root,
};
use okilum_shell_editor::editor_ext::EditorSourceExt as _;

const TEXT: &str = "abc שלום xyz\nשלום abc עולם\n**שלום** and русский текст\n";
actions!(bidi_fixture, [Record, Toggle]);
struct Fixture {
    editor: Entity<EditorState>,
    live: bool,
    _subscription: Subscription,
}
impl Fixture {
    fn record(&self, cx: &App) {
        let editor = self.editor.read(cx);
        println!(
            "{}",
            // `painted_cursor` is the offset the drawn caret belongs to; a record
            // whose two offsets differ was taken between a move and its paint (#859).
            serde_json::json!({"cursor": editor.cursor(), "painted_cursor": editor.painted_cursor(),
            "selection": editor.selected_range(),
            "source": editor.value(), "live": self.live,
            "caret": editor.cursor_layout().map(|(b, h)| [f32::from(b.origin.x),
                f32::from(b.origin.y), f32::from(h)]),
            "scroll": [f32::from(editor.scroll_offset().x), f32::from(editor.scroll_offset().y)]})
        );
    }
}
impl Render for Fixture {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .p_4()
            .key_context("BidiFixture")
            .on_action(cx.listener(|this, _: &Record, _, cx| this.record(cx)))
            .on_action(cx.listener(|this, _: &Toggle, _, cx| {
                this.live = !this.live;
                this.record(cx);
            }))
            .child(
                Editor::new(&self.editor)
                    .font_family(
                        std::env::var("OKILUM_BIDI_FONT").unwrap_or_else(|_| "Noto Sans".into()),
                    )
                    .text_size(px(std::env::var("OKILUM_BIDI_SIZE")
                        .ok()
                        .and_then(|size| size.parse().ok())
                        .unwrap_or(24.)))
                    .h(relative(1.0)),
            )
    }
}
fn main() {
    gpui_platform::application()
        .with_assets(gpui_kit_assets::Assets)
        .run(|cx| {
            gpui_component::init(cx);
            cx.text_system()
                .add_fonts(vec![std::borrow::Cow::Borrowed(include_bytes!(
                    "../assets/brand/fonts/cascadia-code-400.ttf"
                ))])
                .unwrap();
            let mode = if std::env::var_os("OKILUM_BIDI_DARK").is_some() {
                gpui_component::ThemeMode::Dark
            } else {
                gpui_component::ThemeMode::Light
            };
            gpui_component::Theme::change(mode, None, cx);
            cx.bind_keys([
                gpui::key_binding("ctrl-alt-r", Record, None),
                gpui::key_binding("ctrl-alt-l", Toggle, None),
            ]);
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(60.), px(50.)),
                        size(px(800.), px(500.)),
                    ))),
                    ..Default::default()
                },
                |window, cx| {
                    window.set_window_title("Okilum bidi #737");
                    let editor = cx.new(|cx| {
                        let mut editor = EditorState::new(window, cx)
                            .line_number(false)
                            .folding(false)
                            .searchable(false)
                            .soft_wrap(true)
                            .wrapping_indent(WrappingIndent::None);
                        // Mirror the app's Source editor (reader_editor.rs) for #879.
                        if std::env::var_os("OKILUM_BIDI_APP").is_some() {
                            editor = editor.document_newlines(true).language("markdown");
                        }
                        editor.set_value(
                            std::env::var("OKILUM_BIDI_TEXT").unwrap_or_else(|_| TEXT.into()),
                            window,
                            cx,
                        );
                        if std::env::var_os("OKILUM_BIDI_APP").is_some() {
                            editor.ensure_highlighter_factory(
                                gpui_component::highlighter::input_highlighter_factory(),
                            );
                            editor.prepare_highlighting(window, cx);
                        }
                        if std::env::var_os("OKILUM_BIDI_SELECT").is_some() {
                            editor.set_selected_range(10..12, cx);
                        }
                        editor
                    });
                    editor.read(cx).focus_handle(cx).focus(window, cx);
                    let fixture = cx.new(|cx| {
                        let live = std::env::var_os("OKILUM_BIDI_LIVE").is_some();
                        let subscription = cx.observe(&editor, |this: &mut Fixture, _, cx| {
                            let _ = this.editor.read(cx).source_stamp();
                            this.record(cx);
                        });
                        Fixture {
                            editor,
                            live,
                            _subscription: subscription,
                        }
                    });
                    let recorded = fixture.clone();
                    cx.on_action(move |_: &Record, cx| recorded.read(cx).record(cx));
                    cx.new(|cx| Root::new(fixture, window, cx))
                },
            )
            .detach();
            cx.activate(true);
        });
}
