//! Read-only document decorations shared by Reader, imported documents and
//! Live Preview. Canonical source and its editor projection stay independent.
use super::*;
use okilum_shell_text::reader_document_decorations_ui::{
    expansion, find_link, fragment_style, parse, render_line_shell, DecoratedParagraph,
    LineRenderProps,
};
pub(super) use okilum_shell_text::reader_document_decorations_ui::{
    prepare_imported_documents, render_ignored,
};
use reader_agent_imports::ImportLink;

/// Install once on each document surface. Imported documents override the
/// context with their own canonical path; decorations never inherit the host's
/// relative-link origin. This hook also leaves ordinary Markdown parts intact.
pub(super) fn install(
    view: TextView,
    reader: WeakEntity<Reader>,
    source: Option<PathBuf>,
) -> TextView {
    view.markdown_block_parser(parse).markdown_block_renderer(
        "agent-imports",
        move |node, window, cx| {
            let Some(data) = node.data::<DecoratedParagraph>() else {
                return div().into_any_element();
            };
            let entity = reader.upgrade();
            let links: Vec<_> = data
                .directives
                .iter()
                .map(|directive| {
                    if directive.ignored {
                        return None;
                    }
                    let this = entity.as_ref()?.read(cx);
                    let current = this.agent_document.as_ref()?;
                    let origin = source
                        .clone()
                        .unwrap_or_else(|| current.root.join(&current.path));
                    find_link(
                        &current.root,
                        &current.path,
                        current.imports.links(),
                        current.imports.tree(),
                        &origin,
                        directive,
                    )
                })
                .collect();
            let mut column = v_flex().w_full();
            for (index, link) in links.into_iter().enumerate() {
                column = column.child(node.render_part(
                    &format!("part-{index}"),
                    fragment_style,
                    window,
                    cx,
                ));
                let directive = &data.directives[index];
                if directive.ignored {
                    let label =
                        node.render_part(&format!("directive-{index}"), fragment_style, window, cx);
                    column = column.child(render_ignored(label, &directive.target, cx));
                    continue;
                }
                let link_color = brand::palette(cx).link;
                let label = node.render_part(
                    &format!("directive-{index}"),
                    |s| fragment_style(s).with_foreground(link_color),
                    window,
                    cx,
                );
                if let Some((entity, link)) = entity.as_ref().zip(link) {
                    column = column.child(render_line(
                        entity.read(cx),
                        link,
                        reader.clone(),
                        Some(label),
                        cx,
                    ));
                } else {
                    column = column.child(label);
                }
            }
            column
                .child(node.render_part(
                    &format!("part-{}", data.directives.len()),
                    fragment_style,
                    window,
                    cx,
                ))
                .into_any_element()
        },
    )
}

pub(super) fn render_line(
    this: &Reader,
    link: ImportLink,
    reader: WeakEntity<Reader>,
    label: Option<AnyElement>,
    cx: &App,
) -> AnyElement {
    let Some(current) = &this.agent_document else {
        return div()
            .child(format!("@{}", link.import.target))
            .into_any_element();
    };
    let key = (link.source.clone(), link.import.line.start);
    let expanded = current.expand_all ^ current.expanded_lines.contains(&key);
    let token = current.token.clone();
    let open_token = token.clone();
    let open_reader = reader.clone();
    let open_link = link.clone();
    let toggle_reader = reader.clone();
    let id = format!("{}:{}", link.source.display(), link.import.line.start);
    let destination_error = link
        .destination
        .as_ref()
        .err()
        .map(|error| format!("{error:?}"));
    let target = link.import.target.clone();
    let body_id = id.clone();
    render_line_shell(
        LineRenderProps {
            id,
            target,
            expanded,
            destination_error,
            live_preview: this.live_preview_shown(),
        },
        label,
        Rc::new(move |cx| {
            let _ = toggle_reader.update(cx, |this, cx| {
                this.sync_agent_document(cx);
                let Some(current) = &mut this.agent_document else {
                    return;
                };
                if !Arc::ptr_eq(&token, &current.token) {
                    return;
                }
                if !current.expanded_lines.remove(&key) {
                    current.expanded_lines.insert(key.clone());
                }
                if !current.imports.expanded() {
                    current.imports.set_expanded(true);
                    this.prepare_agent_document(cx);
                }
                cx.notify();
            });
        }),
        Rc::new(move |window, cx| {
            let _ = open_reader.update(cx, |this, cx| {
                this.open_agent_import(open_token.clone(), open_link.clone(), window, cx)
            });
        }),
        || match expansion(current.imports.tree(), &link).map(|node| &node.result) {
            Some(Ok(imported)) => match current.imported_documents.get(&imported.path) {
                Some(markdown) => {
                    // Imported documents have navigation and rendering authority,
                    // never the host Reader's task-editing/query actions.
                    let link_reader = reader.clone();
                    let root = this.vault_root.clone();
                    let view = markdown_plugins(
                        TextView::markdown(
                            SharedString::from(format!("import-body-{body_id}")),
                            markdown.clone(),
                        ),
                        Arc::new(move |url, _, window, cx| {
                            handle_link(&link_reader, url, window, cx)
                        }),
                        Arc::new(move |url| {
                            if url == okilum_core::render::UNAVAILABLE_IMAGE {
                                return Some(MarkdownImage::Unavailable);
                            }
                            if let Some(payload) = url.strip_prefix("okilum-drawing-unavailable:") {
                                return Some(MarkdownImage::DrawingUnavailable(payload.to_owned()));
                            }
                            if let Some(path) = url::Url::parse(url)
                                .ok()
                                .and_then(|url| url.to_file_path().ok())
                            {
                                if okilum_core::excalidraw::is_drawing(&path.to_string_lossy()) {
                                    Some(MarkdownImage::Drawing(root.clone(), path))
                                } else {
                                    Some(MarkdownImage::Source(reader_files::image_source(path)))
                                }
                            } else if url.starts_with("https://")
                                || url.starts_with("http://")
                                || url.starts_with("data:")
                            {
                                Some(MarkdownImage::Source(crate::note_upload::image_source(url)))
                            } else {
                                None
                            }
                        }),
                        SelectionFormat::default(),
                    );
                    install(view, reader, Some(imported.path.clone()))
                        .style(reader_text_zoom::document_style(cx))
                        .font_family(reader_fonts::note(cx))
                        .text_size(px(reader_ui_state::font_size(cx)))
                        .inline_code_style(reader_text_zoom::inline_code_style(cx))
                        .w_full()
                        .into_any_element()
                }
                None => div()
                    .child("Preparing imported document…")
                    .into_any_element(),
            },
            Some(Err(error)) => div()
                .child(format!("Import unavailable: {error:?}"))
                .into_any_element(),
            None => div().child("Loading import…").into_any_element(),
        },
        cx,
    )
}

impl Reader {
    pub(super) fn agent_document_enabled(&self, cx: &App) -> bool {
        self.agent_document_in(&self.pane, cx)
    }

    pub(super) fn agent_document_in(&self, surface: &reader_pane::Surface, cx: &App) -> bool {
        reader_features::enabled(reader_features::Feature::Agents, cx)
            && !self.single_file
            && !surface.outside_link
            && okilum_core::agent_imports::is_agent_document(&surface.current_rel)
    }

    pub(super) fn open_agent_import(
        &mut self,
        token: Arc<()>,
        link: ImportLink,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sync_agent_document(cx);
        let Some(current) = &self.agent_document else {
            return;
        };
        if !Arc::ptr_eq(&token, &current.token)
            || current.imports.state() != &reader_agent_imports::ViewState::Ready
        {
            return;
        }
        let root = current.root.clone();
        cx.spawn_in(window, async move |this, cx| {
            let read_root = root.clone();
            let target = cx
                .background_executor()
                .spawn(async move {
                    let store = okilum_core::agent_imports::RootedSource::new(&read_root)?;
                    let resolved = okilum_core::agent_imports::resolve(
                        &store,
                        store.root(),
                        &link.source,
                        &link.import.target,
                    );
                    if resolved != link.destination {
                        return Err(okilum_core::agent_imports::Failure::Changed);
                    }
                    resolved
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.sync_agent_document(cx);
                let Some(current) = &mut this.agent_document else {
                    return;
                };
                if !Arc::ptr_eq(&token, &current.token) {
                    return;
                }
                match target.and_then(|path| {
                    path.strip_prefix(&root)
                        .map(Path::to_path_buf)
                        .map_err(|_| okilum_core::agent_imports::Failure::OutsideRoot)
                }) {
                    Ok(path) => this.open_note_landing(
                        &okilum_core::vault::note_path(&path),
                        None,
                        None,
                        None,
                        window,
                        cx,
                    ),
                    Err(error) => {
                        current.notice = Some(format!("Import changed or unavailable: {error:?}"))
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}
