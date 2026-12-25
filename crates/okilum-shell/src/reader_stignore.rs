//! The offer to keep Okilum's per-machine files out of Syncthing (#1248).
//!
//! A vault whose root has `.stfolder` is a Syncthing folder. When its `.stignore` lacks the
//! Okilum lines (index, safe-save temp files) Okilum offers once per launch, in a toast with one
//! button, to append a block to it. Nothing is written without that click. «Don't ask for this
//! vault» is kept in the app state (never in the vault folder, which Syncthing shares). Settings →
//! Files shows the same state and the same button. The check and the edit run off the UI thread.
use super::*;
use gpui_component::notification::Notification;
use okilum_core::syncthing_ignore::{self, Added, Status};
use std::sync::Mutex;

impl Reader {
    /// Look at the vault's `.stignore` and, when Okilum's lines are missing and the offer was not
    /// declined for this vault or shown in this launch, offer to add them.
    pub(super) fn check_stignore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_stignore(true, window, cx);
    }

    fn refresh_stignore(&mut self, offer: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.single_file || self.vault_root.as_os_str().is_empty() {
            return;
        }
        let root = self.vault_root.clone();
        cx.spawn_in(window, async move |this, cx| {
            let checked = root.clone();
            let status = cx
                .background_executor()
                .spawn(async move { syncthing_ignore::status(&checked) })
                .await;
            let _ = this.update_in_own_window(cx, |this, window, cx| {
                if this.vault_root != root {
                    return;
                }
                this.stignore = Some((root, status));
                cx.notify();
                if offer {
                    this.offer_stignore(window, cx);
                }
            });
        })
        .detach();
    }

    fn offer_stignore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The decline lives with the sidebar state of this root, which may not be loaded yet.
        self.load_sidebar_state(cx);
        let Some((root, Status::Missing(_))) = self.stignore.clone() else {
            return;
        };
        if self.single_file || self.sidebar.stignore_declined || !self.stignore_offered.insert(root)
        {
            return;
        }
        let reader = cx.weak_entity();
        // The buttons close the toast they sit in; its key is known only after it is pushed.
        let key: Arc<Mutex<Option<reader_toast::ToastKey>>> = Arc::new(Mutex::new(None));
        let shown = key.clone();
        let pushed = reader_toast::push(
            Notification::new()
                .message(
                    "This vault is a Syncthing folder. Add Okilum's index and temporary files \
                     to .stignore so they are not shared with your other devices.",
                )
                .content(move |_, _, _| {
                    let close = |key: &Arc<Mutex<Option<reader_toast::ToastKey>>>,
                                 window: &mut Window,
                                 cx: &mut App| {
                        if let Some(key) = key.lock().ok().and_then(|key| *key) {
                            reader_toast::remove(key, window, cx);
                        }
                    };
                    h_flex()
                        .gap_2()
                        .child({
                            let (reader, key) = (reader.clone(), shown.clone());
                            Button::new("stignore-add")
                                .debug_selector(|| "stignore-add".into())
                                .small()
                                .label("Add to .stignore")
                                .on_click(move |_, window, cx| {
                                    close(&key, window, cx);
                                    let _ = reader
                                        .update(cx, |this, cx| this.add_stignore_block(window, cx));
                                })
                        })
                        .child({
                            let (reader, key) = (reader.clone(), shown.clone());
                            Button::new("stignore-decline")
                                .debug_selector(|| "stignore-decline".into())
                                .small()
                                .ghost()
                                .label("Don't ask for this vault")
                                .on_click(move |_, window, cx| {
                                    close(&key, window, cx);
                                    let _ = reader.update(cx, |this, cx| this.decline_stignore(cx));
                                })
                        })
                        .into_any_element()
                }),
            Some(Duration::from_secs(20)),
            window,
            cx,
        );
        // A statement of its own: the guard must be gone before `key` is.
        let _ = key.lock().map(|mut slot| *slot = Some(pushed));
    }

    /// Append the Okilum block to `.stignore` (the click on «Add to .stignore»), off the UI thread.
    pub(super) fn add_stignore_block(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.stignore_busy || self.single_file {
            return;
        }
        self.stignore_busy = true;
        cx.notify();
        let root = self.vault_root.clone();
        cx.spawn_in(window, async move |this, cx| {
            let target = root.clone();
            let added = cx
                .background_executor()
                .spawn(async move { syncthing_ignore::add_block(&target) })
                .await;
            let _ = this.update_in_own_window(cx, |this, window, cx| {
                this.stignore_busy = false;
                match added {
                    Ok(Added::Appended(_)) => {
                        reader_toast::transient("Added Okilum's lines to .stignore", window, cx)
                    }
                    Ok(Added::AlreadyCovered) => {}
                    Err(error) => reader_toast::error(
                        format!("Could not update .stignore: {error:#}"),
                        window,
                        cx,
                    ),
                }
                // Whatever happened, the state shown comes from the file.
                if this.vault_root == root {
                    this.refresh_stignore(false, window, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// «Don't ask for this vault»: remembered with the vault's other per-root state.
    pub(super) fn decline_stignore(&mut self, cx: &mut Context<Self>) {
        self.load_sidebar_state(cx);
        self.sidebar.stignore_declined = true;
        self.save_sidebar(cx);
        cx.notify();
    }

    /// Ask again at the next launch (Settings → Vault).
    fn undo_decline_stignore(&mut self, cx: &mut Context<Self>) {
        self.load_sidebar_state(cx);
        self.sidebar.stignore_declined = false;
        self.sidebar
            .chose(reader_sidebar::recovery::Choice::Stignore, "");
        self.save_sidebar(cx);
        cx.notify();
    }
}

/// The «Syncthing» row of Settings → Vault: nothing for a vault that is not a Syncthing folder.
pub(super) fn settings_row(reader: &Entity<Reader>, cx: &App) -> Option<AnyElement> {
    let this = reader.read(cx);
    let (root, status) = this.stignore.as_ref()?;
    if *root != this.vault_root || this.single_file {
        return None;
    }
    let weak = reader.downgrade();
    let again = weak.clone();
    okilum_shell_kit::reader_stignore_ui::render_settings_row(
        status,
        this.sidebar.stignore_declined,
        this.stignore_busy,
        Rc::new(move |window, cx| {
            let _ = weak.update(cx, |this, cx| this.add_stignore_block(window, cx));
        }),
        Rc::new(move |cx| {
            let _ = again.update(cx, |this, cx| this.undo_decline_stignore(cx));
        }),
        cx,
    )
}
