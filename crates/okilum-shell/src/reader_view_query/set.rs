//! Explicit revision-bound `set` actions (`status`, `owner`, `due`) on note rows
//! in declarative query views. Writes go through `okilum_core::frontmatter_edit::write`
//! (FileEditor lock, dirty-recovery check, post-condition verification, atomic save, Undo).
use super::*;
use gpui_component::notification::Notification;
use okilum_core::{
    frontmatter_edit::{self, write::Receipt},
    records::FieldSchema,
};
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) use okilum_shell_text::reader_view_query_set::{SetAction, SetField};

#[allow(clippy::too_many_arguments)]
pub(super) fn render_control(
    action: &SetAction,
    path: &str,
    rev: &str,
    nonce: &str,
    block_ix: usize,
    row_ix: usize,
    reader: &WeakEntity<Reader>,
    root: &Path,
) -> AnyElement {
    let schema = Arc::clone(&action.schema);
    let path = path.to_owned();
    let rev = rev.to_owned();
    let reader = reader.clone();
    let root = root.to_path_buf();
    let apply: okilum_shell_text::reader_view_query_set_ui::ApplySet =
        Rc::new(move |field, value, window, cx| {
            let _ = reader.update(cx, |this, cx| {
                if this.vault_root != root {
                    return;
                }
                this.apply_view_frontmatter_set(
                    path.clone(),
                    rev.clone(),
                    Arc::clone(&schema),
                    field,
                    value,
                    window,
                    cx,
                );
            });
        });
    okilum_shell_text::reader_view_query_set_ui::render_control(
        action, nonce, block_ix, row_ix, apply,
    )
}

#[derive(Clone)]
struct SetOwner {
    root: PathBuf,
    state: PathBuf,
    index_directory: Option<PathBuf>,
    navigation: u64,
    document: String,
    content: Entity<TextViewState>,
}

impl SetOwner {
    fn capture(reader: &Reader) -> Option<Self> {
        Some(Self {
            root: reader.vault_root.clone(),
            state: reader.session_directory.clone()?,
            index_directory: reader.index_dir.clone(),
            navigation: reader.pane.navigation.generation,
            document: reader.pane.current_rel.clone(),
            content: reader.pane.content.clone(),
        })
    }

    fn current(&self, reader: &Reader) -> bool {
        reader.vault_root == self.root
            && reader.session_directory.as_ref() == Some(&self.state)
            && reader.index_dir == self.index_directory
            && reader.pane.navigation.generation == self.navigation
            && reader.pane.current_rel == self.document
            && reader.pane.content == self.content
            && reader.pane.editing.is_none()
    }
}

impl Reader {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn apply_view_frontmatter_set(
        &mut self,
        path: String,
        expected_rev: String,
        schema: Arc<FieldSchema>,
        field: SetField,
        value: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(owner) = SetOwner::capture(self).filter(|owner| owner.current(self)) else {
            reader_toast::error(
                "View or recovery storage changed. Refresh before editing.",
                window,
                cx,
            );
            return;
        };
        let target = match frontmatter_edit::Target::new(path, expected_rev) {
            Ok(target) => target,
            Err(error) => {
                reader_toast::error(format!("Note unchanged: {error}"), window, cx);
                return;
            }
        };

        let valid = Arc::new(AtomicBool::new(true));
        let observed = owner.clone();
        let revoke = valid.clone();
        let subscription = cx.observe_self(move |reader, _| {
            if !observed.current(reader) {
                revoke.store(false, Ordering::Release);
            }
        });
        let on_release = valid.clone();
        let release = cx.on_release(move |_, _| on_release.store(false, Ordering::Release));
        let drafts = owner.state.join("editor-drafts");

        cx.spawn_in(window, async move |reader, cx| {
            let job_owner = owner.clone();
            let allowed = valid.clone();
            let storage = drafts.clone();
            let field_name = field.name();
            let result = cx
                .background_executor()
                .spawn(async move {
                    anyhow::ensure!(
                        allowed.load(Ordering::Acquire),
                        "View changed before save; nothing was written"
                    );
                    frontmatter_edit::write::apply(
                        &job_owner.root,
                        &storage,
                        &schema,
                        &target,
                        field_name,
                        &value,
                    )
                })
                .await;
            drop(subscription);
            drop(release);
            let _ = reader.update_in_own_window(cx, |reader, window, cx| {
                let current = valid.load(Ordering::Acquire) && owner.current(reader);
                if !current {
                    cx.notify();
                    return;
                }
                match result {
                    Ok(Some(receipt)) => {
                        reader.queue_vault_mutation(
                            okilum_core::Changes {
                                changed: [receipt.path().to_owned()].into_iter().collect(),
                                ..Default::default()
                            },
                            cx,
                        );
                        let weak = cx.weak_entity();
                        let undo_owner = owner.clone();
                        reader_toast::push(
                            Notification::new()
                                .message(format!("Updated {}", field.name()))
                                .content(move |_, _, _| {
                                    let reader = weak.clone();
                                    let receipt = receipt.clone();
                                    let undo_owner = undo_owner.clone();
                                    Button::new("frontmatter-undo")
                                        .debug_selector(|| "frontmatter-undo".into())
                                        .small()
                                        .ghost()
                                        .label("Undo")
                                        .on_click(move |_, window, cx| {
                                            let _ = reader.update(cx, |reader, cx| {
                                                reader.undo_frontmatter(
                                                    receipt.clone(),
                                                    undo_owner.clone(),
                                                    window,
                                                    cx,
                                                )
                                            });
                                        })
                                        .into_any_element()
                                }),
                            Some(Duration::from_secs(8)),
                            window,
                            cx,
                        );
                    }
                    Ok(None) => {}
                    Err(error) => {
                        reader_toast::error(format!("Note unchanged: {error}"), window, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn undo_frontmatter(
        &mut self,
        receipt: Receipt,
        owner: SetOwner,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !owner.current(self) {
            reader_toast::error(
                "Undo belongs to the previous Reader view. Its saved source was kept.",
                window,
                cx,
            );
            return;
        }
        let valid = Arc::new(AtomicBool::new(true));
        let lease = valid.clone();
        let expected = owner.clone();
        let subscription = cx.observe_self(move |reader, _| {
            if !expected.current(reader) {
                lease.store(false, Ordering::Release);
            }
        });
        let on_release = valid.clone();
        let release = cx.on_release(move |_, _| on_release.store(false, Ordering::Release));
        let path = receipt.path().to_owned();
        let job_owner = owner.clone();
        let allowed = valid.clone();
        cx.spawn_in(window, async move |reader, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    anyhow::ensure!(
                        allowed.load(Ordering::Acquire),
                        "View changed; saved source was kept"
                    );
                    receipt.undo(&job_owner.root, &job_owner.state.join("editor-drafts"))
                })
                .await;
            drop(subscription);
            drop(release);
            let _ = reader.update_in_own_window(cx, |reader, window, cx| {
                if !valid.load(Ordering::Acquire) || !owner.current(reader) {
                    return;
                }
                match result {
                    Ok(()) => {
                        reader.queue_vault_mutation(
                            okilum_core::Changes {
                                changed: [path].into_iter().collect(),
                                ..Default::default()
                            },
                            cx,
                        );
                        reader_toast::transient("Property change undone", window, cx);
                    }
                    Err(error) => {
                        reader_toast::error(
                            format!("Cannot undo property change: {error}"),
                            window,
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}
