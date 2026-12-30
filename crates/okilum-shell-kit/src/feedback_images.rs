//! Multi-image preview strip and composed upload preview for Feedback (#3801).
use crate::prelude::*;
use okilum_shell_feedback::{
    image::Frame,
    images::{compose_upload, decode_saved_png, AttachedImage, ComposedUpload, MAX_IMAGES},
    model::{self, draft},
};

pub type OnRemoveImage = Rc<dyn Fn(usize, &mut Window, &mut App)>;
pub type OnRemoveVideo = Rc<dyn Fn(&mut Window, &mut App)>;

#[derive(Clone)]
pub struct FeedbackImageItem {
    pub attached: AttachedImage,
    pub preview: Arc<RenderImage>,
}

impl FeedbackImageItem {
    pub fn new(attached: AttachedImage) -> Self {
        let preview = Arc::new(RenderImage::new(vec![Frame::new(
            attached.thumb_bgra.clone(),
        )]));
        Self { attached, preview }
    }
}

#[derive(Clone, Default)]
pub struct FeedbackImageStrip {
    items: Vec<FeedbackImageItem>,
    composed: Option<(Arc<Vec<u8>>, Arc<RenderImage>)>,
}

impl FeedbackImageStrip {
    pub fn from_parts(attached: Vec<AttachedImage>, composed: Option<ComposedUpload>) -> Self {
        let items = attached.into_iter().map(FeedbackImageItem::new).collect();
        let composed = composed.map(|c| {
            let preview = Arc::new(RenderImage::new(vec![Frame::new(c.preview_bgra)]));
            (c.png, preview)
        });
        Self { items, composed }
    }

    pub fn restore_from_draft(
        store: &draft::Store,
        saved: &draft::Saved,
        max_bytes: usize,
    ) -> std::result::Result<Self, draft::ImageLoadError> {
        let raw = draft::load_images(store, saved)?;
        if raw.is_empty() {
            return Ok(Self::default());
        }
        let mut attached = Vec::with_capacity(raw.len());
        for (idx, bytes) in raw.into_iter().enumerate() {
            let item = decode_saved_png(bytes).map_err(|error| draft::ImageLoadError {
                filename: saved
                    .contents
                    .images
                    .get(idx)
                    .cloned()
                    .or_else(|| saved.screenshot.clone())
                    .unwrap_or_default(),
                message: error.to_string(),
            })?;
            attached.push(item);
        }
        let composed =
            compose_upload(&attached, max_bytes).map_err(|error| draft::ImageLoadError {
                filename: saved.screenshot.clone().unwrap_or_default(),
                message: error.to_string(),
            })?;
        Ok(Self::from_parts(attached, composed))
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn remaining(&self) -> usize {
        MAX_IMAGES.saturating_sub(self.items.len())
    }

    pub fn attached_snapshot(&self) -> Vec<AttachedImage> {
        self.items
            .iter()
            .map(|item| item.attached.clone())
            .collect()
    }

    pub fn png_slices(&self) -> Vec<&[u8]> {
        self.items
            .iter()
            .map(|item| item.attached.png.as_slice())
            .collect()
    }

    pub fn upload_png(&self) -> Option<Arc<Vec<u8>>> {
        self.composed.as_ref().map(|(png, _)| png.clone())
    }

    pub fn upload_bytes_len(&self) -> Option<u64> {
        self.composed.as_ref().map(|(png, _)| png.len() as u64)
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.composed = None;
    }

    pub fn render(&self, busy: bool, on_remove: OnRemoveImage, cx: &App) -> Option<AnyElement> {
        if self.items.is_empty() {
            return None;
        }
        let p = brand::palette(cx);
        let count = self.items.len();
        let header = if count == 1 {
            format!("Attached images (1/{MAX_IMAGES}) — public")
        } else {
            format!(
                "Attached images ({count}/{MAX_IMAGES}) — all become public; uploaded as one labelled image"
            )
        };
        let cards = self.items.iter().enumerate().map(|(index, item)| {
            let remove = on_remove.clone();
            v_flex()
                .debug_selector(move || format!("feedback-preview-{index}"))
                .w(px(142.))
                .gap_1()
                .p_1()
                .rounded_md()
                .border_1()
                .border_color(p.border)
                .bg(Hsla {
                    a: 1.,
                    ..p.surface_raised
                })
                .child(
                    img(item.preview.clone())
                        .w(px(132.))
                        .h(px(76.))
                        .object_fit(ObjectFit::Contain),
                )
                .child(
                    h_flex().w_full().justify_between().items_center().child(
                        Button::new(("feedback-remove-image", index))
                            .debug_selector(move || format!("feedback-remove-image-{index}"))
                            .xsmall()
                            .ghost()
                            .disabled(busy)
                            .label(format!("Remove #{}", index + 1))
                            .on_click(move |_, window, cx| remove(index, window, cx)),
                    ),
                )
        });
        let mut container = v_flex()
            .debug_selector(|| "feedback-preview".into())
            .w_full()
            .gap_2()
            .child(div().text_sm().text_color(p.text_muted).child(header))
            .child(h_flex().flex_wrap().gap_2().children(cards));

        if count > 1 {
            if let Some((_, composite_preview)) = &self.composed {
                container = container
                    .child(
                        div()
                            .text_xs()
                            .text_color(p.text_muted)
                            .child("Upload preview (sent as one public image):"),
                    )
                    .child(
                        div()
                            .debug_selector(|| "feedback-composite-preview".into())
                            .w_full()
                            .p_1()
                            .rounded_md()
                            .border_1()
                            .border_color(p.border)
                            .child(
                                img(composite_preview.clone())
                                    .w_full()
                                    .max_h(px(160.))
                                    .object_fit(ObjectFit::Contain),
                            ),
                    );
            }
        }

        Some(container.into_any_element())
    }
}

pub fn render_sent_receipt(receipt: &model::Receipt, body: Stateful<Div>) -> AnyElement {
    let url = receipt.issue_url.clone();
    let delivery_host = receipt
        .delivery_endpoint
        .as_deref()
        .and_then(|endpoint| url::Url::parse(endpoint).ok())
        .and_then(|endpoint| endpoint.host_str().map(str::to_owned));
    v_flex()
        .size_full()
        .child(
            body.child("Thank you — feedback sent.")
                .when_some(delivery_host, |body, host| {
                    body.child(div().text_sm().child(format!("Sent via {host}")))
                })
                .child(
                    h_flex().child(
                        div()
                            .id("feedback-issue")
                            .debug_selector(|| "feedback-issue".into())
                            .cursor_pointer()
                            .hover(|row| row.underline())
                            .child(format!("Open issue #{} ↗", receipt.issue_number))
                            .on_click(move |_, _, cx| cx.open_url(&url)),
                    ),
                ),
        )
        .into_any_element()
}

pub fn render_video_card(
    video: &model::Video,
    busy: bool,
    on_remove: OnRemoveVideo,
    cx: &App,
) -> AnyElement {
    let p = brand::palette(cx);
    h_flex()
        .debug_selector(|| "feedback-video".into())
        .w_full()
        .flex_none()
        .gap_3()
        .items_center()
        .p_2()
        .rounded_md()
        .border_1()
        .border_color(p.border)
        .bg(Hsla {
            a: 1.,
            ..p.surface_raised
        })
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(
                    div()
                        .text_sm()
                        .truncate()
                        .child(format!("Video attached: {}", video.name)),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(p.text_muted)
                        .child(video.size_label()),
                ),
        )
        .child(
            Button::new("feedback-remove-video")
                .debug_selector(|| "feedback-remove-video".into())
                .small()
                .ghost()
                .disabled(busy)
                .label("Remove video")
                .on_click(move |_, window, cx| on_remove(window, cx)),
        )
        .into_any_element()
}
