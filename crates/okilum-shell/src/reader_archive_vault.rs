//! Read-only archive UI, successor note lookup, and quick-viewer "Open in vault" (VD2).
//! Pure lookup, successor resolution, and label helpers live in
//! `okilum_shell_kit::reader_archive_vault` (#3241).
use super::*;
use okilum_core::vault_descriptor::{ArchiveState, PathMap, Successor};
pub(crate) use okilum_shell_kit::reader_archive_vault::*;
use std::path::PathBuf;

impl Reader {
    pub(super) fn refresh_archive_state(&mut self, reset: bool, cx: &mut Context<Self>) {
        if self.single_file || reset {
            self.archive_state = ArchiveState::Active;
            self.archive_successor = SuccessorMatch::NotFound;
            self.archive_lookup_notice = None;
        }
        if self.single_file {
            return;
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
                    load_archive_refresh(
                        &probe_root,
                        open_roots,
                        session_directory.as_deref(),
                        &located,
                    )
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.single_file || this.vault_root != root {
                    return;
                }
                let merged = this
                    .archive_state
                    .merge_refresh(next_state, explicit_active);
                if this.archive_state != merged || this.archive_successor != resolved {
                    this.archive_state = merged;
                    this.archive_successor = resolved;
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
                    QuickViewerVault::discover(
                        &target_path,
                        open_roots,
                        session_directory.as_deref(),
                    )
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
        if let Some(root) = self.archive_successor.root() {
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
        if matches!(self.archive_successor, SuccessorMatch::Ambiguous(_)) {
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
        if let Some(root) = self.archive_successor.root() {
            self.run_archive_successor_lookup(
                root.to_path_buf(),
                successor,
                path_map,
                source_path,
                cx,
            );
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
            let verified = cx
                .background_executor()
                .spawn({
                    let successor = successor.clone();
                    async move { verify_located_successor(&chosen, &successor) }
                })
                .await;
            let _ = this.update(cx, |this, cx| match verified {
                Ok(root) => {
                    cx.default_global::<LocatedSuccessors>()
                        .0
                        .insert(successor.vault_id.clone(), root.clone());
                    this.archive_successor = SuccessorMatch::Found(root.clone());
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
            let lookup = cx
                .background_executor()
                .spawn({
                    let successor_root = successor_root.clone();
                    let expected_id = successor.vault_id;
                    let lookup_source = source_path.clone();
                    async move {
                        lookup_archive_note(
                            &successor_root,
                            &expected_id,
                            &path_map,
                            &lookup_source,
                            &vault_name_shown,
                        )
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.vault_root != archive_root || this.selected_file() != source_path {
                    return;
                }
                match lookup {
                    ArchiveLookup::Open(target) => {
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
                    ArchiveLookup::Notice(notice) => {
                        this.archive_lookup_notice = Some(notice);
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
                .spawn(async move { fallback.verify_open() })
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
                .spawn(async move { target.verify_open(&file_path) })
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
        let open_reader = cx.entity().downgrade();
        let dismiss_reader = cx.entity().downgrade();
        let fallback_vault_name = fallback.as_ref().map(|f| f.vault_name.clone());
        let on_open_path_map: Option<okilum_shell_kit::reader_archive_vault::BannerAction> =
            fallback.map(|fallback| {
                Rc::new(move |cx: &mut App| {
                    let _ = open_reader.update(cx, |this, cx| {
                        this.open_archive_path_map(fallback.clone(), cx);
                    });
                }) as okilum_shell_kit::reader_archive_vault::BannerAction
            });
        Some(
            okilum_shell_kit::reader_archive_vault::render_archive_lookup_banner(
                message,
                fallback_vault_name,
                on_open_path_map,
                Rc::new(move |cx| {
                    let _ = dismiss_reader.update(cx, |this, cx| {
                        this.archive_lookup_notice = None;
                        cx.notify();
                    });
                }),
                cx,
            ),
        )
    }
}
