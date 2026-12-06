use super::*;
use okilum_t3::projects::portfolio::ManagerBindingEdit;

pub(super) fn controls<H: Host>(
    host: &H,
    entry: &T3Entry,
    cx: &mut Context<H>,
) -> Option<AnyElement> {
    let directory = &host.navigation().t3;
    if portfolio::is_folder_entry(&entry.id)
        || directory.portfolio.is_none()
        || directory.gateway.is_none()
        || host.session_directory().is_none()
        || !matches!(directory.manager_for(entry), ManagerMatch::None)
        || directory.error.is_some()
        || directory.thread_error(entry).is_some()
    {
        return None;
    }
    let busy = directory.dashboard.manager_binding_busy;
    let mut candidates = directory
        .threads_for(entry)
        .filter(|thread| thread.archived_at.is_none() && thread.deleted_at.is_none())
        .collect::<Vec<_>>();
    candidates.sort_by(|a, b| {
        b.is_pinned()
            .cmp(&a.is_pinned())
            .then_with(|| b.updated_at.cmp(&a.updated_at))
            .then_with(|| a.id.cmp(&b.id))
    });
    let choose = directory.dashboard.manager_choice;
    Some(
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        Button::new("choose-existing-manager")
                            .small()
                            .outline()
                            .disabled(busy || candidates.is_empty())
                            .label(if choose {
                                "Cancel"
                            } else {
                                "Choose existing thread"
                            })
                            .on_click(cx.listener(|host: &mut H, _, _, cx| {
                                let dashboard = &mut host.navigation_mut().t3.dashboard;
                                dashboard.manager_choice = !dashboard.manager_choice;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("create-manager-thread")
                            .small()
                            .outline()
                            .disabled(busy)
                            .label("Create manager thread")
                            .on_click(cx.listener(|host: &mut H, _, _, cx| bind(host, None, cx))),
                    ),
            )
            .when(busy, |view| {
                view.child(div().text_sm().child("Saving manager binding…"))
            })
            .when_some(
                directory.dashboard.manager_binding_error.clone(),
                |view, error| view.child(div().text_sm().child(error)),
            )
            .when(choose, |view| {
                view.child(
                    div()
                        .id("manager-thread-choices")
                        .overflow_y_scroll()
                        .max_h(px(250.))
                        .children(candidates.into_iter().map(|thread| {
                            let id = thread.id.clone();
                            let label = format!("{} · {}", thread.title, thread.id);
                            Button::new(SharedString::from(format!("bind-manager-{id}")))
                                .small()
                                .ghost()
                                .disabled(busy)
                                .label(label)
                                .on_click(cx.listener(move |host: &mut H, _, _, cx| {
                                    bind(host, Some(id.clone()), cx);
                                }))
                        })),
                )
            })
            .into_any_element(),
    )
}

fn bind<H: Host>(host: &mut H, selection: Option<String>, cx: &mut Context<H>) {
    let directory = &host.navigation().t3;
    let (Some(entry), Some(state), Some((_, gateway)), Some(origin)) = (
        directory.active_entry(),
        host.session_directory(),
        &directory.gateway,
        &directory.origin,
    ) else {
        return;
    };
    if portfolio::is_folder_entry(&entry.id)
        || directory.portfolio.is_none()
        || directory.dashboard.manager_binding_busy
        || !matches!(directory.manager_for(entry), ManagerMatch::None)
        || directory.error.is_some()
        || directory.thread_error(entry).is_some()
    {
        return;
    }
    let Some(environment) = entry.peer.as_ref().or(directory.identity.as_ref()) else {
        return;
    };
    let project = linked::raw_project_id(entry).to_owned();
    if selection.as_ref().is_some_and(|id| {
        !directory.threads_for(entry).any(|thread| {
            thread.id == *id && thread.archived_at.is_none() && thread.deleted_at.is_none()
        })
    }) {
        return;
    }
    let origin = origin.clone();
    let environment = environment.environment_id.clone();
    let peer = entry.peer.as_ref().map(|peer| peer.environment_id.clone());
    let entry = entry.clone();
    let vault = host.vault_root().to_path_buf();
    let state = state.to_path_buf();
    let gateway = gateway.clone();
    let generation = host.navigation().generation;
    let dashboard = &mut host.navigation_mut().t3.dashboard;
    dashboard.manager_binding_busy = true;
    dashboard.manager_binding_error = None;
    cx.spawn(async move |host, cx| {
        let bind_vault = vault.clone();
        let result = cx
            .background_executor()
            .spawn(async move {
                if let Some(folder) = &entry.vault_folder {
                    anyhow::ensure!(
                        catalog::ManagerBinding::read(folder)?.is_none(),
                        "The project manifest now binds a manager. Reload before making changes."
                    );
                }
                let edit = ManagerBindingEdit::open(&bind_vault, &entry, &environment, &project)?;
                match selection {
                    Some(id) => {
                        gateway.verify_manager_target(peer.as_deref(), &project, &id)?;
                        edit.save(&state, &id)
                    }
                    None => edit.create(&state, &*gateway, &origin),
                }
            })
            .await;
        let _ = host.update(cx, |host, cx| {
            if host.vault_root() != vault {
                return;
            }
            let navigation = host.navigation_mut();
            let active = navigation.generation == generation;
            match result {
                Ok(portfolio) => {
                    navigation.t3.portfolio = Some(portfolio);
                    if active {
                        navigation.t3.dashboard.manager_binding_busy = false;
                        navigation.t3.dashboard.manager_choice = false;
                    }
                    navigation.t3.retry_linked();
                    super::super::refresh_t3_picker(host, cx);
                }
                Err(error) if active => {
                    navigation.t3.dashboard.manager_binding_busy = false;
                    navigation.t3.dashboard.manager_binding_error = Some(format!("{error:#}"));
                    super::super::load_portfolio(host, cx);
                    cx.notify();
                }
                Err(_) => {}
            }
        });
    })
    .detach();
    cx.notify();
}
