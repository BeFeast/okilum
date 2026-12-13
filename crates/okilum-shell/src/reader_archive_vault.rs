//! Read-only archive UI, successor note lookup, and quick-viewer "Open in vault" (VD2).
//! Pure lookup, successor resolution, and label helpers live in
//! `okilum_shell_kit::reader_archive_vault` (#3241).
use super::*;
use okilum_core::vault_descriptor::{ArchiveState, PathMap, Successor};
pub(crate) use okilum_shell_kit::reader_archive_vault::*;
use std::path::PathBuf;

impl Reader {
    pub(super) fn refresh_archive_state(&mut self, reset: bool, cx: &mut Context<Self>) {
        if self.single_file {
            self.archive_state = ArchiveState::Active;
            self.archive_successor_root = None;
            self.archive_successor_ambiguous.clear();
            self.archive_lookup_notice = None;
            return;
        }
        if reset {
            self.archive_state = ArchiveState::Active;
            self.archive_successor_root = None;
            self.archive_successor_ambiguous.clear();
            self.archive_lookup_notice = None;
        }
        let root = self.vault_root.clone();
        let self_id = Some(cx.entity_id());
        let open_roots = reader_open::open_vault_roots_except(self_id, cx);
        let session_directory = self.session_directory.clone();
        let located = cx
            .try_global::<LocatedSuccessors>()
            .map(|cache| cache.0.clone())
            .unwrap_or_default();
        cx.spawn(async move |this, cx| {
            let probe_root = root.clone();
            let (next_state, explicit_active, resolved) = cx
                .background_executor()
                .spawn(async move {
                    let (state, explicit_active) = ArchiveState::load_refresh(&probe_root);
                    let resolved = state.successor().map(|successor| {
                        let known_roots = reader_history::resolve_known_vault_roots(
                            open_roots.clone(),
                            session_directory.as_deref(),
                        );
                        let located_root = located.get(&successor.vault_id).map(PathBuf::as_path);
                        let matched = resolve_successor_root(
                            &probe_root,
                            &successor.vault_id,
                            &open_roots,
                            &known_roots,
                            located_root,
                        );
                        let display_name = match &matched {
                            SuccessorMatch::Found(path) => {
                                vault_name::read(path).unwrap_or_else(|| successor.name.clone())
                            }
                            _ => successor.name.clone(),
                        };
                        (matched, display_name)
                    });
                    (state, explicit_active, resolved)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.single_file || this.vault_root != root {
                    return;
                }
                let merged = this
                    .archive_state
                    .merge_refresh(next_state, explicit_active);
                let changed = this.archive_state != merged;
                this.archive_state = merged;
                let (next_root, next_ambiguous) = match resolved {
                    Some((SuccessorMatch::Found(path), _)) => (Some(path), Vec::new()),
                    Some((SuccessorMatch::Ambiguous(paths), _)) => (None, paths),
                    _ => (None, Vec::new()),
                };
                if changed
                    || this.archive_successor_root != next_root
                    || this.archive_successor_ambiguous != next_ambiguous
                {
                    this.archive_successor_root = next_root;
                    this.archive_successor_ambiguous = next_ambiguous;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn refresh_quick_viewer_vault(&mut self, cx: &mut Context<Self>) {
        if !self.single_file {
            self.quick_viewer_vault = None;
            return;
        }
        let target_path = if self.selected_file().is_empty() {
            self.vault_root.clone()
        } else {
            self.vault_root.join(self.selected_file())
        };
        let open_roots = reader_open::open_vault_roots_except(Some(cx.entity_id()), cx);
        let session_directory = self.session_directory.clone();
        let root_snapshot = self.vault_root.clone();
        let file_snapshot = self.selected_file().to_owned();
        cx.spawn(async move |this, cx| {
            let discovered = cx
                .background_executor()
                .spawn(async move {
                    let known_roots = reader_history::resolve_known_vault_roots(
                        open_roots,
                        session_directory.as_deref(),
                    );
                    let root = okilum_core::vault_descriptor::find_enclosing_marked_vault(
                        &target_path,
                        &known_roots,
                    )?;
                    let name =
                        vault_name::read(&root).unwrap_or_else(|| vault_name::folder_name(&root));
                    Some(QuickViewerVault { root, name })
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if !this.single_file
                    || this.vault_root != root_snapshot
                    || (!file_snapshot.is_empty() && this.selected_file() != file_snapshot)
                {
                    return;
                }
                let discovered = discovered.map(|mut info| {
                    if let Some(shown) = vault_name::stored(&info.root, cx) {
                        info.name = shown;
                    }
                    info
                });
                if this.quick_viewer_vault != discovered {
                    this.quick_viewer_vault = discovered;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn archive_successor_action(&self, cx: &App) -> Option<ArchiveAction> {
        if self.single_file || self.selected_file().is_empty() {
            return None;
        }
        let successor = self.archive_state.successor()?;
        self.archive_state.path_map()?;
        if let Some(root) = &self.archive_successor_root {
            let name = vault_name::stored(root, cx).unwrap_or_else(|| successor.name.clone());
            Some(ArchiveAction {
                id: "archive-open-in-vault",
                label: open_in_vault_label(&name),
                tooltip: vault_name::path_tooltip(root),
            })
        } else {
            Some(ArchiveAction {
                id: "archive-locate-vault",
                label: locate_vault_label(&successor.name),
                tooltip: format!("Locate the folder for vault \"{}\"", successor.name),
            })
        }
    }

    pub(super) fn invoke_archive_successor_action(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(successor) = self.archive_state.successor().cloned() else {
            return;
        };
        let Some(path_map) = self.archive_state.path_map().cloned() else {
            return;
        };
        let source_path = self.selected_file().to_owned();
        if source_path.is_empty() {
            return;
        }
        if !self.archive_successor_ambiguous.is_empty() {
            self.archive_lookup_notice = Some(ArchiveLookupNotice {
                message: format!(
                    "Multiple local folders match vault \"{}\". Close or remove duplicate copies to choose one.",
                    successor.name
                ),
                path_map: None,
            });
            cx.notify();
            return;
        }
        if let Some(root) = self.archive_successor_root.clone() {
            self.run_archive_successor_lookup(root, successor, path_map, source_path, cx);
            return;
        }
        // Not yet known locally: prompt user to locate the successor vault folder.
        let prompt_label = locate_vault_label(&successor.name);
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(prompt_label.into()),
        });
        cx.spawn(async move |this, cx| {
            let picked = match picker.await {
                Ok(Ok(Some(mut paths))) => paths.pop(),
                _ => None,
            };
            let Some(chosen) = picked else {
                return;
            };
            let expected_id = successor.vault_id.clone();
            let expected_name = successor.name.clone();
            let verified = cx
                .background_executor()
                .spawn(async move {
                    let canonical = okilum_core::vault::canonical_root(&chosen)
                        .map_err(|_| "The selected folder could not be opened.".to_owned())?;
                    if !canonical.is_dir() {
                        return Err("Please select a vault folder.".to_owned());
                    }
                    match okilum_core::vault_link_identity::read(&canonical) {
                        Ok(Some(id)) if id == expected_id => Ok(canonical),
                        Ok(Some(_)) => Err(format!(
                            "That folder does not match vault \"{expected_name}\" (different vault identity).",
                        )),
                        Ok(None) => Err(format!(
                            "That folder has no link identity matching vault \"{expected_name}\".",
                        )),
                        Err(error) => Err(format!(
                            "Cannot read link identity in that folder: {error:#}"
                        )),
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| match verified {
                Ok(root) => {
                    cx.default_global::<LocatedSuccessors>()
                        .0
                        .insert(successor.vault_id.clone(), root.clone());
                    this.archive_successor_root = Some(root.clone());
                    this.archive_successor_ambiguous.clear();
                    this.archive_lookup_notice = None;
                    cx.notify();
                    this.run_archive_successor_lookup(root, successor, path_map, source_path, cx);
                }
                Err(message) => {
                    this.archive_lookup_notice = Some(ArchiveLookupNotice {
                        message,
                        path_map: None,
                    });
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn run_archive_successor_lookup(
        &mut self,
        successor_root: PathBuf,
        successor: Successor,
        path_map: PathMap,
        source_path: String,
        cx: &mut Context<Self>,
    ) {
        let vault_name_shown =
            vault_name::stored(&successor_root, cx).unwrap_or_else(|| successor.name.clone());
        let session_dir = self.session_directory.clone();
        let archive_root = self.vault_root.clone();
        cx.spawn(async move |this, cx| {
            let (outcome, path_map_available) = cx
                .background_executor()
                .spawn({
                    let successor_root = successor_root.clone();
                    let expected_id = successor.vault_id.clone();
                    let path_map = path_map.clone();
                    let source_path = source_path.clone();
                    async move {
                        let outcome = lookup_successor_note(
                            &successor_root,
                            &expected_id,
                            &path_map,
                            &source_path,
                        );
                        let map_ok = verify_successor_identity(&successor_root, &expected_id).is_ok()
                            && reader_files::checked_path(&successor_root, &path_map.note)
                                .is_ok_and(|path| path.is_file());
                        (outcome, map_ok)
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.vault_root != archive_root || this.selected_file() != source_path {
                    return;
                }
                let fallback = path_map_available.then(|| PathMapFallback {
                    successor_root: successor_root.clone(),
                    expected_vault_id: successor.vault_id.clone(),
                    note: path_map.note.clone(),
                    vault_name: vault_name_shown.clone(),
                });
                match outcome {
                    LookupOutcome::Resolved { target } => {
                        this.archive_lookup_notice = None;
                        cx.notify();
                        cx.defer(move |cx| {
                            reader_open::open_vault_note_reusing_window(
                                successor_root,
                                Some(target),
                                session_dir,
                                cx,
                            );
                        });
                    }
                    LookupOutcome::Retired { reason } => {
                        let message = match reason {
                            Some(reason) => format!(
                                "This note was retired in vault \"{vault_name_shown}\": {reason}"
                            ),
                            None => {
                                format!("This note was retired in vault \"{vault_name_shown}\".")
                            }
                        };
                        this.archive_lookup_notice = Some(ArchiveLookupNotice {
                            message,
                            path_map: fallback,
                        });
                        cx.notify();
                    }
                    LookupOutcome::Ambiguous { candidates } => {
                        let detail = if candidates.is_empty() {
                            String::new()
                        } else {
                            format!(" ({})", candidates.join(", "))
                        };
                        this.archive_lookup_notice = Some(ArchiveLookupNotice {
                            message: format!(
                                "Multiple destinations match in vault \"{vault_name_shown}\"{detail}."
                            ),
                            path_map: fallback,
                        });
                        cx.notify();
                    }
                    LookupOutcome::Unresolved => {
                        this.archive_lookup_notice = Some(ArchiveLookupNotice {
                            message: format!(
                                "No mapped note was found in vault \"{vault_name_shown}\"."
                            ),
                            path_map: fallback,
                        });
                        cx.notify();
                    }
                    LookupOutcome::Error(error) => {
                        this.archive_lookup_notice = Some(ArchiveLookupNotice {
                            message: error,
                            path_map: fallback,
                        });
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub(super) fn open_archive_path_map(
        &mut self,
        fallback: PathMapFallback,
        cx: &mut Context<Self>,
    ) {
        let session_dir = self.session_directory.clone();
        cx.spawn(async move |this, cx| {
            let checked = cx
                .background_executor()
                .spawn({
                    let root = fallback.successor_root.clone();
                    let id = fallback.expected_vault_id.clone();
                    let note = fallback.note.clone();
                    async move {
                        verify_successor_identity(&root, &id)?;
                        verify_target_file(&root, &note)?;
                        Ok::<_, String>((root, note))
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| match checked {
                Ok((root, note)) => {
                    this.archive_lookup_notice = None;
                    cx.notify();
                    cx.defer(move |cx| {
                        reader_open::open_vault_note_reusing_window(
                            root,
                            Some(note),
                            session_dir,
                            cx,
                        );
                    });
                }
                Err(message) => {
                    this.archive_lookup_notice = Some(ArchiveLookupNotice {
                        message,
                        path_map: None,
                    });
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn open_quick_viewer_in_vault(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.read_only {
            return;
        }
        let Some(target) = self.quick_viewer_vault.clone() else {
            return;
        };
        let file_path = if self.selected_file().is_empty() {
            self.vault_root.clone()
        } else {
            self.vault_root.join(self.selected_file())
        };
        let session_dir = self.session_directory.clone();
        cx.spawn(async move |this, cx| {
            let verified = cx
                .background_executor()
                .spawn(async move {
                    let canonical_root = okilum_core::vault::canonical_root(&target.root)
                        .map_err(|_| "The vault folder is no longer accessible.".to_owned())?;
                    if !canonical_root.is_dir() {
                        return Err("The vault folder is no longer accessible.".to_owned());
                    }
                    let canonical_file = okilum_core::vault::canonical_root(&file_path)
                        .map_err(|_| "The displayed file is no longer accessible.".to_owned())?;
                    let relative = canonical_file
                        .strip_prefix(&canonical_root)
                        .map_err(|_| "The displayed file is outside that vault.".to_owned())?;
                    let note = (!relative.as_os_str().is_empty())
                        .then(|| okilum_core::vault::note_path(relative));
                    Ok::<_, String>((canonical_root, note))
                })
                .await;
            let _ = this.update(cx, |this, cx| match verified {
                Ok((root, note)) => {
                    cx.defer(move |cx| {
                        reader_open::open_vault_note_reusing_window(root, note, session_dir, cx);
                    });
                }
                Err(message) => {
                    this.link_notice = Some(message.into());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    #[inline(never)]
    pub(super) fn render_archive_lookup_banner(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let notice = self.archive_lookup_notice.as_ref()?;
        let fallback = notice.path_map.clone();
        let message = notice.message.clone();
        Some(
            h_flex()
                .debug_selector(|| "archive-lookup-notice".into())
                .px_4()
                .py_1p5()
                .gap_2()
                .items_center()
                .border_b_1()
                .border_color(brand::palette(cx).border_subtle)
                .bg(cx.theme().secondary)
                .text_sm()
                .text_color(cx.theme().foreground)
                .child(div().flex_1().min_w_0().child(message))
                .when_some(fallback, |row, fallback| {
                    let label = open_path_map_label(&fallback.vault_name);
                    row.child(
                        Button::new("archive-open-path-map")
                            .debug_selector(|| "archive-open-path-map".into())
                            .small()
                            .label(label)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.open_archive_path_map(fallback.clone(), cx);
                            })),
                    )
                })
                .child(
                    Button::new("archive-notice-dismiss")
                        .ghost()
                        .xsmall()
                        .icon(IconName::Close)
                        .tooltip("Dismiss")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.archive_lookup_notice = None;
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }
}
