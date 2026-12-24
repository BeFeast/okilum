//! Read-only document decoration parsing and UI extracted from `reader_document_decorations.rs` (epic #3241).
use gpui::{
    canvas, div, px, AnyElement, App, HitboxBehavior, InteractiveElement as _, IntoElement,
    MouseButton, MouseDownEvent, ParentElement as _, SharedString, StatefulInteractiveElement as _,
    Styled as _, Window,
};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    text::{markdown_ast, MarkdownNode},
    v_flex, ActiveTheme as _, Disableable as _, IconName, Sizable as _,
};
use okilum_core::agent_imports::Expansion;
use okilum_core::vault::Vault;
use okilum_shell_kit::brand;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use crate::reader_agent_imports::ImportLink;

#[derive(Clone)]
pub struct Directive {
    pub target: String,
    pub occurrence: usize,
    /// `@@name` (#2939): shown as text with a hint, never a link or expansion.
    pub ignored: bool,
}

#[derive(Clone)]
pub struct DecoratedParagraph {
    pub directives: Vec<Directive>,
}

// A part inherits its document's style. Document edge padding must appear
// only once around the whole note, never around every inline decoration.
pub fn fragment_style(style: gpui_base::TextViewStyle) -> gpui_base::TextViewStyle {
    style.with_top_padding(px(0.)).with_bottom_padding(px(0.))
}

pub fn parse(
    node: &markdown_ast::Node,
    cx: &gpui_component::text::MarkdownParseContext<'_>,
) -> Option<MarkdownNode> {
    let markdown_ast::Node::Paragraph(_) = node else {
        return None;
    };
    let source = cx.node_source(node)?;
    let base = node.position()?.start.offset;
    // The whole fragment proves fence/indent exclusion; parsing only the
    // paragraph could turn an indented or nested code example into a directive.
    let all = okilum_core::agent_imports::parse_bounded(
        cx.source(),
        okilum_core::agent_imports::Limits::default().imports,
    );
    let ignored = okilum_core::agent_imports::ignored_bounded(
        cx.source(),
        okilum_core::agent_imports::Limits::default().imports,
    );
    let within = |import: &&okilum_core::agent_imports::Import| {
        base <= import.target_bytes.start && import.target_bytes.end <= base + source.len()
    };
    let mut imports: Vec<_> = all
        .iter()
        .filter(within)
        .map(|import| (import, false))
        .chain(ignored.iter().filter(within).map(|import| (import, true)))
        .collect();
    if imports.is_empty() {
        return None;
    }
    imports.sort_by_key(|(import, _)| import.line.start);
    let directives = imports
        .iter()
        .map(|(import, ignored)| Directive {
            target: import.target.clone(),
            occurrence: all
                .iter()
                .take_while(|other| other.line.start < import.line.start)
                .filter(|other| other.target == import.target)
                .count(),
            ignored: *ignored,
        })
        .collect();
    let mut result = MarkdownNode::new("agent-imports", DecoratedParagraph { directives })
        .text(source.to_owned())
        .markdown(source.to_owned());
    let mut cursor = 0;
    for (index, (import, _)) in imports.iter().enumerate() {
        let start = import.line.start.saturating_sub(base);
        let end = import.line.end - base;
        result = result
            .markdown_part(format!("part-{index}"), source[cursor..start].to_owned())
            .plain_part(format!("directive-{index}"), source[start..end].to_owned());
        cursor = end;
    }
    Some(result.markdown_part(
        format!("part-{}", imports.len()),
        source[cursor..].to_owned(),
    ))
}

pub fn nodes_for<'a>(nodes: &'a [Expansion], source: &Path) -> Option<&'a [Expansion]> {
    if nodes.first().is_some_and(|node| node.source == source) {
        return Some(nodes);
    }
    nodes
        .iter()
        .filter_map(|node| node.result.as_ref().ok())
        .find_map(|imported| nodes_for(&imported.children, source))
}

pub fn find_link(
    root: &Path,
    path: &str,
    links: &[ImportLink],
    tree: &[Expansion],
    source: &Path,
    directive: &Directive,
) -> Option<ImportLink> {
    if source == root.join(path) {
        links
            .iter()
            .filter(|link| link.import.target == directive.target)
            .nth(directive.occurrence)
            .cloned()
    } else {
        let node = nodes_for(tree, source)?
            .iter()
            .filter(|node| node.import.target == directive.target)
            .nth(directive.occurrence)?;
        Some(ImportLink {
            source: node.source.clone(),
            import: node.import.clone(),
            destination: node
                .result
                .as_ref()
                .map(|imported| imported.path.clone())
                .map_err(Clone::clone),
        })
    }
}

pub fn expansion<'a>(nodes: &'a [Expansion], link: &ImportLink) -> Option<&'a Expansion> {
    nodes_for(nodes, &link.source)?
        .iter()
        .find(|node| node.import == link.import)
}

pub fn prepare_imported_documents(
    vault: &Vault,
    root: &Path,
    nodes: &[Expansion],
) -> BTreeMap<PathBuf, SharedString> {
    let mut documents = BTreeMap::new();
    fn visit(
        vault: &Vault,
        root: &Path,
        nodes: &[Expansion],
        documents: &mut BTreeMap<PathBuf, SharedString>,
    ) {
        for imported in nodes.iter().filter_map(|node| node.result.as_ref().ok()) {
            if let Ok(path) = imported.path.strip_prefix(root) {
                let rel = okilum_core::vault::note_path(path);
                documents.entry(imported.path.clone()).or_insert_with(|| {
                    okilum_core::render::reader_document_from_source(vault, &rel, &imported.text)
                        .rendered
                        .into()
                });
                visit(vault, root, &imported.children, documents);
            }
        }
    }
    visit(vault, root, nodes, &mut documents);
    documents
}

/// An `@@name` line (#2939): plain text, never a link or disclosure, with the
/// hint that Claude Code ignores it and how to write the import instead.
pub fn render_ignored(label: AnyElement, target: &str, cx: &App) -> AnyElement {
    let selector = format!("agent-ignored-{target}");
    v_flex()
        .w_full()
        .child(label)
        .child(
            div()
                .debug_selector(move || selector.clone())
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(okilum_core::agent_imports::ignored_message(target)),
        )
        .into_any_element()
}

pub type AppAction = Rc<dyn Fn(&mut App)>;
pub type WindowAction = Rc<dyn Fn(&mut Window, &mut App)>;
pub type OpenImportIndexAction = Rc<dyn Fn(usize, &mut Window, &mut App)>;

pub struct LineRenderProps {
    pub id: String,
    pub target: String,
    pub expanded: bool,
    pub destination_error: Option<String>,
    pub live_preview: bool,
}

#[allow(clippy::too_many_arguments)]
pub fn render_line_shell(
    props: LineRenderProps,
    label: Option<AnyElement>,
    on_toggle: AppAction,
    on_open: WindowAction,
    render_expanded_body: impl FnOnce() -> AnyElement,
    cx: &App,
) -> AnyElement {
    let selector = format!("agent-line-{}", props.target);
    let toggle_selector = format!("agent-disclosure-{}", props.target);
    let target_for_fallback = props.target.clone();
    let target_for_expanded = props.target;
    let mut column = v_flex()
        .id(SharedString::from(format!("import-inline-{}", props.id)))
        .w_full()
        .child(
            h_flex()
                .gap_1()
                .child(
                    Button::new(SharedString::from(format!("import-fold-{}", props.id)))
                        .ghost()
                        .xsmall()
                        .icon(if props.expanded {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .tooltip(if props.expanded {
                            "Collapse import"
                        } else {
                            "Expand import (read-only)"
                        })
                        .debug_selector(move || toggle_selector.clone())
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            on_toggle(cx);
                        }),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("import-open-{}", props.id)))
                        .debug_selector(move || selector.clone())
                        .cursor_pointer()
                        .text_color(brand::palette(cx).link)
                        .child(label.unwrap_or_else(|| {
                            div()
                                .child(format!("@{target_for_fallback}"))
                                .into_any_element()
                        }))
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            on_open(window, cx);
                        }),
                ),
        );
    if let Some(error) = props.destination_error {
        column = column.child(
            div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(error),
        );
    }
    if props.expanded {
        let body = render_expanded_body();
        column = column.child(
            div()
                .debug_selector(move || format!("agent-expanded-{target_for_expanded}"))
                .ml_3()
                .pl_3()
                .border_l_1()
                .border_color(cx.theme().border)
                .child(body),
        );
    }
    if props.live_preview {
        // Register before painting the document, so its native link press
        // handlers run first. Stop the host editor only after child controls
        // recorded their press; an ancestor Div handler runs too early for
        // TextView's inline link tracking.
        div()
            .relative()
            .w_full()
            .child(
                canvas(
                    |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
                    |_, hitbox, window, _| {
                        window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                            if phase.bubble()
                                && event.button == MouseButton::Left
                                && hitbox.is_hovered(window)
                            {
                                cx.stop_propagation();
                            }
                        });
                    },
                )
                .absolute()
                .inset_0()
                .size_full(),
            )
            .child(column)
            .into_any_element()
    } else {
        column.into_any_element()
    }
}

pub struct AgentImportLinkItem {
    pub label: String,
    pub disabled: bool,
}

pub struct AgentLanguageDiagnosticItem {
    pub line: usize,
    pub bucket: String,
    pub text: String,
    pub replacement: String,
}

pub struct AgentDocumentPanelProps {
    pub expanded: bool,
    pub notice: Option<String>,
    pub links: Vec<AgentImportLinkItem>,
    pub ignored: Vec<(usize, String)>,
    pub language_error: Option<String>,
    pub language_status: Option<String>,
    pub diagnostics: Vec<AgentLanguageDiagnosticItem>,
}

pub fn render_agent_document_panel(
    props: AgentDocumentPanelProps,
    on_toggle_expand: AppAction,
    on_open_import: OpenImportIndexAction,
    cx: &App,
) -> AnyElement {
    let mut panel = v_flex()
        .id("agent-document-context")
        .debug_selector(|| "agent-document-context".into())
        .w_full()
        .max_h(px(160.))
        .overflow_y_scroll()
        .border_t_1()
        .border_color(cx.theme().border)
        .px_3()
        .py_1()
        .gap_1()
        .child(
            h_flex().gap_2().child("Agent file").child(
                Button::new("agent-expand-imports")
                    .ghost()
                    .small()
                    .label(if props.expanded {
                        "Collapse imports"
                    } else {
                        "Expand imports"
                    })
                    .on_click(move |_, _, cx| on_toggle_expand(cx)),
            ),
        );
    if let Some(notice) = props.notice {
        panel = panel.child(notice);
    }
    for (index, link) in props.links.into_iter().enumerate() {
        let on_open_import = on_open_import.clone();
        panel = panel.child(
            Button::new(("agent-import-open", index))
                .ghost()
                .small()
                .label(link.label)
                .disabled(link.disabled)
                .on_click(move |_, window, cx| on_open_import(index, window, cx)),
        );
    }
    for (index, (line, hint)) in props.ignored.into_iter().enumerate() {
        panel = panel.child(
            div()
                .id(("agent-import-ignored", index))
                .debug_selector(move || format!("agent-import-ignored-{index}"))
                .text_color(cx.theme().muted_foreground)
                .child(format!("Line {line} · {hint}")),
        );
    }
    if let Some(error) = &props.language_error {
        panel = panel.child(error.clone());
    }
    if let Some(status) = props.language_status {
        panel = panel.child(status);
        for (index, diagnostic) in props.diagnostics.into_iter().enumerate() {
            let hover = diagnostic.replacement;
            panel = panel.child(
                div()
                    .id(("agent-language-diagnostic", index))
                    .child(format!(
                        "Line {} · {} · {}",
                        diagnostic.line, diagnostic.bucket, diagnostic.text
                    ))
                    .tooltip(move |window, cx| {
                        gpui_component::tooltip::Tooltip::new(hover.clone()).build(window, cx)
                    }),
            );
        }
    } else if props.language_error.is_none() {
        panel = panel.child("Checking language…");
    }
    panel.into_any_element()
}
