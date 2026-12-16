//! Batch selection bar, preflight plan validation, and dialog form extracted from `reader_batch.rs` (epic #3241).
use gpui::prelude::FluentBuilder as _;
use gpui::{
    div, px, AnyElement, App, AppContext as _, Context, Entity, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, Window,
};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputState},
    v_flex, Disableable as _, Sizable as _, WindowExt as _,
};
use okilum_shell_kit::brand;
use std::{
    cell::{Cell, RefCell},
    collections::BTreeSet,
    path::{Path, PathBuf},
    rc::Rc,
};

use crate::reader_document::checked_path;

#[derive(Default)]
pub struct State {
    pub running: bool,
    pub pdf_merge_running: bool,
    pub dispatching: bool,
    pub completion: RefCell<Option<async_channel::Sender<Result<(), String>>>>,
    pub cancel: Rc<Cell<bool>>,
}

#[derive(Clone, Copy)]
pub enum Kind {
    Move,
    Rename,
    Trash,
}

#[derive(Clone, Debug)]
pub enum Step {
    Move { from: String, to: String },
    Trash(String),
}

impl Step {
    pub fn source(&self) -> &str {
        match self {
            Self::Move { from, .. } => from,
            Self::Trash(from) => from,
        }
    }
}

pub fn validate_plan(root: &Path, steps: &[Step]) -> anyhow::Result<()> {
    anyhow::ensure!(!steps.is_empty(), "Select at least one item.");
    let mut sources = BTreeSet::new();
    let mut targets = BTreeSet::new();
    for step in steps {
        let source = step.source();
        anyhow::ensure!(
            !source.is_empty()
                && Path::new(source)
                    .components()
                    .all(|c| matches!(c, std::path::Component::Normal(_))),
            "Choose items inside this vault."
        );
        anyhow::ensure!(sources.insert(source.to_owned()), "An item occurs twice.");
        checked_path(root, source)?;
        if let Step::Move { from, to } = step {
            anyhow::ensure!(
                !to.is_empty()
                    && Path::new(to)
                        .components()
                        .all(|c| matches!(c, std::path::Component::Normal(_))),
                "Choose a name inside this vault."
            );
            anyhow::ensure!(
                from != to && !Path::new(to).starts_with(from),
                "Choose a different name or folder."
            );
            anyhow::ensure!(
                targets.insert(to.clone()),
                "Two items have the same destination."
            );
            anyhow::ensure!(
                !root.join(to).try_exists()?,
                "A destination already exists: {to}"
            );
            let parent = Path::new(to).parent().unwrap_or(Path::new(""));
            anyhow::ensure!(
                checked_path(root, &parent.to_string_lossy())?.is_dir(),
                "The destination folder does not exist."
            );
        }
    }
    anyhow::ensure!(
        !sources.iter().any(|source| targets.contains(source)),
        "A destination is another selected item."
    );
    Ok(())
}

pub type OpenBatchDialogFn = Rc<dyn Fn(Kind, &mut Window, &mut App)>;
pub type MergePdfsFn = Rc<dyn Fn(&mut Window, &mut App)>;

#[allow(clippy::too_many_arguments)]
pub fn render_batch_selection_bar(
    count: usize,
    busy: bool,
    running: bool,
    can_merge_pdfs: bool,
    cancel: Rc<Cell<bool>>,
    on_open_dialog: OpenBatchDialogFn,
    on_merge_pdfs: MergePdfsFn,
) -> AnyElement {
    let mut bar = h_flex()
        .px_2()
        .py_1()
        .gap_2()
        .flex_wrap()
        .child(format!("{count} selected"));
    for (id, label, kind) in [
        ("batch-move", "Move…", Kind::Move),
        ("batch-rename", "Rename…", Kind::Rename),
        ("batch-trash", "Trash…", Kind::Trash),
    ] {
        let on_open_dialog = on_open_dialog.clone();
        bar = bar.child(
            Button::new(id)
                .debug_selector(move || id.into())
                .small()
                .ghost()
                .label(label)
                .disabled(busy)
                .on_click(move |_, window, cx| on_open_dialog(kind, window, cx)),
        );
    }
    if can_merge_pdfs {
        bar = bar.child(
            Button::new("batch-merge-pdfs")
                .small()
                .ghost()
                .label("Merge PDFs…")
                .disabled(busy)
                .on_click(move |_, window, cx| on_merge_pdfs(window, cx)),
        );
    }
    if running {
        bar = bar.child(
            Button::new("batch-stop")
                .small()
                .label("Stop after this item")
                .on_click(move |_, _, _| cancel.set(true)),
        );
    }
    bar.into_any_element()
}

pub type BatchApplyFn = Rc<dyn Fn(PathBuf, Vec<Step>, &mut Window, &mut App) -> anyhow::Result<()>>;

pub struct BatchForm {
    on_apply: BatchApplyFn,
    root: PathBuf,
    paths: Vec<String>,
    kind: Kind,
    inputs: Vec<Entity<InputState>>,
    error: Option<String>,
}

impl BatchForm {
    pub fn new(
        on_apply: BatchApplyFn,
        root: PathBuf,
        paths: Vec<String>,
        kind: Kind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let inputs = match kind {
            Kind::Move => vec![cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("Destination folder, or empty for vault root")
            })],
            Kind::Rename => paths
                .iter()
                .map(|path| {
                    cx.new(|cx| {
                        let mut input = InputState::new(window, cx);
                        input.set_value(
                            Path::new(path)
                                .file_name()
                                .unwrap_or_default()
                                .to_string_lossy()
                                .to_string(),
                            window,
                            cx,
                        );
                        input
                    })
                })
                .collect(),
            Kind::Trash => vec![],
        };
        Self {
            on_apply,
            root,
            paths,
            kind,
            inputs,
            error: None,
        }
    }

    fn plan(&self, cx: &App) -> anyhow::Result<Vec<Step>> {
        let mut steps = Vec::new();
        for (index, from) in self.paths.iter().enumerate() {
            let step = match self.kind {
                Kind::Trash => Step::Trash(from.clone()),
                Kind::Move | Kind::Rename => {
                    let meta = std::fs::symlink_metadata(self.root.join(from))?;
                    anyhow::ensure!(
                        meta.is_dir()
                            || Path::new(from)
                                .extension()
                                .is_some_and(|e| e.eq_ignore_ascii_case("md")),
                        "Move and rename currently support notes and folders. Attachments can be moved with their folder or sent to Trash."
                    );
                    let to = match self.kind {
                        Kind::Move => PathBuf::from(self.inputs[0].read(cx).value().trim())
                            .join(Path::new(from).file_name().unwrap_or_default()),
                        Kind::Rename => {
                            let value = self.inputs[index].read(cx).value();
                            let name = value.trim();
                            anyhow::ensure!(
                                !name.is_empty()
                                    && Path::new(name).components().count() == 1
                                    && !name.contains(['/', '\\']),
                                "Enter one filename for each item."
                            );
                            Path::new(from).parent().unwrap_or(Path::new("")).join(name)
                        }
                        Kind::Trash => unreachable!(),
                    };
                    let mut to = to;
                    if !meta.is_dir()
                        && !to.extension().is_some_and(|e| e.eq_ignore_ascii_case("md"))
                    {
                        let name = to.file_name().unwrap_or_default().to_string_lossy();
                        to.set_file_name(format!("{name}.md"));
                    }
                    let to = okilum_core::vault::note_path(&to);
                    if &to == from {
                        continue;
                    }
                    Step::Move {
                        from: from.clone(),
                        to,
                    }
                }
            };
            steps.push(step);
        }
        validate_plan(&self.root, &steps)?;
        Ok(steps)
    }
}

impl Render for BatchForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut form = v_flex().gap_3().child(format!(
            "{} items. Selected folders include their contents once. Operations run in order and stop on the first refusal or cancellation. Existing link previews, recovery and Trash Undo still apply.",
            self.paths.len()
        ));
        if matches!(self.kind, Kind::Move) {
            form = form.child(Input::new(&self.inputs[0]));
        }
        form = form.child(
            v_flex()
                .id("batch-items")
                .max_h(px(320.))
                .overflow_y_scroll()
                .gap_2()
                .children(self.paths.iter().enumerate().map(|(index, path)| {
                    v_flex()
                        .gap_1()
                        .child(path.clone())
                        .when(matches!(self.kind, Kind::Rename), |row| {
                            row.child(Input::new(&self.inputs[index]))
                        })
                })),
        );
        form.when_some(self.error.clone(), |form, error| {
            form.child(div().text_color(brand::palette(cx).danger).child(error))
        })
        .child(
            h_flex()
                .justify_end()
                .gap_2()
                .child(
                    Button::new("batch-cancel")
                        .label("Cancel")
                        .ghost()
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                )
                .child(
                    Button::new("batch-apply")
                        .debug_selector(|| "batch-apply".into())
                        .primary()
                        .label(match self.kind {
                            Kind::Move => "Move items",
                            Kind::Rename => "Rename items",
                            Kind::Trash => "Move items to Trash",
                        })
                        .on_click(cx.listener(|this, _, window, cx| {
                            let result = this.plan(cx).and_then(|steps| {
                                (this.on_apply)(this.root.clone(), steps, window, cx)
                            });
                            match result {
                                Ok(()) => window.close_dialog(cx),
                                Err(error) => {
                                    this.error = Some(format!("{error:#}"));
                                    cx.notify();
                                }
                            }
                        })),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn issue2681_preflight_refuses_collisions_traversal_and_occupied_targets() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::write(root.join("A.md"), b"A\r\n").unwrap();
        std::fs::write(root.join("B.md"), b"B\r\n").unwrap();
        std::fs::create_dir(root.join("Dest")).unwrap();
        let move_to = |from: &str, to: &str| Step::Move {
            from: from.into(),
            to: to.into(),
        };
        assert!(validate_plan(
            root,
            &[move_to("A.md", "Dest/A.md"), move_to("B.md", "Dest/B.md")]
        )
        .is_ok());
        for steps in [
            vec![move_to("A.md", "B.md")],
            vec![move_to("A.md", "Dest/X.md"), move_to("B.md", "Dest/X.md")],
            vec![move_to("A.md", "../outside.md")],
            vec![Step::Trash("".into())],
        ] {
            assert!(validate_plan(root, &steps).is_err());
        }
        assert_eq!(std::fs::read(root.join("A.md")).unwrap(), b"A\r\n");
        assert_eq!(std::fs::read(root.join("B.md")).unwrap(), b"B\r\n");
    }
}
