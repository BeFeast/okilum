//! A masked GPUI input with zeroizing storage and no undo or clipboard export.
use super::*;

#[derive(Default)]
pub(super) struct PasswordEntry {
    value: zeroize::Zeroizing<String>,
    selected: Range<usize>,
    marked: Option<Range<usize>>,
}

impl PasswordEntry {
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn submit(&mut self) -> pdf_engine::SecretString {
        let secret = pdf_engine::SecretString::from(self.value.as_str());
        self.clear();
        secret
    }

    pub fn is_empty(&self) -> bool {
        self.value.is_empty()
    }

    pub fn display(&self) -> String {
        "•".repeat(self.value.chars().count())
    }

    pub fn select_all(&mut self) {
        self.selected = 0..self.value.encode_utf16().count();
    }

    pub fn backspace(&mut self) {
        if self.selected.is_empty() {
            let prefix = &self.value[..self.byte_index(self.selected.start)];
            self.selected.start -= prefix.chars().next_back().map_or(0, char::len_utf16);
        }
        self.replace(None, "");
    }

    fn byte_index(&self, offset: usize) -> usize {
        let mut units = 0;
        for (byte, char) in self.value.char_indices() {
            if units >= offset {
                return byte;
            }
            units += char.len_utf16();
        }
        self.value.len()
    }

    pub(super) fn replace(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
    ) -> Option<Range<usize>> {
        let range = range
            .or_else(|| self.marked.clone())
            .unwrap_or_else(|| self.selected.clone());
        let (start, end) = (self.byte_index(range.start), self.byte_index(range.end));
        if start > end {
            return None;
        }
        let len = self
            .value
            .len()
            .saturating_sub(end - start)
            .saturating_add(text.len());
        if len > 4096 || text.contains(['\n', '\r', '\0']) {
            return None;
        }
        // Allocate once. Replacing the value wipes its entire old allocation.
        let mut value = zeroize::Zeroizing::new(String::with_capacity(len));
        value.push_str(&self.value[..start]);
        value.push_str(text);
        value.push_str(&self.value[end..]);
        self.value = value;
        let inserted = range.start..(range.start + text.encode_utf16().count());
        self.selected = inserted.end..inserted.end;
        self.marked = None;
        Some(inserted)
    }
}

impl PdfViewer {
    fn accepts_password_input(&self) -> bool {
        self.save_password_prompt.is_some() || matches!(self.state, State::Locked { .. })
    }
}

impl EntityInputHandler for PdfViewer {
    fn text_for_range(
        &mut self,
        _: Range<usize>,
        _: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        None
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        self.accepts_password_input().then(|| UTF16Selection {
            range: self.password_entry.selected.clone(),
            reversed: false,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.password_entry.marked.clone()
    }

    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {
        self.password_entry.marked = None;
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.accepts_password_input() {
            self.password_entry.replace(range, text);
            cx.notify();
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.accepts_password_input() {
            if let Some(inserted) = self.password_entry.replace(range, text) {
                if let Some(selected) = selected {
                    let len = inserted.len();
                    self.password_entry.selected = (inserted.start + selected.start.min(len))
                        ..(inserted.start + selected.end.min(len));
                }
                self.password_entry.marked = Some(inserted);
                cx.notify();
            }
        }
    }

    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        Some(bounds)
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }

    fn text_input_configuration(
        &mut self,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> TextInputConfiguration {
        TextInputConfiguration {
            autocorrect: false,
            suggestions: false,
            ..Default::default()
        }
    }
}
