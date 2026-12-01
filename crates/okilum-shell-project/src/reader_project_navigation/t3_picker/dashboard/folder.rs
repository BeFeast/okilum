//! «Create project folder» on the dashboard of a T3 project without a folder
//! in the open vault (#3400). The folder goes where the vault's layout puts
//! project state; an existing folder there is linked, never written into.
//! T3 then tracks it (`project.update`, tracked folders only). One toast
//! reports the result with Undo.
use super::*;
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_component::notification::Notification;
use okilum_t3::projects::vault_folder::{self, Done, Offer, Target};
use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering};

const UNDO_LIFETIME: Duration = Duration::from_secs(10);
static NEXT_TOAST: AtomicU64 = AtomicU64::new(0);
struct FolderToast;

#[derive(Default)]
pub(super) struct Folder {
    /// The entry and chosen domain the offer was read for.
    key: Option<(String, Option<String>)>,
    offer: Option<Offer>,
    load: Option<Task<()>>,
    /// The domain (`dir`) picked in the dashboard; `None` = the default.
    chosen: Option<String>,
    busy: bool,
}

/// The active project, when it is this connection's own project and has no
/// folder in the open vault.
fn candidate<H: Host>(host: &H) -> Option<(String, okilum_t3::Project)> {
    let directory = &host.navigation().t3;
    let entry = directory.active_entry()?;
    if entry.peer.is_some()
        || entry
            .vault_folder
            .as_deref()
            .is_some_and(|folder| folder.starts_with(host.vault_root()))
    {
        return None;
    }
    Some((entry.id.clone(), directory.project_for(entry)?.clone()))
}

/// Read the offer again when the project or the chosen domain changed, or
/// (`force`) when the vault did.
pub(super) fn sync_folder<H: Host>(host: &mut H, force: bool, cx: &mut Context<H>) {
    let candidate = candidate(host);
    let root = host.vault_root().to_path_buf();
    let folder = &mut host.navigation_mut().t3.dashboard.folder;
    let Some((id, project)) = candidate else {
        folder.key = None;
        folder.offer = None;
        folder.load = None;
        return;
    };
    let key = (id, folder.chosen.clone());
    if folder.key.as_ref() == Some(&key) && !force {
        return;
    }
    if folder.key.as_ref().map(|key| &key.0) != Some(&key.0) {
        folder.offer = None;
    }
    folder.key = Some(key.clone());
    let chosen = key.1.clone();
    folder.load = Some(cx.spawn(async move |this, cx| {
        let offer = cx
            .background_executor()
            .spawn(async move {
                vault_folder::offer(
                    &root,
                    &project.title,
                    okilum_t3::projects::Kind::Code,
                    chosen.as_deref(),
                )
            })
            .await;
        let _ = this.update(cx, |host, cx| {
            let folder = &mut host.navigation_mut().t3.dashboard.folder;
            if folder.key.as_ref() == Some(&key) {
                folder.offer = offer;
                cx.notify();
            }
        });
    }));
}

/// The button, the domain choice and where the folder goes; `None` when
/// there is nothing to offer (a folder exists, another machine, no layout).
pub(super) fn render_folder_offer<H: Host>(host: &H, cx: &mut Context<H>) -> Option<AnyElement> {
    let folder = &host.navigation().t3.dashboard.folder;
    let offer = folder.offer.as_ref()?;
    let (id, _) = candidate(host)?;
    if folder.key.as_ref().map(|key| &key.0) != Some(&id) {
        return None;
    }
    let muted = cx.theme().muted_foreground;
    let row = h_flex().gap_2().flex_wrap().items_center();
    if offer.target == Target::Blocked {
        return Some(
            row.child(
                div()
                    .text_sm()
                    .text_color(muted)
                    .child(format!("{} exists and is not a folder", offer.relative)),
            )
            .into_any_element(),
        );
    }
    let weak = cx.entity().downgrade();
    let domains = offer.domains.clone();
    let current = offer.domains[offer.domain].dir.clone();
    let domain = Button::new("t3-project-folder-domain")
        .debug_selector(|| "t3-project-folder-domain".into())
        .ghost()
        .small()
        .label(offer.area().to_owned())
        .disabled(folder.busy)
        .dropdown_menu(move |mut menu, _, _| {
            for domain in &domains {
                let weak = weak.clone();
                let dir = domain.dir.clone();
                menu = menu.item(
                    PopupMenuItem::new(domain.area.clone())
                        .checked(domain.dir == current)
                        .on_click(move |_, _, cx| {
                            let _ = weak.update(cx, |host: &mut H, cx| {
                                host.navigation_mut().t3.dashboard.folder.chosen =
                                    Some(dir.clone());
                                sync_folder(host, false, cx);
                                cx.notify();
                            });
                        }),
                );
            }
            menu
        });
    let label = match offer.target {
        Target::New => "Create project folder",
        _ => "Link existing folder",
    };
    Some(
        row.child(
            Button::new("t3-project-folder")
                .debug_selector(|| "t3-project-folder".into())
                .outline()
                .small()
                .label(label)
                .loading(folder.busy)
                .disabled(folder.busy)
                .on_click(cx.listener(|host: &mut H, _, window, cx| {
                    create(host, window, cx);
                })),
        )
        .child(domain)
        .child(
            div()
                .text_sm()
                .text_color(muted)
                .child(offer.relative.clone()),
        )
        .into_any_element(),
    )
}

fn create<H: Host>(host: &mut H, window: &mut Window, cx: &mut Context<H>) {
    let Some((_, project)) = candidate(host) else {
        return;
    };
    let directory = &host.navigation().t3;
    let folder = &directory.dashboard.folder;
    let Some(offer) = folder.offer.clone().filter(|_| !folder.busy) else {
        return;
    };
    let Some((_, gateway)) = directory.gateway.clone() else {
        reader_toast::error("Connect to T3 first; nothing was created", window, cx);
        return;
    };
    let listing: Vec<_> = directory.projects.values().cloned().collect();
    let root = host.vault_root().to_path_buf();
    host.navigation_mut().t3.dashboard.folder.busy = true;
    cx.notify();
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    cx.spawn_in(window, async move |this, cx| {
        let result = cx
            .background_executor()
            .spawn({
                let (root, gateway) = (root.clone(), gateway.clone());
                async move {
                    vault_folder::apply(
                        &*gateway,
                        &root,
                        &project,
                        &offer,
                        &listing,
                        &today,
                        &move_to_trash,
                    )
                }
            })
            .await;
        let _ = this.update_in_own_window(cx, |host, window, cx| {
            if host.vault_root() != root {
                return;
            }
            host.navigation_mut().t3.dashboard.folder.busy = false;
            match result {
                Ok(done) => {
                    adopt_project(host, &done.project, cx);
                    show_result(done, gateway, root, window, cx);
                }
                Err(error) => {
                    reader_toast::error(format!("Project folder: {error:#}"), window, cx);
                }
            }
            sync_folder(host, true, cx);
            cx.notify();
        });
    })
    .detach();
}

/// Show T3's answer at once: the directory's next shell update carries the
/// same project, and a connection without updates gets no other.
fn adopt_project<H: Host>(host: &mut H, project: &okilum_t3::Project, cx: &mut Context<H>) {
    let root = host.vault_root().to_path_buf();
    let folder = okilum_t3::projects::catalog::vault_folder(&root, project);
    {
        let directory = &mut host.navigation_mut().t3;
        directory
            .projects
            .insert(project.id.clone(), project.clone());
        for entry in directory
            .entries
            .iter_mut()
            .filter(|entry| entry.peer.is_none() && linked::raw_project_id(entry) == project.id)
        {
            entry.vault_folder = folder.clone();
            entry.project.folder = folder.clone().unwrap_or_default();
        }
    }
    sync_t3_dashboard_vault(host, None, cx);
}

fn show_result<H: Host>(
    done: Done,
    gateway: Arc<dyn okilum_t3::ManagerGateway>,
    root: PathBuf,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    let message = if done.created.is_some() {
        format!("Created {}", done.relative)
    } else {
        format!("Linked {}", done.relative)
    };
    let key = (
        "t3-project-folder",
        NEXT_TOAST.fetch_add(1, Ordering::Relaxed),
    );
    let held = Rc::new(RefCell::new(Some((done, gateway))));
    let weak = cx.entity().downgrade();
    let notification = Notification::new()
        .message(message)
        .action(move |_, _, _| {
            let (held, weak, root) = (held.clone(), weak.clone(), root.clone());
            Button::new("t3-project-folder-undo")
                .debug_selector(|| "t3-project-folder-undo".into())
                .small()
                .label("Undo")
                .on_click(move |_, window, cx| {
                    // One Undo per click on the dashboard, however often it is hit.
                    if let Some((done, gateway)) = held.borrow_mut().take() {
                        let _ = weak.update(cx, |host: &mut H, cx| {
                            undo(host, done, gateway, root.clone(), window, cx)
                        });
                    }
                    window.remove_notification1::<FolderToast>(key, cx);
                })
        })
        .id1::<FolderToast>(key)
        .placement(Anchor::BottomRight)
        .py_2()
        .autohide(false);
    window.push_notification(notification, cx);
    let handle = window.window_handle();
    cx.spawn(async move |_, cx| {
        cx.background_executor().timer(UNDO_LIFETIME).await;
        let _ = cx.update_window(handle, |_, window, cx| {
            window.remove_notification1::<FolderToast>(key, cx);
        });
    })
    .detach();
}

/// Undo's only way out of the vault: the system Trash (the vault's `.trash`
/// where a drive has none), with the original path recorded. Never deletes.
fn move_to_trash(root: &std::path::Path, relative: &std::path::Path) -> anyhow::Result<()> {
    okilum_shell_platform::reader_trash_fs::move_to_trash(root, relative).map(drop)
}

fn undo<H: Host>(
    _host: &mut H,
    done: Done,
    gateway: Arc<dyn okilum_t3::ManagerGateway>,
    root: PathBuf,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    let relative = done.relative.clone();
    cx.spawn_in(window, async move |this, cx| {
        let result = cx
            .background_executor()
            .spawn({
                let root = root.clone();
                async move { vault_folder::undo(&*gateway, &root, &done, &move_to_trash) }
            })
            .await;
        let _ = this.update_in_own_window(cx, |host, window, cx| {
            match result {
                Ok(undone) => {
                    if host.vault_root() == root {
                        adopt_project(host, &undone.project, cx);
                        sync_folder(host, true, cx);
                    }
                    match undone.kept {
                        None => reader_toast::transient(
                            format!("Moved {relative} to Trash; T3 no longer tracks it"),
                            window,
                            cx,
                        ),
                        Some(kept) => reader_toast::error(
                            format!("T3 no longer tracks {relative}. Kept: {kept}"),
                            window,
                            cx,
                        ),
                    }
                }
                Err(error) => {
                    reader_toast::error(format!("Undo: {error:#}"), window, cx);
                }
            }
            cx.notify();
        });
    })
    .detach();
}
