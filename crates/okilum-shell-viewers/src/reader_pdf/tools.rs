//! Explicit PDF reader commands. Only the background job handles PDF bytes.
use super::*;
use crate::reader_toast;
use gpui_component::{
    dialog::{Dialog, DialogFooter},
    menu::{PopupMenu, PopupMenuItem},
};
use pdf_engine::{
    pages::{self, Rotation},
    reader_output,
    security::UnlockError,
    ExtractError,
};

#[derive(Clone, Copy)]
enum PageEdit {
    Extract,
    Rotate(Rotation),
}

impl PageEdit {
    fn title(self) -> &'static str {
        match self {
            Self::Extract => "Extract pages",
            Self::Rotate(Rotation::Clockwise90) => "Rotate pages clockwise",
            Self::Rotate(_) => "Rotate pages counterclockwise",
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct ImagePoint {
    pub page: usize,
    pub x: f32,
    pub y: f32,
}

impl PdfViewer {
    pub fn with_write_root(mut self, root: PathBuf) -> Self {
        self.write_root = Some(root);
        self
    }

    pub(super) fn build_tools_menu(
        viewer: WeakEntity<Self>,
        mut menu: PopupMenu,
        image: Option<ImagePoint>,
        cx: &App,
    ) -> PopupMenu {
        let Some(entity) = viewer.upgrade() else {
            return menu;
        };
        let pdf = entity.read(cx);
        if let Some(point) = image {
            let viewer = viewer.clone();
            menu = menu.item(
                PopupMenuItem::new("Copy image")
                    .disabled(pdf.tool_running || !pdf.copy_allowed())
                    .on_click(move |_, window, cx| {
                        let _ = viewer.update(cx, |pdf, cx| pdf.copy_image(point, window, cx));
                    }),
            );
        }
        if pdf.write_root.is_some() {
            let available = pdf.is_ready() && !pdf.tool_running && !pdf.save_password_prompt;
            let target = viewer.clone();
            menu = menu.item(
                PopupMenuItem::new("Extract images")
                    .disabled(!available || !pdf.copy_allowed())
                    .on_click(move |_, window, cx| {
                        let _ = target.update(cx, |pdf, cx| pdf.extract_images(window, cx));
                    }),
            );
            if pdf.encryption.is_some() {
                let target = viewer.clone();
                menu = menu.item(
                    PopupMenuItem::new("Save unlocked copy…")
                        .disabled(!available)
                        .on_click(move |_, window, cx| {
                            let _ =
                                target.update(cx, |pdf, cx| pdf.offer_save_unlocked(window, cx));
                        }),
                );
            }
            for edit in [
                PageEdit::Rotate(Rotation::Clockwise90),
                PageEdit::Rotate(Rotation::CounterClockwise90),
                PageEdit::Extract,
            ] {
                let target = viewer.clone();
                menu = menu.item(
                    PopupMenuItem::new(format!("{}…", edit.title()))
                        .disabled(!available || pdf.encryption.is_some())
                        .on_click(move |_, window, cx| {
                            let _ =
                                target.update(cx, |pdf, cx| pdf.page_edit_dialog(edit, window, cx));
                        }),
                );
            }
        }
        if let Some(program) = pdf_tool_executable() {
            let source = pdf.path.clone();
            menu = menu.item(PopupMenuItem::new("Open in Okilum PDF").on_click(
                move |_, window, cx| {
                    if let Err(error) = std::process::Command::new(&program).arg(&source).spawn() {
                        reader_toast::error(
                            format!("Could not open Okilum PDF: {error}"),
                            window,
                            cx,
                        );
                    }
                },
            ));
        }
        menu
    }

    pub(super) fn tools_action(
        viewer: &Entity<Self>,
        cx: &App,
    ) -> Option<reader_viewer_chrome::ViewerAction> {
        if viewer.read(cx).write_root.is_none() && pdf_tool_executable().is_none() {
            return None;
        }
        let target = viewer.downgrade();
        let mut action = reader_viewer_chrome::ViewerAction::new(
            "pdf-tools",
            Icon::new(IconName::Ellipsis),
            "PDF tools",
            Rc::new(|_, _| {}),
        );
        action.menu = Some(Rc::new(move |menu, _, cx| {
            Self::build_tools_menu(target.clone(), menu, None, cx)
        }));
        action.caret = true;
        action.minimum_width = 40.;
        action.priority = 40;
        Some(action)
    }

    fn copy_image(&mut self, point: ImagePoint, window: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = self.document.clone().filter(|_| self.is_ready()) else {
            return;
        };
        self.run_tool(window, cx, move || {
            let image = document
                .image_at(point.page, point.x, point.y)
                .map_err(image_error)?
                .ok_or_else(|| anyhow::anyhow!("No image under the pointer"))?;
            pdf_engine::copy_image(&image)?;
            Ok("Image copied".into())
        });
    }

    fn extract_images(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(document), Some(destination)) = (self.document.clone(), self.tool_source())
        else {
            return;
        };
        self.run_tool(window, cx, move || {
            let images = document.extract_images().map_err(image_error)?;
            destination.validate()?;
            reader_output::save_images(&destination.root, &destination.path, &images)
        });
    }

    fn offer_save_unlocked(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tool_source().is_none() || self.encryption.is_none() || self.tool_running {
            return;
        }
        if let Some(password) = self.password.clone() {
            self.save_unlocked(password, window, cx);
        } else {
            self.prompt_save_password(cx);
        }
    }

    fn prompt_save_password(&mut self, cx: &mut Context<Self>) {
        self.password_entry.clear();
        self.save_password_prompt = true;
        self.focus_password = true;
        cx.notify();
    }

    pub(super) fn save_unlocked(
        &mut self,
        password: SecretString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(source) = self.tool_source() else {
            return;
        };
        self.run_tool(window, cx, move || {
            let bytes = source.read()?;
            reader_output::save_unlocked(&source.root, &source.path, &bytes, &password)
        });
    }

    fn page_edit_dialog(&self, edit: PageEdit, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(source), Some(count)) = (self.tool_source(), self.page_count()) else {
            return;
        };
        if self.tool_running || self.encryption.is_some() || window.has_active_dialog(cx) {
            return;
        }
        let default = match edit {
            PageEdit::Extract => (self.pane.list.logical_scroll_top().item_ix + 1).to_string(),
            PageEdit::Rotate(_) => format!("1-{count}"),
        };
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(default)
                .placeholder("1, 3-5")
        });
        let viewer = cx.weak_entity();
        let path = source.path.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            let input = input.clone();
            let target = viewer.clone();
            let path = path.clone();
            let source = source.clone();
            let dialog = dialog
                .title(edit.title())
                .child(
                    v_flex()
                        .gap_2()
                        .child(format!("Pages (1–{count}). Use commas and ranges such as 1, 3-5."))
                        .child(Input::new(&input))
                        .child(format!("Save a new PDF beside {}.", path.file_name().unwrap_or_default().to_string_lossy()))
                        .child("The copy may omit bookmarks, interactive forms, attachments and signatures."),
                );
            confirm_copy(dialog, "Save copy", move |window, cx| {
                    let pages = match parse_pages(input.read(cx).value().as_ref(), count) {
                        Ok(pages) => pages,
                        Err(error) => {
                            reader_toast::error(error.to_string(), window, cx);
                            return false;
                        }
                    };
                    let _ = target.update(cx, |pdf, cx| {
                        if pdf.tool_source().as_ref() != Some(&source) {
                            reader_toast::error("The PDF changed. Choose pages again.", window, cx);
                            return;
                        }
                        let source = source.clone();
                        pdf.run_tool(window, cx, move || {
                            let bytes = source.read()?;
                            let mut control = pages::OpControl::new();
                            let (output, tag) = match edit {
                                PageEdit::Extract => (pages::extract(bytes, &pages, &mut control)?, "extracted"),
                                PageEdit::Rotate(rotation) => (pages::rotate(bytes, &pages, rotation, &mut control)?, "rotated"),
                            };
                            let filename = reader_output::next_to_name(&source.path, tag)?;
                            source.validate()?;
                            reader_output::publish_pages(&source.root, &source.path, &filename, &output)
                        });
                    });
                    true
                })
        });
    }

    fn tool_source(&self) -> Option<ToolSource> {
        if !self.is_ready() {
            return None;
        }
        Some(ToolSource {
            root: self.write_root.clone()?,
            path: self.path.clone(),
            revision: self.revision.clone()?,
        })
    }

    fn run_tool(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        run: impl FnOnce() -> anyhow::Result<String> + Send + 'static,
    ) {
        if self.tool_running {
            return;
        }
        self.tool_running = true;
        let path = self.path.clone();
        let revision = self.revision.clone();
        cx.notify();
        cx.spawn_in(window, async move |viewer, cx| {
            let outcome = cx.background_executor().spawn(async move { run() }).await;
            let _ = viewer.update_in(cx, |viewer, window, cx| {
                viewer.tool_running = false;
                match outcome {
                    Ok(message) => reader_toast::transient(message, window, cx),
                    Err(error) => {
                        if viewer.path == path
                            && viewer.revision == revision
                            && viewer.is_ready()
                            && matches!(
                                error.downcast_ref::<UnlockError>(),
                                Some(
                                    UnlockError::OwnerPasswordRequired
                                        | UnlockError::Open(OpenError::WrongPassword)
                                )
                            )
                        {
                            viewer.prompt_save_password(cx);
                        }
                        reader_toast::error(format!("{error:#}"), window, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

/// Bind the dialog's keyboard confirmation and visible button to the same
/// validation and dispatch. Only a successful submission closes the dialog.
pub fn confirm_copy(
    dialog: Dialog,
    label: &'static str,
    submit: impl Fn(&mut Window, &mut App) -> bool + 'static,
) -> Dialog {
    let submit = Rc::new(submit);
    let click_submit = submit.clone();
    dialog
        .on_ok(move |_, window, cx| submit(window, cx))
        .footer(
            DialogFooter::new()
                .child(
                    Button::new("cancel-pdf-copy")
                        .label("Cancel")
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                )
                .child(
                    Button::new("save-pdf-copy")
                        .primary()
                        .label(label)
                        .on_click(move |_, window, cx| {
                            if click_submit(window, cx) {
                                window.close_dialog(cx);
                            }
                        }),
                ),
        )
}

#[derive(Clone, PartialEq)]
struct ToolSource {
    root: PathBuf,
    path: PathBuf,
    revision: Revision,
}

impl ToolSource {
    fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            Revision::read(&self.path).ok().as_ref() == Some(&self.revision),
            "The PDF changed. Reopen it and try again."
        );
        Ok(())
    }

    fn read(&self) -> anyhow::Result<Vec<u8>> {
        self.validate()?;
        let bytes = reader_output::read_source(&self.path)?;
        self.validate()?;
        Ok(bytes)
    }
}

fn image_error(error: ExtractError) -> anyhow::Error {
    anyhow::anyhow!(match error {
        ExtractError::CopyNotAllowed => "This PDF restricts copying",
        ExtractError::Engine => "The PDF engine is unavailable",
        ExtractError::Cancelled => "Image extraction was cancelled",
        ExtractError::Image(_) => "Could not decode the image under the pointer",
    })
}

fn parse_pages(value: &str, count: usize) -> anyhow::Result<Vec<usize>> {
    let mut pages = Vec::new();
    let mut seen = HashSet::new();
    let number = |text: &str| {
        text.trim()
            .parse::<usize>()
            .ok()
            .filter(|p| (1..=count).contains(p))
            .ok_or_else(|| anyhow::anyhow!("Enter page numbers from 1 to {count}"))
    };
    for token in value.split(',') {
        let (first, last) = match token.split_once('-') {
            Some((a, b)) => (number(a)?, number(b)?),
            None => {
                let page = number(token)?;
                (page, page)
            }
        };
        anyhow::ensure!(first <= last, "Use an ascending page range");
        for page in first..=last {
            anyhow::ensure!(seen.insert(page), "Page {page} appears more than once");
            pages.push(page - 1);
        }
    }
    Ok(pages)
}

fn pdf_tool_executable() -> Option<PathBuf> {
    let binary = format!("okilum-pdf{}", std::env::consts::EXE_SUFFIX);
    let sibling = std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join(&binary)));
    let path = std::env::var_os("PATH").unwrap_or_default();
    let installed = if cfg!(target_os = "macos") {
        let bundle = Path::new("Applications/Okilum PDF.app/Contents/MacOS/okilum-pdf");
        let home = std::env::var_os("HOME").map(PathBuf::from);
        vec![
            Some(Path::new("/").join(bundle)),
            home.map(|home| home.join(bundle)),
        ]
    } else {
        Vec::new()
    };
    sibling
        .into_iter()
        .chain(installed.into_iter().flatten())
        .chain(
            std::env::split_paths(&path)
                .filter(|dir| dir.is_absolute())
                .map(|dir| dir.join(&binary)),
        )
        .find(|file| file.is_file())
}
