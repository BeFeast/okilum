//! Open-flow prompt windows and pickers extracted from `reader_open.rs`
//! (epic #3241): the vault-destination prompt layout, link and Logs-offer
//! confirmations, the open-failure window and the file/folder picker checks.
//! The Reader keeps the decisions; these views call back into it.
use anyhow::{bail, Context as _, Result};
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex, v_flex, ActiveTheme as _, Disableable as _, Sizable, TitleBar,
};
use std::path::{Path, PathBuf};

use crate::vault_name;

/// Opens the file (`false`) or folder (`true`) picker.
pub type Pick = fn(bool, &mut App);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ControlsPresentation {
    Entry,
    Toolbar,
}

pub fn controls(presentation: ControlsPresentation, pick: Pick) -> impl IntoElement {
    h_flex()
        .gap_2()
        .child(
            Button::new("open-reader-file")
                .debug_selector(|| "reader-open-file".into())
                .label("Open file…")
                .when(presentation == ControlsPresentation::Toolbar, |button| {
                    button.small()
                })
                .when(presentation == ControlsPresentation::Entry, |button| {
                    button.primary()
                })
                .on_click(move |_, _, cx| pick(false, cx)),
        )
        .child(
            Button::new("open-reader-folder")
                .debug_selector(|| "reader-open-folder".into())
                .label("Open folder…")
                .when(presentation == ControlsPresentation::Toolbar, |button| {
                    button.small()
                })
                .when(presentation == ControlsPresentation::Entry, |button| {
                    button.primary()
                })
                .on_click(move |_, _, cx| pick(true, cx)),
        )
}

/// The picker's confirm button. A vault opens editable, so the folder button
/// promises nothing more (#1122, #1116); the same text on every OS.
pub fn picker_prompt(folder: bool) -> &'static str {
    if folder {
        "Open folder"
    } else {
        "Open Markdown, CSV, TSV, text or log file"
    }
}

/// The folder for a new vault: created, or an empty folder that is already
/// there (the save dialog lets you pick one). Anything else is refused rather
/// than opened, so «New Vault» never turns out to be an existing vault.
pub fn create_vault_folder(path: &Path) -> Result<()> {
    match std::fs::create_dir(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let empty = std::fs::read_dir(path)
                .ok()
                .is_some_and(|mut entries| entries.next().is_none());
            if empty {
                Ok(())
            } else {
                bail!(
                    "“{}” already exists. Choose another name, or use Open folder… for an existing vault.",
                    path.file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_else(|| path.display().to_string())
                )
            }
        }
        Err(error) => Err(error).context("The new vault folder couldn’t be created"),
    }
}

pub fn picker_path(result: Result<Option<Vec<PathBuf>>>, folder: bool) -> Result<Option<PathBuf>> {
    let Some(paths) = result? else {
        return Ok(None);
    };
    if paths.len() != 1 {
        bail!("Select exactly one file or folder");
    }
    let path = paths.into_iter().next().unwrap();
    let metadata =
        std::fs::metadata(&path).context("The selected path is missing or inaccessible")?;
    if (folder && !metadata.is_dir()) || (!folder && !metadata.is_file()) {
        bail!(
            "Select {}",
            if folder {
                "a directory"
            } else {
                "a Markdown, CSV, TSV, text or log file"
            }
        );
    }
    Ok(Some(path))
}

/// The prompt's opening width: the checkbox and the three buttons on one
/// row with room to spare; its height follows its content (#3144).
pub const DESTINATION_WIDTH: Pixels = px(620.);
/// Narrower windows move the buttons under the checkbox; this keeps the
/// three buttons (one non-shrinking group) and the padding inside.
pub const DESTINATION_MIN_WIDTH: Pixels = px(440.);
/// A first guess at the content height; the first frame corrects it.
pub const DESTINATION_HEIGHT: Pixels = px(160.);
/// Matches the prompt's `p_4` padding below the button row.
pub const DESTINATION_PADDING: Pixels = px(16.);

/// gpui-kit's client-side frame border (`window_border::BORDER_SIZE`).
pub const FRAME_BORDER: Pixels = px(1.);

/// The viewport height that ends one padding below the last control inside
/// the visible frame. With client-side decorations (Linux CSD) the viewport
/// also holds gpui-kit's bottom shadow (`shadow`, from `window_paddings`)
/// and the frame's 1 px border, both absent on a tiled bottom edge; the
/// frame clips anything below them (#3144).
pub fn fitted_height(
    content_bottom: Pixels,
    shadow: Pixels,
    decorations: gpui::Decorations,
) -> Pixels {
    let frame = match decorations {
        gpui::Decorations::Client { tiling } if !tiling.bottom => shadow + FRAME_BORDER,
        _ => px(0.),
    };
    (content_bottom + DESTINATION_PADDING + frame).ceil()
}

/// Buttons of the vault-destination prompt, left to right.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Destination {
    Current,
    New,
    Cancel,
}

/// Windows puts Cancel after the commit buttons; macOS and GNOME put it
/// before them (#3144).
pub fn destination_order(cancel_last: bool) -> [Destination; 3] {
    use Destination::*;
    if cancel_last {
        [Current, New, Cancel]
    } else {
        [Cancel, Current, New]
    }
}

/// The «Open another vault» prompt body. `answer` receives `true` for
/// «In this window»; `set_remember` stores the checkbox.
pub fn vault_destination<V: 'static>(
    focus: &FocusHandle,
    vault: Option<&Path>,
    source_is_open: bool,
    remember: bool,
    answer: fn(&mut V, bool, &mut Window, &mut Context<V>),
    set_remember: fn(&mut V, bool),
    cx: &mut Context<V>,
) -> impl IntoElement {
    let buttons = destination_order(cfg!(windows)).map(|choice| match choice {
        Destination::Cancel => Button::new("vault-destination-cancel")
            .debug_selector(|| "vault-destination-cancel".into())
            .label("Cancel")
            .on_click(|_, window, _| window.remove_window()),
        Destination::Current => Button::new("vault-destination-current")
            .debug_selector(|| "vault-destination-current".into())
            .label("In this window")
            .disabled(!source_is_open)
            .on_click(cx.listener(move |this, _, window, cx| answer(this, true, window, cx))),
        Destination::New => Button::new("vault-destination-new")
            .debug_selector(|| "vault-destination-new".into())
            .label("In a new window")
            .on_click(cx.listener(move |this, _, window, cx| answer(this, false, window, cx))),
    });
    v_flex()
        .p(DESTINATION_PADDING)
        .gap_3()
        .track_focus(focus)
        .on_key_down(cx.listener(|_, event: &KeyDownEvent, window, _| {
            if event.keystroke.key == "escape" {
                window.remove_window();
            }
        }))
        // The window is as tall as its controls (#3144): a closed source
        // window adds a line, a long vault name may wrap.
        .on_children_prepainted(move |children, window, _| {
            let Some(bottom) = children.iter().map(|child| child.bottom()).max() else {
                return;
            };
            let height = fitted_height(
                bottom,
                gpui_component::window_paddings(window).bottom,
                window.window_decorations(),
            );
            let viewport = window.viewport_size();
            if window.is_maximized()
                || window.is_fullscreen()
                || (height - viewport.height).abs() < px(1.)
            {
                return;
            }
            // Asynchronous on Windows; the next frame sees the new size.
            window.resize(size(viewport.width, height));
        })
        .child(TitleBar::new().child("Open another vault"))
        .when(!source_is_open, |view| {
            view.child(
                "The original window was closed. Open this vault in a new window, or cancel.",
            )
        })
        .child(
            div()
                .debug_selector(|| "vault-destination-question".into())
                .child(format!(
                    "Where should {} open?",
                    vault
                        .map(|root| vault_name::shown(root, cx))
                        .unwrap_or_default()
                )),
        )
        .child(
            // The checkbox shares the button row, on the left as in
            // Windows' «Don't ask again» prompts (#3144). A narrow window
            // wraps the buttons, still right-aligned, under it.
            h_flex()
                .flex_wrap()
                .gap_2()
                .items_center()
                .child(
                    div()
                        .debug_selector(|| "vault-destination-remember".into())
                        .child(
                            gpui_component::checkbox::Checkbox::new("remember-vault-destination")
                                .label("Remember my choice")
                                .checked(remember)
                                .on_click(cx.listener(move |this, value: &bool, _, cx| {
                                    set_remember(this, *value);
                                    cx.notify();
                                })),
                        ),
                )
                .child(
                    h_flex()
                        .flex_grow(1.)
                        .justify_end()
                        .gap_2()
                        .children(buttons),
                ),
        )
}

/// The chooser for a link whose vault name several known vaults share.
pub struct LinkVaultChoice<T> {
    pub vault: String,
    /// Each known vault with this name; `None` when the note is not there.
    pub choices: Vec<(PathBuf, Option<T>)>,
    /// Opens the chosen vault with its link target.
    pub open: fn(&Path, T, &mut Window, &mut App),
    pub cancel: fn(&mut Window, &mut App),
}
impl<T: Clone + 'static> Render for LinkVaultChoice<T> {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let (open, cancel) = (self.open, self.cancel);
        let rows = self.choices.iter().enumerate().map(|(ix, (root, opts))| {
            let button = Button::new(("link-vault-choice", ix)).label("Open");
            let button = match opts.clone() {
                Some(opts) => {
                    let root = root.clone();
                    button
                        .primary()
                        .on_click(move |_, window, cx| open(&root, opts.clone(), window, cx))
                }
                None => button.disabled(true),
            };
            h_flex()
                .gap_3()
                .justify_between()
                .child(
                    v_flex()
                        .min_w_0()
                        .when_some(vault_name::stored(root, cx), |row, name| {
                            row.child(div().font_weight(FontWeight::MEDIUM).child(name))
                        })
                        .child(okilum_core::vault::display_path(root))
                        .when(opts.is_none(), |row| {
                            row.child(
                                div()
                                    .text_sm()
                                    .text_color(muted)
                                    .child("The note is not in this vault."),
                            )
                        }),
                )
                .child(button)
        });
        v_flex()
            .p_4()
            .gap_3()
            .child(TitleBar::new().child("Open link"))
            .child(format!(
                "Several vaults are named \u{201c}{}\u{201d}. Choose the one this link is for.",
                self.vault
            ))
            .children(rows)
            .child(
                h_flex().justify_end().child(
                    Button::new("link-vault-choice-cancel")
                        .label("Cancel")
                        .on_click(move |_, window, cx| cancel(window, cx)),
                ),
            )
    }
}

pub struct LinkConfirm {
    pub root: PathBuf,
    pub name: String,
    /// A file outside every vault (#1414): its folder is asked about, not a vault.
    pub single_file: bool,
    pub focus: FocusHandle,
    /// The user's answer for `root`: `true` opens it.
    pub answer: fn(&Path, bool, &mut Window, &mut App),
}
impl Render for LinkConfirm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (open_root, cancel_root) = (self.root.clone(), self.root.clone());
        let answer = self.answer;
        v_flex()
            .track_focus(&self.focus)
            // Enter is the primary button (Open), Esc is Cancel (#1271).
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let open = match event.keystroke.key.as_str() {
                    "enter" => true,
                    "escape" => false,
                    _ => return,
                };
                cx.stop_propagation();
                (this.answer)(&this.root, open, window, cx);
            }))
            .p_4()
            .gap_3()
            .child(TitleBar::new().child("Open link"))
            .child(if self.single_file {
                format!(
                    "A link asks to open a file in folder \u{201c}{}\u{201d}.",
                    self.name
                )
            } else {
                format!("A link asks to open vault \u{201c}{}\u{201d}.", self.name)
            })
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    // Without Windows' `\\?\` prefix (#1270).
                    .child(okilum_core::vault::display_path(&self.root)),
            )
            .child(if self.single_file {
                "The file opens on its own; the folder does not become a vault. Okilum asks once per folder."
            } else {
                "Okilum asks once per vault."
            })
            .child(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(Button::new("link-vault-cancel").label("Cancel").on_click(
                        move |_, window, cx| answer(&cancel_root, false, window, cx),
                    ))
                    .child(
                        Button::new("link-vault-open")
                            .primary()
                            .label("Open")
                            .on_click(move |_, window, cx| answer(&open_root, true, window, cx)),
                    ),
            )
    }
}

pub struct LogsLinkOfferView {
    pub focus: FocusHandle,
    /// `true` turns Logs on and opens the pending link.
    pub answer: fn(bool, &mut Window, &mut App),
}
impl Render for LogsLinkOfferView {
    fn render(&mut self, _: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let answer = self.answer;
        v_flex()
            .id("logs-link-offer-window")
            .debug_selector(|| "logs-link-offer-window".into())
            .track_focus(&self.focus)
            .on_key_down(move |event: &KeyDownEvent, window, cx| {
                let enable = match event.keystroke.key.as_str() {
                    "enter" => true,
                    "escape" => false,
                    _ => return,
                };
                cx.stop_propagation();
                answer(enable, window, cx);
            })
            .p_4()
            .gap_3()
            .child(TitleBar::new().child("Logs is off"))
            .child("Logs is off. Turn on Logs to open this link.")
            .child(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(
                        Button::new("logs-link-offer-window-dismiss")
                            .debug_selector(|| "logs-link-offer-window-dismiss".into())
                            .ghost()
                            .label("Not now")
                            .on_click(move |_, window, cx| answer(false, window, cx)),
                    )
                    .child(
                        Button::new("logs-link-offer-window-enable")
                            .debug_selector(|| "logs-link-offer-window-enable".into())
                            .primary()
                            .label("Turn on Logs")
                            .on_click(move |_, window, cx| answer(true, window, cx)),
                    ),
            )
    }
}

/// The open-failure window: the message and the open controls again.
pub struct OpenError(pub String, pub Pick);
impl Render for OpenError {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .p_4()
            .gap_3()
            .child(TitleBar::new().child("Cannot open document"))
            .child(self.0.clone())
            .child(controls(ControlsPresentation::Entry, self.1))
    }
}

/// What a dashboard link does when no published vault window can take it.
#[derive(Debug, PartialEq, Eq)]
pub enum ColdDashboard {
    /// Startup is still choosing the vault; its window takes the link.
    AwaitStartup,
    /// A vault window is loading; it takes the link once it restores.
    AwaitWindow,
    /// The start screen is up: bring it forward, nothing waits.
    ShowStart,
    /// Only other windows (a single file, logs, an error) are up: say so.
    Refuse,
    /// Nothing is running: start like a plain launch (the last vault).
    Launch,
}

impl ColdDashboard {
    /// Whether a vault window will take the link later.
    pub fn waits(&self) -> bool {
        matches!(self, Self::AwaitStartup | Self::AwaitWindow | Self::Launch)
    }
}

pub fn cold_dashboard(
    launching: bool,
    vault_opening: bool,
    start_window: bool,
    windows: usize,
) -> ColdDashboard {
    if launching {
        ColdDashboard::AwaitStartup
    } else if vault_opening {
        ColdDashboard::AwaitWindow
    } else if start_window {
        ColdDashboard::ShowStart
    } else if windows > 0 {
        ColdDashboard::Refuse
    } else {
        ColdDashboard::Launch
    }
}
