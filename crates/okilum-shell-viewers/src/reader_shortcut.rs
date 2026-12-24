//! Windows Shell Link (`.lnk`) shortcuts in a vault (#4164).
//!
//! The shortcut stays an ordinary vault file. Its target is read from the
//! MS-SHLLINK fields by `okilum_core::shell_link` on a background thread. A
//! Markdown target is shown read-only below a "Windows shortcut" card: no
//! editor, no save, no alias identity, no write-through. A folder, another
//! file, or a network target is only described, with "Reveal target" for a
//! local one. Nothing here opens, executes, or launches the shortcut or its
//! target.
use crate::prelude::*;
use okilum_core::shell_link::{self, LinkTarget};

pub fn eligible(rel: &str) -> bool {
    shell_link::is_shell_link(rel)
}

/// Reveals a local path in the platform file manager (the app's `reveal`).
pub type RevealFn = Rc<dyn Fn(&Path, &mut Window, &mut App)>;

enum State {
    Loading,
    Note {
        target: PathBuf,
        text: SharedString,
    },
    Other(LinkTarget),
    /// A note target that could not be read (too large, permissions).
    NoteFailed {
        target: PathBuf,
        error: String,
    },
}

pub struct ShortcutPreview {
    path: PathBuf,
    details: String,
    state: State,
    generation: usize,
    reveal: RevealFn,
    _task: Option<Task<()>>,
}

impl ShortcutPreview {
    pub fn new(path: PathBuf, details: String, reveal: RevealFn, cx: &mut Context<Self>) -> Self {
        let mut view = Self {
            path,
            details,
            state: State::Loading,
            generation: 0,
            reveal,
            _task: None,
        };
        view.load(cx);
        view
    }

    pub fn reload(&mut self, path: PathBuf, details: String, cx: &mut Context<Self>) {
        self.path = path;
        self.details = details;
        self.load(cx);
    }

    /// The target note's text when one is shown (tests and copy).
    pub fn note_text(&self) -> Option<&str> {
        match &self.state {
            State::Note { text, .. } => Some(text.as_ref()),
            _ => None,
        }
    }

    pub fn status(&self) -> String {
        match &self.state {
            State::Loading => "Reading shortcut…".into(),
            State::Note { target, .. } => LinkTarget::Note(target.clone()).message(),
            State::Other(target) => target.message(),
            State::NoteFailed { error, .. } => error.clone(),
        }
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        let path = self.path.clone();
        // Keep the shown note while a reload of the same shortcut runs.
        if !matches!(self.state, State::Note { .. }) {
            self.state = State::Loading;
        }
        cx.notify();
        let task = cx.spawn(async move |this, cx| {
            // Parsing, stat and the note read all stay off the UI thread; a
            // network target is reported without any file-system access.
            let state = cx
                .background_executor()
                .spawn(async move {
                    match shell_link::resolve(&path) {
                        LinkTarget::Note(target) => match shell_link::read_target_note(&target) {
                            Ok(text) => State::Note {
                                target,
                                text: text.into(),
                            },
                            Err(error) => State::NoteFailed {
                                target,
                                error: format!("{error:#}"),
                            },
                        },
                        other => State::Other(other),
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.generation == generation {
                    this.state = state;
                    cx.notify();
                }
            });
        });
        self._task = Some(task);
    }

    fn revealable(&self) -> Option<PathBuf> {
        match &self.state {
            State::Note { target, .. } | State::NoteFailed { target, .. } => Some(target.clone()),
            State::Other(LinkTarget::Folder(path) | LinkTarget::File(path)) => Some(path.clone()),
            _ => None,
        }
    }

    fn target_label(&self) -> Option<String> {
        match &self.state {
            State::Note { target, .. } | State::NoteFailed { target, .. } => {
                Some(okilum_core::vault::display_path(target))
            }
            State::Other(LinkTarget::Folder(path) | LinkTarget::File(path)) => {
                Some(okilum_core::vault::display_path(path))
            }
            State::Other(LinkTarget::Network(path) | LinkTarget::Missing(path)) => {
                Some(path.clone())
            }
            _ => None,
        }
    }
}

impl Render for ShortcutPreview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let column_width = px(reader_ui_state::note_column_width(cx));
        let name = self
            .path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("Shortcut")
            .to_owned();
        let warning = !matches!(self.state, State::Note { .. } | State::Loading);
        let mut card = v_flex()
            .debug_selector(|| "shortcut-preview-card".into())
            .w_full()
            .p_4()
            .gap_2()
            .border_1()
            .border_color(theme.border)
            .rounded_lg()
            .bg(theme.secondary.opacity(0.35))
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(Icon::new(IconName::ExternalLink).size(px(14.)))
                    .child(div().child("Windows shortcut")),
            )
            .child(
                div()
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.foreground)
                    .child(name),
            );
        if let Some(target) = self.target_label() {
            card = card.child(
                div()
                    .debug_selector(|| "shortcut-preview-target".into())
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(format!("Target: {target}")),
            );
        }
        // Dark text with an icon: readable (and OCR-stable) in both themes.
        card = card.child(
            h_flex()
                .debug_selector(|| "shortcut-preview-status".into())
                .w_full()
                .gap_2()
                .items_start()
                .text_sm()
                .text_color(theme.foreground)
                .child(
                    Icon::new(if warning {
                        IconName::TriangleAlert
                    } else {
                        IconName::Info
                    })
                    .size(px(14.))
                    .text_color(if warning {
                        theme.danger
                    } else {
                        theme.muted_foreground
                    }),
                )
                .child(div().flex_1().min_w_0().child(self.status())),
        );
        if let Some(target) = self.revealable() {
            let reveal = self.reveal.clone();
            card = card.child(
                h_flex().pt_1().child(
                    Button::new("shortcut-preview-reveal")
                        .debug_selector(|| "shortcut-preview-reveal".into())
                        .small()
                        .outline()
                        .icon(IconName::FolderOpen)
                        .label(platform::labels::Os::CURRENT.reveal_named("target"))
                        .on_click(move |_, window, cx| reveal(&target, window, cx)),
                ),
            );
        }
        let mut column = v_flex()
            .w_full()
            .max_w(column_width)
            .mx_auto()
            .px(px(READER_SIDE_PADDING))
            .py_6()
            .gap_4()
            .child(card);
        if let State::Note { text, .. } = &self.state {
            let view = (crate::hooks::markdown_plugins(cx))(
                TextView::markdown("shortcut-target-note", text.clone()),
                Arc::new(|_, _, _, _| {}),
                Arc::new(|_| Some(MarkdownImage::Unavailable)),
                SelectionFormat::Plain,
            )
            .style(reader_fonts::text_style(cx))
            .font_family(reader_fonts::note(cx))
            .text_color(cx.theme().foreground)
            .link_presentation(|_| gpui_component::text::LinkPresentation {
                inert: true,
                ..Default::default()
            })
            .selectable(true)
            .scrollable(false)
            .w_full();
            column = column.child(
                div()
                    .debug_selector(|| "shortcut-target-note".into())
                    .w_full()
                    .child(view),
            );
        }
        column = column.child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(self.details.clone()),
        );
        div()
            .id("reader-shortcut-scroll")
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .child(column)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    fn fixture(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../okilum-core/tests/fixtures/shell_link")
            .join(name)
    }

    fn no_reveal(_: &Path, _: &mut Window, _: &mut App) {}

    fn open(name: &str, cx: &mut TestAppContext) -> Entity<ShortcutPreview> {
        cx.update(test_init);
        let view =
            cx.new(|cx| ShortcutPreview::new(fixture(name), String::new(), Rc::new(no_reveal), cx));
        cx.run_until_parked();
        view
    }

    #[test]
    fn eligible_matches_lnk_only() {
        assert!(eligible("Plan shortcut.lnk"));
        assert!(eligible("a/B.LNK"));
        assert!(!eligible("Plan.md"));
        assert!(!eligible("Guide.url"));
    }

    #[gpui::test]
    fn markdown_target_is_shown_read_only(cx: &mut TestAppContext) {
        let view = open("relative-only.lnk", cx);
        view.read_with(cx, |view, _| {
            assert!(view
                .note_text()
                .is_some_and(|text| text.contains("Reached through a shortcut.")));
            assert!(view.status().contains("Read-only"));
        });
    }

    #[gpui::test]
    fn broken_program_and_network_targets_show_a_message(cx: &mut TestAppContext) {
        for (name, expected) in [
            ("broken.lnk", "target is missing"),
            ("program.lnk", "never runs"),
            ("unc.lnk", "network location"),
            ("folder.lnk", "folder"),
        ] {
            let view = open(name, cx);
            view.read_with(cx, |view, _| {
                assert!(view.note_text().is_none(), "{name}");
                assert!(
                    view.status().contains(expected),
                    "{name}: {}",
                    view.status()
                );
            });
        }
    }
}
