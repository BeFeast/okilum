//! Display-only HTML blocks for the native file preview.

use super::*;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct HtmlText {
    pub title: String,
    pub body: Vec<HtmlLine>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct HtmlLine {
    pub heading_level: Option<u8>,
    pub list_depth: usize,
    pub text: String,
}

/// Parse standalone HTML into display text and layout metadata. URLs and markup
/// are discarded, leaving anchor labels as ordinary text.
pub fn html_to_text(source: &str) -> HtmlText {
    let dom = parse_document(RcDom::default(), ParseOpts::default()).one(source);
    let Some(html) = child_with_tag(&dom.document, "html") else {
        return HtmlText::default();
    };
    let title = child_with_tag(&html, "head")
        .and_then(|head| child_with_tag(&head, "title"))
        .and_then(|title| display_lines(title).into_iter().next())
        .map_or_else(String::new, |line| line.text);
    let body = child_with_tag(&html, "body").map_or_else(Vec::new, display_lines);
    HtmlText { title, body }
}

#[derive(Default)]
struct Display {
    lines: Vec<HtmlLine>,
    text: String,
    heading_level: Option<u8>,
    lists: Vec<Option<OrderedList>>,
    marker: Option<String>,
}

struct OrderedList {
    next: i64,
    step: i64,
}

impl OrderedList {
    fn new(node: &Handle) -> Self {
        let reversed = has_attr(node, "reversed");
        let next = integer_attr(node, "start").unwrap_or_else(|| {
            if reversed {
                node.children
                    .borrow()
                    .iter()
                    .filter(|child| tag(child) == Some("li"))
                    .count() as i64
            } else {
                1
            }
        });
        Self {
            next,
            step: if reversed { -1 } else { 1 },
        }
    }
}

fn integer_attr(node: &Handle, key: &str) -> Option<i64> {
    with_attr(node, key, |value| value?.trim().parse().ok())
}

impl Display {
    fn start_item(&mut self, node: &Handle) {
        self.marker = Some(match self.lists.last_mut().and_then(Option::as_mut) {
            Some(list) => {
                let number = integer_attr(node, "value").unwrap_or(list.next);
                list.next = number.saturating_add(list.step);
                format!("{number}. ")
            }
            None => "• ".into(),
        });
    }

    fn flush(&mut self) {
        let mut words = self.text.split_ascii_whitespace();
        if let Some(first) = words.next() {
            let mut text = self.marker.take().unwrap_or_default();
            text.push_str(first);
            for word in words {
                text.push(' ');
                text.push_str(word);
            }
            self.lines.push(HtmlLine {
                heading_level: self.heading_level,
                list_depth: self.lists.len(),
                text,
            });
        }
        self.text.clear();
    }
}

enum Visit {
    Enter(Handle),
    Exit(Handle),
}

fn display_lines(root: Handle) -> Vec<HtmlLine> {
    let mut display = Display::default();
    let mut pending: Vec<_> = root
        .children
        .borrow()
        .iter()
        .rev()
        .cloned()
        .map(Visit::Enter)
        .collect();
    // Explicit enter/exit events preserve sibling boundaries and list state
    // without using the call stack for document nesting.
    while let Some(visit) = pending.pop() {
        match visit {
            Visit::Enter(node) => match &node.data {
                NodeData::Text { contents } => display.text.push_str(&contents.borrow()),
                NodeData::Element { name, .. } => {
                    let name = name.local.as_ref();
                    // Active, embedded and media elements contribute no text:
                    // neither their source nor their fallback content.
                    if matches!(
                        name,
                        "script"
                            | "style"
                            | "template"
                            | "noscript"
                            | "iframe"
                            | "object"
                            | "embed"
                            | "noembed"
                            | "frameset"
                            | "frame"
                            | "noframes"
                            | "audio"
                            | "video"
                            | "canvas"
                            | "title"
                            | "svg"
                            | "math"
                    ) || has_attr(&node, "hidden")
                    {
                        continue;
                    }
                    if name == "br" || is_block_tag(name) {
                        display.flush();
                    }
                    if is_block_tag(name) {
                        match name {
                            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                                display.heading_level = Some(name.as_bytes()[1] - b'0');
                            }
                            "ul" | "ol" => {
                                display.marker = None;
                                display
                                    .lists
                                    .push((name == "ol").then(|| OrderedList::new(&node)));
                            }
                            "li" => display.start_item(&node),
                            _ => {}
                        }
                        pending.push(Visit::Exit(node.clone()));
                    }
                    pending.extend(
                        node.children
                            .borrow()
                            .iter()
                            .rev()
                            .cloned()
                            .map(Visit::Enter),
                    );
                }
                _ => {}
            },
            Visit::Exit(node) => {
                display.flush();
                match tag(&node) {
                    Some("h1" | "h2" | "h3" | "h4" | "h5" | "h6") => display.heading_level = None,
                    Some("ul" | "ol") => {
                        display.lists.pop();
                    }
                    Some("li") => display.marker = None,
                    _ => {}
                }
            }
        }
    }
    display.flush();
    display.lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_title_and_body_without_active_or_hidden_content() {
        let preview = html_to_text(
            r#"<title>Rocks &amp; Sand</title>
               <p>Sea<em>side</em>
                  <a href="https://example.invalid/">walk</a><br>Bring water</p>
               <script>script content</script><style>style content</style>
               <iframe>frame content</iframe><template>template content</template>
               <p hidden>hidden text</p><img src="https://example.invalid/image">
               <p>&lt;tag&gt; is literal text</p>"#,
        );
        assert_eq!(preview.title, "Rocks & Sand");
        let text: Vec<_> = preview.body.iter().map(|line| line.text.as_str()).collect();
        assert_eq!(
            text,
            ["Seaside walk", "Bring water", "<tag> is literal text"]
        );
    }

    #[test]
    fn drops_embedded_and_media_fallback_text() {
        let preview = html_to_text(
            r#"<p>Before</p>
               <noembed>noembed text <iframe src="https://example.invalid/a"></iframe></noembed>
               <noframes>noframes text</noframes><embed src="https://example.invalid/b">
               <video src="https://example.invalid/c">video text</video>
               <audio>audio text</audio><canvas>canvas text</canvas>
               <iframe srcdoc="<p>srcdoc text</p>"></iframe><p>After</p>"#,
        );
        let text: Vec<_> = preview.body.iter().map(|line| line.text.as_str()).collect();
        assert_eq!(text, ["Before", "After"]);
    }

    #[test]
    fn preserves_headings_paragraphs_and_list_order() {
        let preview = html_to_text(
            "<h2>Harbor</h2><p>Forecast</p><p>Lookout</p>\
             <ol reversed start=5><li><p>Launch</p><ul><li>Compass</ul>\
             <li value=3>Return<li>Dock</ol><p>Complete</p>",
        );
        let lines: Vec<_> = preview
            .body
            .iter()
            .map(|line| (line.heading_level, line.list_depth, line.text.as_str()))
            .collect();
        assert_eq!(
            lines,
            [
                (Some(2), 0, "Harbor"),
                (None, 0, "Forecast"),
                (None, 0, "Lookout"),
                (None, 1, "5. Launch"),
                (None, 2, "• Compass"),
                (None, 1, "3. Return"),
                (None, 1, "2. Dock"),
                (None, 0, "Complete"),
            ]
        );
    }
}
