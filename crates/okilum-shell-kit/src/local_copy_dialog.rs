//! Review and explicitly create a local working copy of a network vault.
use gpui::{prelude::FluentBuilder as _, *};
use gpui_component::{
    button::{Button, ButtonVariants},
    h_flex,
    input::{Input, InputEvent, InputState},
    v_flex, Disableable as _, Sizable as _, WindowExt,
};
use okilum_core::local_copy::{self, Cancelled, Destination, Progress, Refusal, VerifiedCopy};
use std::{
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

enum Verdict {
    Checking,
    Accepted(Destination),
    Refused(String),
}

enum CopyState {
    Review,
    Running(Arc<Progress>),
    Cancelled,
    Failed(String),
    Complete(VerifiedCopy, Option<String>),
    Opening,
}

type OpenCopy = Rc<dyn Fn(PathBuf, bool, &mut App) -> anyhow::Result<()>>;

struct LocalCopy {
    source: PathBuf,
    home: Option<PathBuf>,
    input: Entity<InputState>,
    verdict: Verdict,
    /// Only the newest check may show its answer.
    generation: u64,
    /// The confirmation preview, after «Review».
    preview: Option<Destination>,
    copy: CopyState,
    open_copy: OpenCopy,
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

#[cfg(all(target_os = "linux", debug_assertions))]
fn rig_mount() -> Option<PathBuf> {
    // The verify rig cannot mount a share; treat this folder as one.
    let mount = PathBuf::from(std::env::var_os("OKILUM_VERIFY_REMOTE_MOUNT")?);
    Some(mount.canonicalize().unwrap_or(mount))
}

#[cfg(all(target_os = "linux", debug_assertions))]
fn remote_in_rig(path: &Path, mount: &Path) -> bool {
    path.starts_with(mount)
        || okilum_core::watch::is_network_root(path)
        || okilum_core::watch::is_remote_fuse_root(path)
}

fn check(source: &Path, destination: &Path) -> Result<Destination, Refusal> {
    #[cfg(all(target_os = "linux", debug_assertions))]
    if let Some(mount) = rig_mount() {
        return local_copy::check_with(source, destination, &|path| remote_in_rig(path, &mount));
    }
    local_copy::check(source, destination)
}

fn copy(destination: &Destination, progress: &Progress) -> anyhow::Result<VerifiedCopy> {
    #[cfg(all(target_os = "linux", debug_assertions))]
    if let Some(mount) = rig_mount() {
        return local_copy::create_with_mount_probe(destination, progress, &|path| {
            remote_in_rig(path, &mount)
        });
    }
    local_copy::create(destination, progress)
}

fn verify(copy: &VerifiedCopy) -> anyhow::Result<PathBuf> {
    #[cfg(all(target_os = "linux", debug_assertions))]
    if let Some(mount) = rig_mount() {
        return copy.verify_with_mount_probe(&|path| remote_in_rig(path, &mount));
    }
    copy.verify()
}

impl LocalCopy {
    fn new(
        source: PathBuf,
        home: Option<PathBuf>,
        open_copy: OpenCopy,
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
            copy: CopyState::Review,
            open_copy,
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
        if let (None, Verdict::Accepted(destination)) = (&self.preview, &self.verdict) {
            self.preview = Some(destination.clone());
            cx.notify();
        }
    }

    fn start_copy(&mut self, cx: &mut Context<Self>) {
        if matches!(
            self.copy,
            CopyState::Running(_) | CopyState::Complete(..) | CopyState::Opening
        ) {
            return;
        }
        let Some(destination) = self.preview.clone() else {
            return;
        };
        let progress = Arc::new(Progress::default());
        self.copy = CopyState::Running(progress.clone());
        let worker = cx.background_spawn(async move { copy(&destination, &progress) });
        cx.spawn(async move |this, cx| {
            let result = worker.await;
            this.update(cx, |this, cx| {
                this.copy = match result {
                    Ok(copy) => CopyState::Complete(copy, None),
                    Err(error) if error.is::<Cancelled>() => CopyState::Cancelled,
                    Err(error) => {
                        CopyState::Failed(okilum_core::vault::display_error(&format!("{error:#}")))
                    }
                };
                cx.notify();
            })
        })
        .detach();
        cx.spawn(async move |this, cx| loop {
            cx.background_executor()
                .timer(Duration::from_millis(150))
                .await;
            if this
                .update(cx, |this, cx| {
                    let running = matches!(this.copy, CopyState::Running(_));
                    if running {
                        cx.notify();
                    }
                    running
                })
                .ok()
                != Some(true)
            {
                break;
            }
        })
        .detach();
        cx.notify();
    }

    fn cancel(&self, cx: &mut Context<Self>) -> bool {
        if let CopyState::Running(progress) = &self.copy {
            progress.cancel();
            cx.notify();
            return false;
        }
        !matches!(self.copy, CopyState::Opening)
    }

    fn open_verified(&mut self, setup_sync: bool, window: &mut Window, cx: &mut Context<Self>) {
        let CopyState::Complete(copy, _) = &self.copy else {
            return;
        };
        let copy = copy.clone();
        self.copy = CopyState::Opening;
        cx.notify();
        let checked = copy.clone();
        let worker = cx.background_spawn(async move { verify(&checked) });
        let panel = cx.entity().downgrade();
        window
            .spawn(cx, async move |cx| {
                let verified = worker.await;
                let _ = cx.update(|window, cx| {
                    let Some(panel) = panel.upgrade() else {
                        return;
                    };
                    let open_copy = panel.read(cx).open_copy.clone();
                    match verified.and_then(|path| open_copy(path, setup_sync, cx)) {
                        Ok(()) => window.close_dialog(cx),
                        Err(error) => panel.update(cx, |panel, cx| {
                            panel.copy = CopyState::Complete(
                                copy,
                                Some(okilum_core::vault::display_error(&format!("{error:#}"))),
                            );
                            cx.notify();
                        }),
                    }
                });
            })
            .detach();
    }

    fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.preview = None;
        self.copy = CopyState::Review;
        self.recheck(cx);
        self.input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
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
        let (status, primary, secondary) = match &self.copy {
            CopyState::Review => (
                "Nothing has been copied yet.".into(),
                "Create copy",
                Some("Back"),
            ),
            CopyState::Running(progress) => {
                let (files, bytes) = progress.copied();
                if progress.is_publishing() {
                    ("Finishing the copy…".into(), "Finishing…", None)
                } else if progress.is_cancelling() {
                    (
                        "Cancelling… Waiting for the current file operation.".into(),
                        "Cancelling…",
                        None,
                    )
                } else {
                    (
                        format!("Copying… {files} files, {bytes} bytes copied"),
                        "Cancel copy",
                        None,
                    )
                }
            }
            CopyState::Cancelled => (
                "Copy cancelled. You can retry in this folder.".into(),
                "Retry copy",
                Some("Back"),
            ),
            CopyState::Failed(reason) => (reason.clone(), "Retry copy", Some("Back")),
            CopyState::Complete(_, error) => (
                error
                    .clone()
                    .unwrap_or_else(|| "Local copy is ready.".into()),
                "Open local copy",
                None,
            ),
            CopyState::Opening => ("Checking the local copy…".into(), "Opening…", None),
        };
        let busy = matches!(self.copy, CopyState::Opening)
            || matches!(&self.copy, CopyState::Running(p) if p.is_cancelling() || p.is_publishing());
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
                div()
                    .text_color(
                        if matches!(
                            self.copy,
                            CopyState::Failed(_) | CopyState::Complete(_, Some(_))
                        ) {
                            palette.danger
                        } else {
                            palette.text_muted
                        },
                    )
                    .child(status),
            )
            .child(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .when_some(secondary, |row, label| {
                        row.child(
                            Button::new("local-copy-back")
                                .ghost()
                                .label(label)
                                .on_click(cx.listener(|this, _, window, cx| this.back(window, cx))),
                        )
                    })
                    .when(matches!(self.copy, CopyState::Complete(..)), |row| {
                        row.child(
                            Button::new("local-copy-open-and-sync")
                                .ghost()
                                .label("Open and set up Sync")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_verified(true, window, cx)
                                })),
                        )
                    })
                    .child(
                        Button::new("local-copy-action")
                            .primary()
                            .label(primary)
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, window, cx| match this.copy {
                                CopyState::Running(_) => {
                                    this.cancel(cx);
                                }
                                CopyState::Complete(..) => this.open_verified(false, window, cx),
                                _ => this.start_copy(cx),
                            })),
                    ),
            )
    }
}

impl Drop for LocalCopy {
    fn drop(&mut self) {
        if let CopyState::Running(progress) = &self.copy {
            progress.cancel();
        }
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

/// «Choose folder…» in the network vault Sync offer.
pub fn offer_button(source: PathBuf, home: Option<PathBuf>, open_copy: OpenCopy) -> Button {
    Button::new("network-sync-local-folder")
        .small()
        .ghost()
        .label("Choose folder\u{2026}")
        .on_click(move |_, window, cx| {
            open(source.clone(), home.clone(), open_copy.clone(), window, cx)
        })
}

/// Open the destination step for the network vault at `source`; `home` is
/// the person's home folder, for the suggestion and `~`.
fn open(
    source: PathBuf,
    home: Option<PathBuf>,
    open_copy: OpenCopy,
    window: &mut Window,
    cx: &mut App,
) {
    let panel = cx.new(|cx| LocalCopy::new(source, home, open_copy, window, cx));
    let input = panel.read(cx).input.clone();
    window.open_dialog(cx, move |dialog, _, cx| {
        let active = matches!(
            panel.read(cx).copy,
            CopyState::Running(_) | CopyState::Opening
        );
        let confirm = panel.clone();
        let cancel = panel.clone();
        dialog
            .title("Local copy of this vault")
            .width(px(520.))
            .overlay_closable(false)
            .close_button(!active)
            .on_cancel(move |_, _, cx| cancel.update(cx, |this, cx| this.cancel(cx)))
            // Enter in the input means Review. Copying has its own consent button.
            .on_ok(move |_, window, cx| {
                confirm.update(cx, |this, cx| {
                    this.review(window, cx);
                    false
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
