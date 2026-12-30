//! Source uses the native editor hover lifecycle and the rendered image's
//! bounded, revision-checked metadata reader. No filesystem work runs on the UI.
use super::*;
use gpui_component::input::{HoverProvider, Rope, RopeExt};

pub(crate) fn provider(reader: WeakEntity<Reader>) -> Rc<dyn HoverProvider> {
    Rc::new(SourceHover(reader))
}
struct SourceHover(WeakEntity<Reader>);

impl HoverProvider for SourceHover {
    fn hover(
        &self,
        text: &Rope,
        offset: usize,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<anyhow::Result<Option<lsp_types::Hover>>> {
        diagnostics(format_args!(
            "source hover offset={offset} bytes={}",
            text.len()
        ));
        if text.len() > okilum_core::source_classifier::MAX_BYTES {
            return Task::ready(Ok(None));
        }
        let Some(reader) = self.0.upgrade() else {
            return Task::ready(Ok(None));
        };
        let state = reader.read(cx);
        // A transliterated term in an agent file (#1593): its Latin form,
        // only while the published check matches this exact text.
        if let Some((range, value)) = state
            .agent_language
            .as_ref()
            .and_then(|controller| controller.published())
            .filter(|published| {
                crate::reader_agent_language::same_text(&published.snapshot.source, text)
            })
            .and_then(|published| crate::reader_agent_language::hover_at(&published.report, offset))
        {
            return Task::ready(Ok(Some(lsp_types::Hover {
                contents: lsp_types::HoverContents::Markup(lsp_types::MarkupContent {
                    kind: lsp_types::MarkupKind::PlainText,
                    value,
                }),
                range: Some(lsp_types::Range::new(
                    text.offset_to_position(range.start),
                    text.offset_to_position(range.end),
                )),
            })));
        }
        let vault = state.vault.clone();
        let note = state.pane.current_rel.clone();
        let generation = state.pane.navigation.preparation_generation;
        let root = state.vault_root.clone();
        let source = text.clone();
        let weak = self.0.clone();
        cx.spawn(async move |cx| {
            // Pointer movement cancels this task before parsing or header I/O.
            cx.background_executor()
                .timer(Duration::from_millis(150))
                .await;
            let snapshot = source.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    let text = snapshot.to_string();
                    let image =
                        okilum_core::render::image_reference::references(&text, &vault, &note)
                            .into_iter()
                            .find(|image| image.range.contains(&offset))?;
                    let range = lsp_types::Range::new(
                        snapshot.offset_to_position(image.range.start),
                        snapshot.offset_to_position(image.range.end),
                    );
                    let Some(url) = image.url else {
                        return Some((
                            range,
                            format!(
                                "{}\n\nFile not found, outside this vault, or ambiguous.",
                                image.target
                            ),
                        ));
                    };
                    let parsed = url::Url::parse(&url).ok()?;
                    let relative = okilum_core::render::image_reference::local_path(&root, &parsed)
                        .and_then(|path| {
                            path.strip_prefix(&root)
                                .ok()
                                .map(okilum_core::vault::note_path)
                        });
                    let Some(relative) = relative else {
                        return Some((range, format!("{url}\n\nRight-click for file actions")));
                    };
                    if vault.cloud_placeholders.contains(&root.join(&relative)) {
                        return Some((
                            range,
                            format!("{relative}\n\nDownload from iCloud before opening."),
                        ));
                    }
                    let details = match metadata::lookup(root, relative.clone(), None).await {
                        metadata::State::Ready(metadata::Facts {
                            bytes,
                            pixels: Some((w, h)),
                        }) => format!("{bytes} bytes · {w} × {h} px"),
                        metadata::State::Ready(metadata::Facts {
                            bytes,
                            pixels: None,
                        }) => format!("{bytes} bytes"),
                        _ => "File not found or unreadable".to_owned(),
                    };
                    Some((
                        range,
                        format!("{relative}\n\n{details}\n\nRight-click for file actions"),
                    ))
                })
                .await;
            let source_range = result.as_ref().map(|(range, _)| {
                source.position_to_offset(&range.start)..source.position_to_offset(&range.end)
            });
            // A tooltip from an edited/replaced note cannot land on new text.
            let current = weak
                .read_with(cx, |reader, cx| {
                    if let Some(input) = reader.source_input() {
                        let input = input.read(cx);
                        diagnostics(format_args!(
                            "source anchor={:?}",
                            source_range
                                .as_ref()
                                .and_then(|range| input.range_to_bounds(range))
                        ));
                    }
                    reader.pane.navigation.preparation_generation == generation
                        && reader.pane.editing.as_ref().is_some_and(|editing| {
                            editing.input().read(cx).source_snapshot().text.rope() == &source
                        })
                })
                .unwrap_or(false);
            diagnostics(format_args!(
                "source hover found={} current={current}",
                result.is_some()
            ));
            if std::env::var_os("OKILUM_EMBED_DIAGNOSTICS").is_some() {
                let weak = weak.clone();
                cx.spawn(async move |cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(300))
                        .await;
                    let _ = weak.read_with(cx, |reader, cx| {
                        diagnostics(format_args!(
                            "source popup retained={}",
                            reader
                                .source_input()
                                .is_some_and(|input| input.read(cx).hover_popover().is_some())
                        ));
                    });
                })
                .detach();
            }
            Ok(result
                .filter(|_| current)
                .map(|(range, value)| lsp_types::Hover {
                    contents: lsp_types::HoverContents::Markup(lsp_types::MarkupContent {
                        kind: lsp_types::MarkupKind::PlainText,
                        value,
                    }),
                    range: Some(range),
                }))
        })
    }
}
