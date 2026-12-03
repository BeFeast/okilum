//! Native text input for AcroForm text and editable combo fields.

use gpui::{
    canvas, div, fill, point, prelude::*, px, rgb, size, Bounds, ClipboardItem, Context,
    ElementInputHandler, EntityInputHandler, FocusHandle, HighlightStyle, KeyDownEvent, Pixels,
    Point, StyledText, TextLayout, UTF16Selection, Window,
};
use std::ops::Range;

pub(super) struct FormText {
    pub(super) value: String,
    multiline: bool,
    focus: FocusHandle,
    anchor: usize,
    caret: usize,
    marked: Option<Range<usize>>,
    layout: Option<TextLayout>,
}

impl FormText {
    pub(super) fn new(value: String, multiline: bool, cx: &mut Context<Self>) -> Self {
        let caret = value.len();
        Self {
            value,
            multiline,
            focus: cx.focus_handle(),
            anchor: caret,
            caret,
            marked: None,
            layout: None,
        }
    }

    pub(super) fn set(&mut self, value: String, cx: &mut Context<Self>) {
        self.value = value;
        self.collapse(self.value.len());
        self.marked = None;
        cx.notify();
    }

    fn selection(&self) -> Range<usize> {
        self.anchor.min(self.caret)..self.anchor.max(self.caret)
    }

    fn collapse(&mut self, index: usize) {
        self.anchor = index;
        self.caret = index;
    }

    fn to_utf16(&self, range: Range<usize>) -> Range<usize> {
        self.value[..range.start].encode_utf16().count()
            ..self.value[..range.end].encode_utf16().count()
    }

    fn to_bytes(&self, range: Range<usize>) -> Range<usize> {
        utf16_to_byte(&self.value, range.start)..utf16_to_byte(&self.value, range.end)
    }

    fn replace(&mut self, range: Option<Range<usize>>, text: &str) -> Range<usize> {
        let range = range
            .map(|range| self.to_bytes(range))
            .or_else(|| self.marked.take())
            .unwrap_or_else(|| self.selection());
        let text = if self.multiline {
            text.replace("\r\n", "\n")
                .replace('\r', "\n")
                .replace('\0', "")
        } else {
            text.replace(['\r', '\n', '\0'], "")
        };
        let inserted = range.start..range.start + text.len();
        self.value.replace_range(range, &text);
        self.collapse(inserted.end);
        self.marked = None;
        inserted
    }

    fn previous(&self) -> usize {
        self.value[..self.caret]
            .char_indices()
            .next_back()
            .map_or(0, |(i, _)| i)
    }

    fn next(&self) -> usize {
        self.caret
            + self.value[self.caret..]
                .chars()
                .next()
                .map_or(0, char::len_utf8)
    }

    fn key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let mods = event.keystroke.modifiers;
        let primary = if cfg!(target_os = "macos") {
            mods.platform
        } else {
            mods.control
        };
        let selection = self.selection();
        match event.keystroke.key.as_str() {
            "a" if primary => {
                self.anchor = 0;
                self.caret = self.value.len();
            }
            "c" | "x" if primary && !selection.is_empty() => {
                cx.write_to_clipboard(ClipboardItem::new_string(self.value[selection].to_owned()));
                if event.keystroke.key == "x" {
                    self.replace(None, "");
                }
            }
            "v" if primary => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    self.replace(None, &text);
                }
            }
            "enter" if self.multiline => {
                self.replace(None, "\n");
            }
            "backspace" => {
                if selection.is_empty() {
                    self.anchor = self.previous();
                }
                self.replace(None, "");
            }
            "delete" => {
                if selection.is_empty() {
                    self.anchor = self.next();
                }
                self.replace(None, "");
            }
            key @ ("left" | "right" | "home" | "end") => {
                self.caret = match key {
                    "left" if mods.shift || selection.is_empty() => self.previous(),
                    "left" => selection.start,
                    "right" if mods.shift || selection.is_empty() => self.next(),
                    "right" => selection.end,
                    "home" => self.value[..self.caret].rfind('\n').map_or(0, |i| i + 1),
                    _ => self.value[self.caret..]
                        .find('\n')
                        .map_or(self.value.len(), |i| self.caret + i),
                };
                if !mods.shift {
                    self.anchor = self.caret;
                }
            }
            _ => return,
        }
        self.marked = None;
        cx.notify();
        cx.stop_propagation();
    }
}

fn utf16_to_byte(text: &str, offset: usize) -> usize {
    let mut units = 0;
    for (byte, ch) in text.char_indices() {
        units += ch.len_utf16();
        if units > offset {
            return byte;
        }
    }
    text.len()
}

impl EntityInputHandler for FormText {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let bytes = self.to_bytes(range);
        *actual = Some(self.to_utf16(bytes.clone()));
        self.value.get(bytes).map(str::to_owned)
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.to_utf16(self.selection()),
            reversed: self.caret < self.anchor,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.clone().map(|range| self.to_utf16(range))
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.replace(range, text);
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selection: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let inserted = self.replace(range, text);
        if let Some(selection) = selection {
            let text = &self.value[inserted.clone()];
            self.anchor = inserted.start + utf16_to_byte(text, selection.start);
            self.caret = inserted.start + utf16_to_byte(text, selection.end);
        }
        self.marked = Some(inserted);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        if let Some(layout) = &self.layout {
            let index = utf16_to_byte(&self.value, range.start);
            if let Some(position) = layout.position_for_index(index) {
                return Some(Bounds::new(position, size(px(1.), layout.line_height())));
            }
        }
        Some(bounds)
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        let index = self.layout.as_ref()?.index_for_position(point).ok()?;
        self.value
            .get(..index)
            .map(|prefix| prefix.encode_utf16().count())
    }
}

impl Render for FormText {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.focus.is_focused(window);
        let focus = self.focus.clone();
        let entity = cx.entity();
        let selection = self.selection();
        let caret = (focused && selection.is_empty()).then_some(self.caret);
        let mut text = StyledText::new(self.value.clone());
        if focused && !selection.is_empty() {
            text = text.with_highlights([(
                selection,
                HighlightStyle {
                    background_color: Some(rgb(0xcce1ff).into()),
                    ..Default::default()
                },
            )]);
        }
        let layout = text.layout().clone();
        self.layout = Some(layout.clone());
        div()
            .id("form-text")
            .relative()
            .track_focus(&self.focus)
            .tab_index(0)
            .w_full()
            .min_h(px(if self.multiline { 64. } else { 30. }))
            .px(px(8.))
            .py(px(6.))
            .rounded(px(4.))
            .border_1()
            .border_color(if focused {
                rgb(0x2563eb)
            } else {
                rgb(0xd0d7de)
            })
            .cursor_text()
            .on_click(cx.listener(|this, event: &gpui::ClickEvent, window, cx| {
                window.focus(&this.focus, cx);
                let index = this
                    .layout
                    .as_ref()
                    .and_then(|layout| layout.index_for_position(event.position()).ok())
                    .filter(|index| this.value.is_char_boundary(*index))
                    .unwrap_or(this.value.len());
                this.collapse(index);
                cx.notify();
            }))
            .on_key_down(cx.listener(Self::key_down))
            .child(text)
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, cx| {
                        window.handle_input(&focus, ElementInputHandler::new(bounds, entity), cx);
                        if let Some(index) = caret {
                            let position = layout
                                .position_for_index(index)
                                .unwrap_or(bounds.origin + point(px(8.), px(6.)));
                            let caret_bounds = Bounds::new(
                                position,
                                size(px(1.), layout.line_height().max(px(13.))),
                            );
                            window.paint_quad(fill(caret_bounds, rgb(0x1f2328)));
                        }
                    },
                )
                .absolute()
                .size_full(),
            )
    }
}
