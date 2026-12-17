//! Local capture composer and explicit menu entrypoint; all draft/save IO is serial
//! on the background executor. No reader or Brain protocol is extended.
use super::*;
use gpui_component::{menu::PopupMenuItem, WindowExt as _};
use okilum_shell_platform::reader_capture::{
    composer::{self, CaptureClosed, CaptureHost, EntryKey},
    namespace::{Binding, PreparedNamespace, Snapshot},
};
use std::{cell::RefCell, collections::HashMap, rc::Rc};
#[cfg(all(feature = "reader-test-support", not(test)))]
pub mod fixture;

pub(crate) use composer::CaptureComposer;

// A non-owning singleton index, not a second owner/controller. The sole composer
// retains its own entity/tasks until its durable CaptureClosed event.
thread_local! { static ENTRIES: RefCell<HashMap<EntryKey, EntrySlot>> = RefCell::new(HashMap::new()); }
struct EntrySlot {
    reader: WeakEntity<Reader>,
    snapshot: Snapshot,
    generation: String,
    composer: Option<WeakEntity<CaptureComposer>>,
    task: Option<Task<()>>,
}
fn binding(reader: &Reader) -> Binding {
    let mut indexes: Vec<PathBuf> = reader.index_dir.iter().cloned().collect();
    if let Some(lease) = &reader.cache_lease {
        indexes.push(lease.path.clone());
    }
    Binding {
        root: reader.vault_root.clone(),
        vault_root: reader.vault.root.clone(),
        session: reader.session_directory.clone(),
        indexes,
        single_file: reader.single_file,
        ready: !reader.loading.as_ref().is_some_and(|load| load.active)
            && !reader.incremental_initializing
            && reader
                .cache_lease
                .as_ref()
                .is_none_or(|lease| lease.root == reader.vault_root),
    }
}
fn current(reader: &WeakEntity<Reader>, snapshot: &Snapshot, cx: &App) -> anyhow::Result<()> {
    let entity = reader
        .upgrade()
        .ok_or_else(|| anyhow::anyhow!("The captured Reader was closed"))?;
    snapshot.matches(&binding(entity.read(cx)))
}
fn notice(error: impl std::fmt::Display, window: &mut Window, cx: &mut App) {
    reader_toast::transient(format!("Quick capture unavailable: {error}"), window, cx);
}

fn capture_host(owner: WeakEntity<Reader>) -> CaptureHost {
    let is_bound_owner = owner.clone();
    let check_owner = owner.clone();
    let register_owner = owner.clone();
    let open_owner = owner;
    CaptureHost {
        is_bound: Rc::new(move |root, cx| {
            is_bound_owner
                .upgrade()
                .is_some_and(|reader| reader.read(cx).vault_root == root)
        }),
        check_snapshot: Rc::new(move |snapshot, cx| current(&check_owner, snapshot, cx)),
        register_created: Rc::new(move |root, relative, cx| {
            let _ = register_owner.update(cx, |reader, cx| {
                if reader.vault_root == root {
                    Arc::make_mut(&mut reader.vault).register_created_note(relative);
                    reader
                        .tree
                        .entry_created(relative, okilum_core::vault::EntryKind::Markdown);
                    reader.queue_vault_mutation(
                        okilum_core::Changes {
                            changed: std::collections::BTreeSet::from([relative.to_owned()]),
                            ..Default::default()
                        },
                        cx,
                    );
                    cx.notify();
                }
            });
        }),
        open_saved: Rc::new(move |root, relative, window, cx| {
            match open_owner.update(cx, |reader, cx| {
                if reader.vault_root != root {
                    return Err(anyhow::anyhow!("The owning Reader has switched vaults. Reopen the capture vault to open this note."));
                }
                reader.open_note(relative, None, window, cx);
                Ok(())
            }) {
                Ok(Ok(())) => Ok(()),
                Ok(Err(error)) => Err(error.to_string()),
                Err(_) => Err("The owning Reader was closed. Your saved capture remains in its vault.".into()),
            }
        }),
        remove_entry: Rc::new(|key| {
            ENTRIES.with(|entries| {
                entries.borrow_mut().remove(key);
            });
        }),
    }
}

/// Parent's only menu hook. Snapshot the actual Reader/root/session at MENU OPEN.
/// Namespace provisioning and composer publication require the explicit click.
pub(crate) fn menu_item(
    reader: WeakEntity<Reader>,
    captured_root: PathBuf,
    cx: &App,
) -> PopupMenuItem {
    let snapshot = reader
        .upgrade()
        .ok_or_else(|| anyhow::anyhow!("The captured Reader was closed"))
        .and_then(|entity| Snapshot::capture(captured_root, &binding(entity.read(cx))))
        .map_err(|error| format!("{error:#}"));
    PopupMenuItem::new("Quick capture…").on_click(move |_, window, cx| {
        let snapshot = match &snapshot {
            Ok(snapshot) => snapshot.clone(),
            Err(error) => {
                notice(error, window, cx);
                return;
            }
        };
        if let Err(error) = current(&reader, &snapshot, cx) {
            notice(error, window, cx);
            return;
        }
        let key = (window.window_handle().window_id(), snapshot.root.clone());
        let retained = ENTRIES.with(|entries| {
            let entries = entries.borrow();
            let Some(slot) = entries.get(&key) else {
                return Ok(None);
            };
            anyhow::ensure!(
                slot.reader.entity_id() == reader.entity_id() && slot.snapshot == snapshot,
                "A capture is retained for an earlier Reader/session; it will not be retargeted"
            );
            anyhow::ensure!(
                slot.task.is_none(),
                "Namespace preparation is already running for this window/vault"
            );
            Ok(slot.composer.as_ref().and_then(|view| view.upgrade()))
        });
        let retained: Option<Entity<CaptureComposer>> = match retained {
            Ok(view) => view,
            Err(error) => {
                notice(error, window, cx);
                return;
            }
        };
        if window.has_active_dialog(cx) {
            if let Some(view) = &retained {
                let state = view.read(cx);
                if state.entry_visible.get() && state.entry_focus.contains_focused(window, cx) {
                    Focusable::focus_handle(state.text.read(cx), cx).focus(window, cx);
                    return;
                }
            }
            notice(
                "Close the current dialog first; any existing capture remains retained",
                window,
                cx,
            );
            return;
        }
        let generation = uuid::Uuid::new_v4().to_string();
        ENTRIES.with(|entries| {
            entries.borrow_mut().insert(
                key.clone(),
                EntrySlot {
                    reader: reader.clone(),
                    snapshot: snapshot.clone(),
                    generation: generation.clone(),
                    composer: retained.as_ref().map(Entity::downgrade),
                    task: None,
                },
            );
        });
        let source = snapshot.clone();
        let existing_namespace = retained
            .as_ref()
            .and_then(|view| view.read(cx).entry_namespace.clone());
        let work = cx.background_executor().spawn(async move {
            if let Some(namespace) = existing_namespace {
                namespace.validate()?;
                Ok(namespace)
            } else {
                source.prepare().map(Arc::new)
            }
        });
        let asking_window = window.window_handle();
        let task_key = key.clone();
        let owner = reader.clone();
        let token = generation.clone();
        let task = cx.spawn(async move |cx| {
            let result: anyhow::Result<Arc<PreparedNamespace>> = work.await;
            #[cfg(all(feature = "reader-test-support", not(test)))]
            let test_done = fixture::pause_prepared(
                &snapshot.root,
                result.as_ref().err().map(|error| format!("{error:#}")),
            )
            .await;
            let delivered = asking_window.update(cx, |_, window, cx| {
                let task = ENTRIES.with(|entries| {
                    let mut entries = entries.borrow_mut();
                    let slot = entries.get_mut(&task_key)?;
                    if slot.generation != token {
                        return None;
                    }
                    slot.task.take()
                });
                let Some(task) = task else {
                    notice(
                        "Preparation completion is stale; retained capture was not replaced",
                        window,
                        cx,
                    );
                    return;
                };
                let prepared = match result.and_then(|prepared| {
                    current(&owner, &snapshot, cx)?;
                    anyhow::ensure!(
                        prepared.root.as_os_str() == snapshot.root.as_os_str()
                            && prepared.session.as_os_str() == snapshot.session.as_os_str(),
                        "Prepared namespace differs from captured session"
                    );
                    Ok(prepared)
                }) {
                    Ok(prepared) => prepared,
                    Err(error) => {
                        if retained.is_none() {
                            ENTRIES.with(|entries| {
                                entries.borrow_mut().remove(&task_key);
                            });
                        }
                        task.detach();
                        notice(error, window, cx);
                        return;
                    }
                };
                let view = retained.unwrap_or_else(|| {
                    cx.new(|cx| {
                        CaptureComposer::new(
                            capture_host(owner.clone()),
                            prepared.root.clone(),
                            prepared.drafts.clone(),
                            prepared.records.clone(),
                            window,
                            cx,
                        )
                    })
                });
                view.update(cx, |this, cx| {
                    this.entry_snapshot = Some(snapshot.clone());
                    this.entry_namespace = Some(prepared);
                    this.entry_key = Some(task_key.clone());
                    this.entry_task = Some(task);
                    this.entry_retained = Some(cx.entity());
                    if this.entry_closed.is_none() {
                        this.entry_closed = Some(cx.subscribe_in(
                            &cx.entity(),
                            window,
                            |this, _, _: &CaptureClosed, window, cx| {
                                this.entry_close_ready = true;
                                this.finish_entry_close(window, cx);
                            },
                        ));
                    }
                });
                ENTRIES.with(|entries| {
                    if let Some(slot) = entries.borrow_mut().get_mut(&task_key) {
                        slot.composer = Some(view.downgrade());
                    }
                });
                composer::show_composer(
                    view,
                    |message, window, cx| notice(message, window, cx),
                    window,
                    cx,
                );
            });
            #[cfg(all(feature = "reader-test-support", not(test)))]
            if let Some(done) = test_done {
                let _ = done.send(());
            }
            if delivered.is_err() {
                ENTRIES.with(|entries| {
                    let mut entries = entries.borrow_mut();
                    if let Some(slot) = entries.get_mut(&task_key) {
                        if slot.generation == token {
                            if let Some(task) = slot.task.take() {
                                task.detach();
                            }
                            if slot.composer.is_none() {
                                entries.remove(&task_key);
                            }
                        }
                    }
                });
            }
        });
        ENTRIES.with(|entries| {
            if let Some(slot) = entries.borrow_mut().get_mut(&key) {
                if slot.generation == generation {
                    slot.task = Some(task);
                }
            }
        });
    })
}
