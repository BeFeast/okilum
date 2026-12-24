use super::*;
use anyhow::{Context as _, Result};
use okilum_draft_shortcut::{
    native_key, persist, probe, request, set_service, HotKey, Request, ServiceStatus,
};
use std::{cell::OnceCell, sync::OnceLock, time::Duration};

static OPEN: OnceLock<async_channel::Sender<Option<String>>> = OnceLock::new();

thread_local! {
    static LOCAL: OnceCell<HotKey> = const { OnceCell::new() };
}

gpui::actions!(okilum, [NewDraftWindow]);

pub(super) fn install(
    sender: async_channel::Sender<Option<String>>,
    session: Option<PathBuf>,
    cx: &mut App,
) {
    let _ = OPEN.set(sender);
    cx.on_action(move |_: &NewDraftWindow, cx| {
        super::open(session.clone(), None, cx);
    });
    after_first_frame::run_once(after_first_frame::Moment::FirstFrame, cx, |cx| {
        cx.set_dock_menu(vec![gpui::MenuItem::action("New draft", NewDraftWindow)]);
    });
}

fn local(key: Option<okilum_draft_shortcut::Key>) -> Result<()> {
    LOCAL.with(|local| {
        if let Some(hotkey) = local.get() {
            return hotkey.set(key);
        }
        if key.is_none() {
            return Ok(());
        }
        let mtm = objc2::MainThreadMarker::new()
            .context("Shortcut registration must run on the main thread")?;
        let hotkey = HotKey::install(mtm, || {
            if let Some(sender) = OPEN.get() {
                let _ = sender.try_send(None);
            }
        })?;
        hotkey.set(key)?;
        let _ = local.set(hotkey);
        Ok(())
    })
}

fn key(preference: &Preference) -> Option<okilum_draft_shortcut::Key> {
    preference
        .enabled
        .then_some(preference.native_key)
        .flatten()
}

fn prepared(mut preference: Preference) -> Result<Preference> {
    let shortcut = Shortcut::parse(&preference.combination)?;
    preference.native_key = preference.enabled.then(|| {
        native_key(
            shortcut.key,
            shortcut.control,
            shortcut.alt,
            shortcut.shift,
            shortcut.super_key,
        )
    });
    Ok(preference)
}

/// Probe the agent and register the key; runs after the first frame (#3814).
pub(super) fn start(cx: &mut App) {
    let state = cx.global::<State>();
    // Settings may have changed it since launch.
    let preference = state.preference.clone();
    let managed = state.macos.managed;
    if state.error.is_none() && (preference.enabled || managed) {
        apply(preference, false, cx);
    }
    if !managed {
        return;
    }
    cx.spawn(async move |cx| loop {
        cx.background_executor().timer(Duration::from_secs(3)).await;
        let check = cx.update(|cx| {
            let state = cx.global::<State>();
            (state.preference.enabled && !state.busy && !state.macos.uninstalling)
                .then(|| state.path.clone())
        });
        let Some(path) = check else { continue };
        let probe = cx
            .background_executor()
            .spawn(async move { probe(&path) })
            .await;
        cx.update(|cx| {
            let state = cx.global::<State>();
            if !state.preference.enabled || state.busy || state.macos.uninstalling {
                return;
            }
            if let Ok((service, remote)) = probe {
                let remote_active = remote == Some(true);
                if state.macos.agent_has_key != remote_active
                    || (remote.is_some() && !remote_active)
                    || service != state.macos.service
                {
                    update(state.preference.clone(), false, false, cx);
                }
            }
        });
    })
    .detach();
}

pub(super) fn apply(next: Preference, user_change: bool, cx: &mut App) {
    update(next, user_change, true, cx);
}

fn update(next: Preference, user_change: bool, register: bool, cx: &mut App) {
    let state = cx.global_mut::<State>();
    if state.busy || state.macos.uninstalling {
        return;
    }
    let next = match prepared(next) {
        Ok(next) => next,
        Err(error) => {
            state.error = Some(error.to_string());
            return;
        }
    };
    let previous = state.preference.clone();
    let path = state.path.clone();
    let managed = state.macos.managed;
    state.busy = true;
    if register {
        state.error = None;
    }
    cx.spawn(async move |cx| {
        let mut result = Ok(());
        let mut applied = previous.clone();
        let mut service = ServiceStatus::Unavailable;
        let mut remote_active = false;

        let remote = if managed && next.enabled {
            let path = path.clone();
            match cx
                .background_executor()
                .spawn(async move { probe(&path) })
                .await
            {
                Ok((status, remote)) => {
                    service = status;
                    remote
                }
                Err(error) => {
                    result = Err(error);
                    None
                }
            }
        } else {
            None
        };

        if let Some(active) = remote {
            remote_active = active;
            result = cx.update(|_| local(None));
            if result.is_ok() {
                let target = path.clone();
                let preference = next.clone();
                let response = cx
                    .background_executor()
                    .spawn(async move {
                        let outcome = okilum_draft_shortcut::load(&target).and_then(|previous| {
                            request(
                                &target,
                                Request::Apply {
                                    previous,
                                    next: preference,
                                },
                            )
                        });
                        let saved = okilum_draft_shortcut::load(&target);
                        (outcome, saved)
                    })
                    .await;
                match response {
                    (Ok(Some(_)), _) => {
                        applied = next.clone();
                        remote_active = true;
                    }
                    (outcome, saved) => {
                        // If the agent committed before its reply was lost, retain
                        // the saved setting and let the next probe refresh ownership.
                        if let Ok(saved) = saved {
                            applied = saved;
                        }
                        result = outcome.and_then(|_| anyhow::bail!("Shortcut agent disconnected"));
                        if !remote_active {
                            let _ = cx.update(|_| local(key(&applied)));
                        }
                    }
                }
            }
        } else {
            let should_save =
                user_change || (next.enabled && previous.native_key != next.native_key);
            let local_result = cx.update(|_| {
                let fallback = LOCAL.with(|local| local.get().and_then(HotKey::key));
                local(key(&next))?;
                if should_save {
                    if let Err(error) = persist(&path, &next) {
                        local(fallback)?;
                        return Err(error);
                    }
                }
                Ok(())
            });
            if local_result.is_ok() {
                applied = next.clone();
                if managed && (register || !applied.enabled) {
                    let path = path.clone();
                    match cx
                        .background_executor()
                        .spawn(async move {
                            if !next.enabled {
                                // Release the agent's exclusive key first, so a
                                // failed unregister cannot leave it held while
                                // Settings shows the shortcut off.
                                let _ = okilum_draft_shortcut::load(&path).and_then(|previous| {
                                    request(
                                        &path,
                                        Request::Apply {
                                            previous,
                                            next: next.clone(),
                                        },
                                    )
                                });
                            }
                            set_service(Some(next.enabled))
                        })
                        .await
                    {
                        Ok(status) => service = status,
                        Err(error) => result = Err(error),
                    }
                }
            }
            result = result.and(local_result);
        }

        // A polling recovery must not erase the reason a previous edit failed.
        cx.update(|cx| {
            let state = cx.global_mut::<State>();
            state.preference = applied;
            state.macos.service = service;
            state.macos.agent_has_key = remote_active;
            state.macos.local_has_key =
                LOCAL.with(|local| local.get().is_some_and(|hotkey| hotkey.key().is_some()));
            state.busy = false;
            if let Err(error) = result {
                state.error = Some(format!("{error:#}"));
            }
        });
    })
    .detach();
}

// Uninstall keeps the bundle present until its service is unregistered.
// No Settings change or approval poll can start once this guard is set.
pub(crate) fn begin_uninstall(cx: &mut App) -> Result<Option<PathBuf>> {
    let Some(state) = cx.try_global::<State>() else {
        return Ok(None);
    };
    anyhow::ensure!(
        !state.busy,
        "Wait for the New draft shortcut update to finish, then retry."
    );
    local(None)?;
    let state = cx.global_mut::<State>();
    state.macos.uninstalling = true;
    Ok(state.macos.managed.then(|| state.path.clone()))
}

pub(crate) fn cancel_uninstall(cx: &mut App) {
    if cx.has_global::<State>() {
        let state = cx.global_mut::<State>();
        state.macos.uninstalling = false;
        apply(state.preference.clone(), true, cx);
    }
}
