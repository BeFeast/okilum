//! «Choose local folder…» from the network vault Sync offer (#3551, #2091):
//! the person names where a working copy would go, Okilum checks the folder
//! as they type and then shows the source and destination for confirmation.
//!
//! This step is read-only. The check runs off the UI thread (a stalled share
//! must not freeze the window) and never creates the folder; copying is
//! #3552 and connecting the copy is #3553. The rules are in
//! [`okilum_core::local_copy`].
use gpui::*;
use gpui_component::{
    button::{Button, ButtonVariants},
    h_flex,
    input::{Input, InputEvent, InputState},
    v_flex, Disableable as _, Sizable as _, WindowExt,
};
use okilum_core::local_copy::{Destination, Refusal};
use std::path::{Path, PathBuf};

enum Verdict {
    Checking,
    Accepted(Destination),
    Refused(String),
}

struct LocalCopy {
    source: PathBuf,
    home: Option<PathBuf>,
    input: Entity<InputState>,
    verdict: Verdict,
    /// Only the newest check may show its answer.
    generation: u64,
    /// The confirmation preview, after «Review».
    preview: Option<Destination>,
    _input_events: Subscription,
}

/// A folder named in the field: `~` is the home folder, surrounding spaces
/// are not part of it.
fn typed_path(value: &str, home: Option<&Path>) -> PathBuf {
    let value = value.trim();
    if let Some(rest) = value
        .strip_prefix("~/")
        .or_else(|| (value == "~").then_some(""))
    {
        if let Some(home) = home {
            return home.join(rest);
        }
    }
    PathBuf::from(value)
}

/// Where a new copy goes unless the person picks another folder.
fn suggested(source: &Path, home: Option<&Path>) -> String {
    let name = source.file_name().unwrap_or(source.as_os_str());
    home.map(|home| home.join("Okilum").join(name))
        .map(|path| okilum_core::vault::display_path(&path))
        .unwrap_or_default()
}

fn check(source: &Path, destination: &Path) -> Result<Destination, Refusal> {
    #[cfg(all(target_os = "linux", debug_assertions))]
    if let Some(mount) = std::env::var_os("OKILUM_VERIFY_REMOTE_MOUNT") {
        // The verify rig cannot mount a share; treat this folder as one.
        let mount = Path::new(&mount)
            .canonicalize()
            .unwrap_or_else(|_| mount.into());
        return okilum_core::local_copy::check_with(source, destination, &|path| {
            path.starts_with(&mount)
                || okilum_core::watch::is_network_root(path)
                || okilum_core::watch::is_remote_fuse_root(path)
        });
    }
    okilum_core::local_copy::check(source, destination)
}

impl LocalCopy {
    fn new(
        source: PathBuf,
        home: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let value = suggested(&source, home.as_deref());
        let input = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("Folder on this computer");
            input.set_value(value, window, cx);
            input
        });
        let input_events =
            cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
                InputEvent::Change => this.recheck(cx),
                InputEvent::PressEnter { .. } => this.review(window, cx),
                _ => {}
            });
        let mut this = Self {
            source,
            home,
            input,
            verdict: Verdict::Checking,
            generation: 0,
            preview: None,
            _input_events: input_events,
        };
        this.recheck(cx);
        this
    }

    fn recheck(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        self.verdict = Verdict::Checking;
        let source = self.source.clone();
        let destination = typed_path(&self.input.read(cx).value(), self.home.as_deref());
        let checked = cx.background_spawn(async move { check(&source, &destination) });
        cx.spawn(async move |this, cx| {
            let checked = checked.await;
            this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.verdict = match checked {
                    Ok(destination) => Verdict::Accepted(destination),
                    Err(refusal) => Verdict::Refused(refusal.to_string()),
                };
                cx.notify();
            })
        })
        .detach();
        cx.notify();
    }

    fn review(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if let Verdict::Accepted(destination) = &self.verdict {
            self.preview = Some(destination.clone());
            cx.notify();
        }
    }

    fn render_choose(&self, cx: &mut Context<Self>) -> Div {
        let palette = crate::brand::palette(cx);
        let status = match &self.verdict {
            Verdict::Checking => div()
                .text_color(palette.text_muted)
                .child("Checking the folder\u{2026}"),
            Verdict::Refused(reason) => div()
                .debug_selector(|| "local-copy-refusal".into())
                .text_color(palette.danger)
                .child(reason.clone()),
            Verdict::Accepted(destination) => div()
                .debug_selector(|| "local-copy-accepted".into())
                .text_color(palette.text_muted)
                .child(if destination.exists {
                    "This empty folder can hold the copy."
                } else {
                    "Okilum will create this folder for the copy."
                }),
        };
        let accepted = matches!(self.verdict, Verdict::Accepted(_));
        v_flex()
            .gap_2()
            .text_sm()
            .child(source_line(&self.source, cx))
            .child(div().child("Copy to"))
            .child(Input::new(&self.input))
            .child(status)
            .child(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(
                        Button::new("local-copy-cancel")
                            .ghost()
                            .label("Cancel")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("local-copy-review")
                            .primary()
                            .label("Review")
                            .disabled(!accepted)
                            .on_click(cx.listener(|this, _, window, cx| this.review(window, cx))),
                    ),
            )
    }

    fn render_preview(&self, destination: &Destination, cx: &mut Context<Self>) -> Div {
        let palette = crate::brand::palette(cx);
        v_flex()
            .debug_selector(|| "local-copy-preview".into())
            .gap_2()
            .text_sm()
            .child(source_line(&destination.source, cx))
            .child(
                v_flex()
                    .child(div().text_color(palette.text_muted).child("Copy to"))
                    .child(div().child(okilum_core::vault::display_path(&destination.path))),
            )
            .child(
                div().text_color(palette.text_muted).child(
                    "Nothing has been copied yet. Copying is not available in this version.",
                ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(
                        Button::new("local-copy-back")
                            .ghost()
                            .label("Back")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.preview = None;
                                this.recheck(cx);
                            })),
                    )
                    .child(
                        Button::new("local-copy-close")
                            .primary()
                            .label("Close")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    ),
            )
    }
}

fn source_line(source: &Path, cx: &App) -> Div {
    let palette = crate::brand::palette(cx);
    v_flex()
        .child(div().text_color(palette.text_muted).child("Copy from"))
        .child(div().child(okilum_core::vault::display_path(source)))
}

impl Render for LocalCopy {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match self.preview.clone() {
            Some(destination) => self.render_preview(&destination, cx),
            None => self.render_choose(cx),
        }
    }
}

/// «Choose folder…» in the network vault Sync offer. Read-only until the
/// copy exists (#3552), so the offer stays until it is answered.
pub fn offer_button(source: PathBuf, home: Option<PathBuf>) -> Button {
    Button::new("network-sync-local-folder")
        .small()
        .ghost()
        .label("Choose folder\u{2026}")
        .on_click(move |_, window, cx| open(source.clone(), home.clone(), window, cx))
}

/// Open the destination step for the network vault at `source`; `home` is
/// the person's home folder, for the suggestion and `~`.
pub fn open(source: PathBuf, home: Option<PathBuf>, window: &mut Window, cx: &mut App) {
    let panel = cx.new(|cx| LocalCopy::new(source, home, window, cx));
    let input = panel.read(cx).input.clone();
    window.open_dialog(cx, move |dialog, _, _| {
        let confirm = panel.clone();
        dialog
            .title("Local copy of this vault")
            .width(px(520.))
            // Enter means Review while choosing; it closes only the preview.
            .on_ok(move |_, window, cx| {
                confirm.update(cx, |this, cx| {
                    let previewing = this.preview.is_some();
                    this.review(window, cx);
                    previewing
                })
            })
            .child(panel.clone())
    });
    window.defer(cx, move |window, cx| {
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn tilde_and_surrounding_spaces_name_the_home_folder() {
        let home = std::env::temp_dir().join("person");
        let at = Some(home.as_path());
        assert_eq!(
            typed_path("  ~/Okilum/Vault ", at),
            home.join("Okilum/Vault")
        );
        assert_eq!(typed_path("~", at), home);
        assert_eq!(typed_path("~other/x", at), PathBuf::from("~other/x"));
        assert_eq!(typed_path("~/x", None), PathBuf::from("~/x"));
    }

    #[test]
    fn the_suggestion_is_a_vault_named_folder_under_home() {
        let home = std::env::temp_dir().join("person");
        let source = std::env::temp_dir().join("share").join("Team notes");
        assert_eq!(
            PathBuf::from(suggested(&source, Some(&home))),
            home.join("Okilum").join("Team notes")
        );
        assert_eq!(suggested(&source, None), "");
    }
}
