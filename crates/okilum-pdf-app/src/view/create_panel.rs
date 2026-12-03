use super::PdfAppView;
use crate::tools::create::{is_image_path, ImageFit, Paper, QueuedPage};
use gpui::{
    div, prelude::*, px, rgb, AnyElement, Context, Div, ElementId, PathPromptOptions, Stateful,
};

impl PdfAppView {
    fn prompt_create_paths(&mut self, images: bool, cx: &mut Context<Self>) {
        let title = if images {
            "Add JPEG, PNG, or WebP images"
        } else {
            "Choose a PDF output folder"
        };
        let prompt = cx.prompt_for_paths(PathPromptOptions {
            files: images,
            directories: !images,
            multiple: images,
            prompt: Some(title.into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = prompt.await {
                let _ = this.update(cx, |view, cx| {
                    if images {
                        view.create_skipped_images = paths.iter().any(|path| !is_image_path(path));
                        view.create_request.pages.extend(
                            paths
                                .into_iter()
                                .filter(|path| is_image_path(path))
                                .map(QueuedPage::Image),
                        );
                    } else if let Some(folder) = paths.into_iter().next() {
                        view.create_request.output_folder = Some(folder);
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(super) fn render_create_panel(&self, has_pdf: bool, cx: &mut Context<Self>) -> AnyElement {
        let mut add = div().flex().flex_wrap().gap(px(6.)).child(
            button("create-add-images", "Add images", false)
                .on_click(cx.listener(|this, _, _, cx| this.prompt_create_paths(true, cx))),
        );
        for (index, paper) in [Paper::A4, Paper::Letter].into_iter().enumerate() {
            add = add.child(
                button(
                    ("create-add-blank", index),
                    format!("Add {} blank", paper.label()),
                    false,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.create_request.pages.push(QueuedPage::Blank(paper));
                    cx.notify();
                })),
            );
        }

        let mut fit_buttons = div().flex().flex_wrap().gap(px(6.));
        for (index, fit) in ImageFit::ALL.into_iter().enumerate() {
            fit_buttons = fit_buttons.child(
                button(
                    ("create-fit", index),
                    fit.label(),
                    self.create_request.fit == fit,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.create_request.fit = fit;
                    cx.notify();
                })),
            );
        }

        let pages = &self.create_request.pages;
        let has_image = pages
            .iter()
            .any(|page| matches!(page, QueuedPage::Image(_)));
        let mut list = div()
            .id("create-page-queue")
            .max_h(px(124.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(4.));
        for (index, page) in pages.iter().enumerate() {
            let label = match page {
                QueuedPage::Image(path) => path
                    .file_name()
                    .unwrap_or(path.as_os_str())
                    .to_string_lossy()
                    .into_owned(),
                QueuedPage::Blank(paper) => format!("Blank {}", paper.label()),
            };
            list =
                list.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(format!("{}. {label}", index + 1)),
                        )
                        .when(index > 0, |row| {
                            row.child(button(("create-up", index), "Up", false).on_click(
                                cx.listener(move |this, _, _, cx| {
                                    this.create_request.pages.swap(index - 1, index);
                                    cx.notify();
                                }),
                            ))
                        })
                        .when(index + 1 < pages.len(), |row| {
                            row.child(button(("create-down", index), "Down", false).on_click(
                                cx.listener(move |this, _, _, cx| {
                                    this.create_request.pages.swap(index, index + 1);
                                    cx.notify();
                                }),
                            ))
                        })
                        .child(button(("create-remove", index), "Remove", false).on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.create_request.pages.remove(index);
                                cx.notify();
                            }),
                        )),
                );
        }

        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .text_xs()
            .child(add)
            .when(self.create_skipped_images, |panel| {
                panel.child(
                    div()
                        .text_color(rgb(0xcf222e))
                        .child("Choose JPEG, PNG, or WebP files."),
                )
            })
            .when(has_image, |panel| {
                panel
                    .child(div().child("Image page fit"))
                    .child(fit_buttons)
            })
            .child(list)
            .when(!has_pdf && !has_image, |panel| {
                let label = self.create_request.output_folder.as_ref().map_or_else(
                    || "Choose output folder".into(),
                    |folder| format!("Output folder: {}", folder.display()),
                );
                panel.child(
                    button("create-folder", label, false).truncate().on_click(
                        cx.listener(|this, _, _, cx| this.prompt_create_paths(false, cx)),
                    ),
                )
            })
            .into_any_element()
    }
}

fn button(
    id: impl Into<ElementId>,
    label: impl Into<gpui::SharedString>,
    selected: bool,
) -> Stateful<Div> {
    div()
        .id(id)
        .px(px(6.))
        .py(px(4.))
        .rounded(px(5.))
        .bg(if selected {
            rgb(0x2563eb)
        } else {
            rgb(0xf0f3f7)
        })
        .text_color(if selected {
            rgb(0xffffff)
        } else {
            rgb(0x1f2328)
        })
        .cursor_pointer()
        .child(label.into())
}
