//! Shared prepared-link navigation; destination routing for note panes lives here.
use super::*;

/// The chooser's question: files are files, not documents (#315).
pub(super) use okilum_shell_text::reader_link_navigation::ambiguous_notice;

/// Link handling shared by the reader's TextView and every nested one (a
/// callout body): wikilinks open notes, ambiguous ones go to search,
/// unresolved ones are inert, http(s) leaves the app.
pub(super) fn handle_link(
    entity: &WeakEntity<Reader>,
    url: &str,
    window: &mut Window,
    cx: &mut App,
) {
    handle_link_to(entity, url, reader_pane::Destination::Here, window, cx);
}

/// `handle_link` with a destination for a resolved local note (#773): the
/// shared prepared-link model decides what the link is first, so ambiguity,
/// unresolved targets, attachments and external URLs keep their routes.
pub(super) fn handle_link_to(
    entity: &WeakEntity<Reader>,
    url: &str,
    destination: reader_pane::Destination,
    window: &mut Window,
    cx: &mut App,
) {
    if let Some(entity) = entity.upgrade() {
        entity.update(cx, |this, cx| this.dismiss_link_click_notices(window, cx));
    }
    // Remote Markdown never enters local prepared-link navigation, writer state
    // or history. Rewritten links use captured source identity, not diagnostics.
    let remote = entity.upgrade().map_or_else(
        || reader_remote_markdown::authored_ssh_url(url, []),
        |entity| {
            let reader = entity.read(cx);
            reader_remote_markdown::authored_ssh_url(
                url,
                reader
                    .pane
                    .link_identities
                    .iter()
                    .map(|link| (link.url.as_str(), link.wiki, link.target.as_str())),
            )
        },
    );
    let remote_result = match remote {
        Ok(Some(url)) => Some(reader_remote_markdown::show(&url, cx)),
        Err(error) => Some(Err(error)),
        Ok(None) => None,
    };
    if let Some(result) = remote_result {
        if let Err(error) = result {
            let _ = entity.update(cx, |this, cx| {
                this.set_link_click_notice(error.to_string());
                cx.notify();
            });
        }
        return;
    }
    if let Some(entity) = entity.upgrade() {
        let landed = entity.update(cx, |this, cx| {
            let landing = reader_obsidian::footnote_landing(url, &this.pane.note_source)?;
            match landing {
                Ok(ix) => this.scroll_to_block(ix, cx),
                Err(reason) => this.set_link_click_notice(reason),
            }
            cx.notify();
            Some(())
        });
        if landed.is_some() {
            return;
        }
    }
    let prepared = entity.upgrade().and_then(|entity| {
        let reader = entity.read(cx);
        reader.pane.prepared_links.get(url).cloned().or_else(|| {
            reader
                .pane
                .link_identities
                .iter()
                .any(|link| link.url == url)
                .then(okilum_core::document_links::prepared::LinkState::unknown)
        })
    });
    if let Some(path) = prepared
        .as_ref()
        .filter(|s| s.status == okilum_core::document_links::prepared::LinkStatus::MissingFile)
        .and_then(|s| s.action_url.as_deref())
        .and_then(|u| u.strip_prefix("okilum://missing-file/"))
    {
        reader_toast::missing_file(okilum_core::document_links::decode(path), window, cx);
        return;
    }
    if prepared
        .as_ref()
        .is_some_and(|state| state.status.is_missing())
    {
        return;
    }
    if let Some(state) = prepared
        .as_ref()
        .filter(|state| state.status == okilum_core::document_links::prepared::LinkStatus::Unknown)
    {
        if let Some(entity) = entity.upgrade() {
            entity.update(cx, |this, cx| {
                this.set_link_click_notice(state.reason.clone());
                cx.notify();
            });
        }
        return;
    }
    let url = prepared
        .as_ref()
        .and_then(|state| state.action_url.as_deref())
        .unwrap_or(url);
    if url.starts_with("okilum://outside-file/") {
        let _ = entity.update(cx, |this, cx| this.outside_file_menu(url, window, cx));
    } else if let Some(rest) = url.strip_prefix("okilum://attachment/") {
        let _ = entity.update(cx, |this, cx| {
            this.preview_file(&okilum_core::document_links::decode(rest), window, cx)
        });
    } else if let Some(rest) = url.strip_prefix("okilum://folder/") {
        let _ = entity.update(cx, |this, cx| {
            this.reveal_folder_link(&okilum_core::document_links::decode(rest), window, cx)
        });
    } else if let Some(rest) = url.strip_prefix(WIKI_SCHEME) {
        // `[[note#Heading]]` carries the heading past the rewrite (#49). An
        // empty path is `[[#Heading]]` in a file outside the vault: the note
        // on screen.
        let (rel, heading) = split_open_url(rest);
        if let Some(entity) = entity.upgrade() {
            entity.update(cx, |this, cx| {
                let rel = if rel.is_empty() {
                    this.pane.current_rel.clone()
                } else {
                    rel
                };
                match destination {
                    reader_pane::Destination::Here => {
                        let same_note_ready =
                            rel == this.pane.current_rel
                                && !rel.is_empty()
                                && this.pane.editing.is_none()
                                && this.pane.file_preview.is_none()
                                && !this.pane.use_html
                                && this.deleted_current().is_none()
                                && !this.pane.note_source.is_empty()
                                && matches!(
                                    this.pane.content.read(cx).preparation_status(),
                                    Some(Ok(()))
                                )
                                && this.pane.note_canonical_source.as_deref().is_some_and(
                                    |shown| {
                                        std::fs::read(this.vault_root.join(&rel)).ok().is_some_and(
                                            |bytes| {
                                                okilum_core::text_encoding::decode_note(&bytes)
                                                    .ok()
                                                    .is_some_and(|(decoded, encoding)| {
                                                        decoded.as_ref() == shown
                                                            && encoding == this.note_encoding
                                                    })
                                            },
                                        )
                                    },
                                );
                        if same_note_ready {
                            if let Some(target) = heading.as_deref() {
                                this.jump_to_same_note_heading(target, cx);
                            } else {
                                this.open_selected_note(&rel, None, None, window, cx);
                            }
                        } else {
                            this.open_selected_note(&rel, None, heading.as_deref(), window, cx);
                        }
                    }
                    reader_pane::Destination::Beside => {
                        this.open_selected_beside(&rel, heading.as_deref(), window, cx)
                    }
                    reader_pane::Destination::NewWindow => {
                        reader_open::duplicate_selected_window(cx.entity().downgrade(), rel, cx)
                            .detach();
                    }
                }
            });
        }
    } else if let Some((rest, wiki)) = url
        .strip_prefix(AMBIGUOUS_SCHEME)
        .map(|r| (r, true))
        .or_else(|| {
            url.strip_prefix("okilum://ambiguous-markdown/")
                .map(|r| (r, false))
        })
    {
        let target = okilum_core::document_links::decode(rest);
        if let Some(entity) = entity.upgrade() {
            entity.update(cx, |this, cx| {
                let resolved = okilum_core::document_links::resolve(
                    &target,
                    wiki,
                    &this.vault,
                    &this.pane.current_rel,
                );
                this.set_link_click_notice(ambiguous_notice(&resolved.candidates));
                this.pane.link_choices = resolved
                    .candidates
                    .into_iter()
                    .map(|path| (path, resolved.heading.clone()))
                    .collect();
                cx.notify();
            });
        }
    } else if let Some(reason) = url.strip_prefix("okilum://unsupported/") {
        if let Some(entity) = entity.upgrade() {
            entity.update(cx, |this, cx| {
                this.set_link_click_notice(okilum_core::document_links::decode(reason));
                cx.notify();
            });
        }
    } else if url.starts_with(UNRESOLVED_SCHEME) {
        if let Some(entity) = entity.upgrade() {
            entity.update(cx, |this, cx| {
                this.set_link_click_notice(format!(
                    "No document matches this link: {}",
                    okilum_core::document_links::decode(url.trim_start_matches(UNRESOLVED_SCHEME))
                ));
                cx.notify();
            });
        }
    } else if prepared_links::external_tooltip(url).is_some() {
        cx.open_url(url);
    } else if let Some(entity) = entity.upgrade() {
        entity.update(cx, |this, cx| {
            this.set_link_click_notice("This link action is not supported.");
            cx.notify();
        });
    }
}
