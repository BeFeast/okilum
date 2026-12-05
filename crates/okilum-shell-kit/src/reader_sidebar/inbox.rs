//! Local, revision-bound Inbox removals. Inventory remains the source of pending items.
use super::{birth_time, compute_inbox, identity::Identity, now, InboxItem, INBOX_WINDOW_SECS};
use anyhow::{ensure, Context as _, Result};
use gpui::{prelude::*, App, Global};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::notification::Notification;
use gpui_component::Sizable as _;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::Mutex,
};
use uuid::Uuid;

/// All windows for the vault refresh from the committed store.
pub struct Changed(pub PathBuf);
impl Global for Changed {}

#[derive(Clone, Serialize, Deserialize)]
pub struct Removal {
    id: Uuid,
    at: u64,
    identity: Identity,
}

type Removals = BTreeMap<String, Removal>;

pub fn inventory(
    vault: &okilum_core::Vault,
    first_seen: &mut BTreeMap<String, u64>,
    baseline: bool,
    sidebar: Option<&Path>,
) -> Vec<InboxItem> {
    let mut items = compute_inbox(vault, first_seen, baseline, now(), |rel| {
        birth_time(&vault.root, rel)
    });
    let removals = sidebar
        .and_then(|path| load(&store_path(path)).ok())
        .unwrap_or_default();
    items.retain_mut(|item| {
        item.identity = Identity::metadata(&vault.root.join(&item.path), true);
        removals
            .get(&item.path)
            .is_none_or(|removal| item.identity.as_ref() != Some(&removal.identity))
    });
    items
}

pub fn remove(sidebar: &Path, root: &Path, item: &InboxItem) -> Result<Removal> {
    let changed = "The note changed. Open it from Inbox again.";
    let observed = Identity::metadata(&root.join(&item.path), true).context(changed)?;
    ensure!(item.identity.as_ref() == Some(&observed), "{changed}");
    let removal = Removal {
        id: Uuid::new_v4(),
        at: now(),
        identity: observed,
    };
    edit(sidebar, |removals| {
        if let Some(existing) = removals
            .get(&item.path)
            .filter(|old| old.identity == removal.identity)
        {
            return existing.clone();
        }
        removals.insert(item.path.clone(), removal.clone());
        removal
    })
}

pub fn undo(sidebar: &Path, note: &str, removal: &Removal) -> Result<()> {
    edit(sidebar, |removals| {
        if removals
            .get(note)
            .is_some_and(|saved| saved.id == removal.id)
        {
            removals.remove(note);
        }
    })
}

fn store_path(sidebar: &Path) -> PathBuf {
    sidebar.with_extension("inbox.json")
}

fn load(path: &Path) -> Result<Removals> {
    match fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(Removals::new()),
        Err(error) => Err(error.into()),
    }
}

fn edit<T>(sidebar: &Path, update: impl FnOnce(&mut Removals) -> T) -> Result<T> {
    static LOCK: Mutex<()> = Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(|error| error.into_inner());
    let path = store_path(sidebar);
    let mut removals = load(&path)?;
    let now = now();
    removals.retain(|_, removal| now.saturating_sub(removal.at) <= INBOX_WINDOW_SECS);
    let result = update(&mut removals);
    let parent = path.parent().expect("sidebar state has a parent");
    fs::create_dir_all(parent)?;
    let temp = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(temp.as_file(), &removals)?;
    temp.persist(path)?;
    Ok(result)
}

pub fn remove_button(
    on_click: impl Fn(&gpui::ClickEvent, &mut gpui::Window, &mut App) + 'static,
) -> impl IntoElement {
    gpui_component::h_flex().px_4().justify_end().child(
        Button::new("remove-from-inbox")
            .ghost()
            .small()
            .label("Remove from Inbox")
            .on_click(on_click),
    )
}

pub fn removed_notice(
    on_undo: impl Fn(&gpui::ClickEvent, &mut gpui::Window, &mut App) + Clone + 'static,
) -> Notification {
    Notification::new()
        .message("Removed from Inbox")
        .action(move |_, _, cx| {
            let notice = cx.weak_entity();
            let on_undo = on_undo.clone();
            Button::new("undo-inbox-removal")
                .small()
                .label("Undo")
                .on_click(move |event, window, cx| {
                    let _ = notice.update(cx, |notice, cx| notice.dismiss(window, cx));
                    on_undo(event, window, cx);
                })
        })
}
