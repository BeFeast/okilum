#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
fn main() -> anyhow::Result<()> {
    use objc2::{rc::autoreleasepool, MainThreadMarker};
    use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
    use okilum_draft_shortcut::{bundle_of, listen, load, serve};
    use std::path::PathBuf;

    autoreleasepool(|_| {
        let state = std::env::var_os("HOME")
            .map(|home| PathBuf::from(home).join("Library/Application Support/com.befeast.okilum"))
            .filter(|state| state.is_absolute())
            .ok_or_else(|| anyhow::anyhow!("Reader state directory is unavailable"))?;
        let path = state.join("draft-shortcut.json");
        if !load(&path)?.enabled {
            return Ok(());
        }
        let bundle = bundle_of(&std::env::current_exe()?)
            .ok_or_else(|| anyhow::anyhow!("Shortcut agent is outside its Okilum app bundle"))?;
        // An agent of another Okilum.app location may still hold the lock
        // until the app retires it; stop waiting once ours is moved or off.
        let Some((lock, listener)) = listen(&path, || {
            bundle.exists() && load(&path).is_ok_and(|pref| pref.enabled)
        })?
        else {
            return Ok(());
        };
        let mtm = MainThreadMarker::new().expect("agent starts on the main thread");
        let app = NSApplication::sharedApplication(mtm);
        anyhow::ensure!(
            app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited),
            "Could not initialize the background shortcut agent"
        );
        agent::install(mtm, path.clone(), bundle.clone())?;
        agent::retry_initial_binding();
        std::thread::spawn(move || serve(listener, path, agent::configure, agent::state));
        // A moved or deleted bundle cannot be launched any more. Exit
        // successfully so launchd does not restart this copy and the agent
        // of the new location can take the lock and the hot key.
        std::thread::spawn(move || loop {
            std::thread::sleep(std::time::Duration::from_secs(2));
            if !bundle.exists() {
                std::process::exit(0);
            }
        });
        app.run();
        drop(lock);
        Ok(())
    })
}

#[cfg(target_os = "macos")]
mod agent {
    use anyhow::{Context, Result};
    use objc2::MainThreadMarker;
    use okilum_draft_shortcut::{load, persist, AgentState, HotKey, Preference};
    use std::{
        cell::OnceCell,
        path::{Path, PathBuf},
        process::{Command, Stdio},
    };

    struct Agent {
        path: PathBuf,
        bundle: PathBuf,
        hotkey: HotKey,
        launch: std::sync::mpsc::SyncSender<()>,
    }

    thread_local! {
        static AGENT: OnceCell<Agent> = const { OnceCell::new() };
    }

    pub fn install(mtm: MainThreadMarker, path: PathBuf, bundle: PathBuf) -> Result<()> {
        let hotkey = HotKey::install(mtm, open_draft)?;
        let preference = load(&path)?;
        // The UI may still hold the key until it connects and hands it off.
        if let Err(error) = hotkey.set(
            preference
                .enabled
                .then_some(preference.native_key)
                .flatten(),
        ) {
            eprintln!("New draft shortcut agent: {error:#}");
        }
        let (launch, presses) = std::sync::mpsc::sync_channel(8);
        let app = bundle.clone();
        let preference_path = path.clone();
        std::thread::spawn(move || {
            while presses.recv().is_ok() {
                if !load(&preference_path).is_ok_and(|pref| pref.enabled) {
                    continue;
                }
                // LaunchServices always delivers --args to a fresh process
                // with -n. Okilum's existing single-instance route delivers
                // the draft to a running UI, including during startup or Quit.
                let result = Command::new("/usr/bin/open")
                    .args(["-n", "-a"])
                    .arg(&app)
                    .args(["--args", "--new-draft"])
                    .stdin(Stdio::null())
                    .status();
                if !result.is_ok_and(|status| status.success()) {
                    eprintln!("New draft shortcut agent could not open {}", app.display());
                }
            }
        });
        AGENT.with(|agent| {
            agent
                .set(Agent {
                    path,
                    bundle,
                    hotkey,
                    launch,
                })
                .map_err(|_| anyhow::anyhow!("Shortcut agent already initialized"))
        })
    }

    pub fn retry_initial_binding() {
        if active() {
            return;
        }
        std::thread::spawn(|| loop {
            std::thread::sleep(std::time::Duration::from_secs(1));
            let (send, receive) = std::sync::mpsc::channel();
            dispatch2::DispatchQueue::main().exec_sync(move || {
                let done = AGENT.with(|agent| {
                    let Some(agent) = agent.get() else {
                        return true;
                    };
                    if active() {
                        return true;
                    }
                    let Ok(pref) = load(&agent.path) else {
                        return true;
                    };
                    !pref.enabled
                        || pref.native_key.is_none()
                        || agent.hotkey.set(pref.native_key).is_ok()
                });
                let _ = send.send(done);
            });
            if receive.recv() != Ok(false) {
                break;
            }
        });
    }

    pub fn configure(path: &Path, expected: Preference, next: Preference) -> Result<()> {
        AGENT.with(|agent| {
            let agent = agent.get().context("Shortcut agent is not initialized")?;
            let saved = load(path)?;
            anyhow::ensure!(
                saved == expected,
                "Shortcut preference changed while applying"
            );
            anyhow::ensure!(
                !next.enabled || next.native_key.is_some(),
                "Shortcut event code is missing"
            );
            let previous = agent.hotkey.key();
            let next_key = next.enabled.then_some(next.native_key).flatten();
            agent.hotkey.set(next_key)?;
            if saved != next {
                if let Err(error) = persist(path, &next) {
                    agent.hotkey.set(previous)?;
                    return Err(error);
                }
            }
            Ok(())
        })
    }

    pub fn state() -> AgentState {
        AGENT.with(|agent| AgentState {
            active: active(),
            bundle: agent
                .get()
                .map(|agent| agent.bundle.clone())
                .unwrap_or_default(),
        })
    }

    pub fn active() -> bool {
        AGENT.with(|agent| {
            agent
                .get()
                .is_some_and(|agent| agent.hotkey.key().is_some())
        })
    }

    fn open_draft() {
        AGENT.with(|agent| {
            let Some(agent) = agent.get() else { return };
            // The disabled intent suppresses late events before launchd reaps
            // us, including an interrupted disable or uninstall.
            if load(&agent.path)
                .is_ok_and(|pref| pref.enabled && pref.native_key == agent.hotkey.key())
                && matches!(
                    agent.launch.try_send(()),
                    Err(std::sync::mpsc::TrySendError::Full(_))
                )
            {
                eprintln!(
                    "New draft shortcut agent queue is full for {}",
                    agent.bundle.display()
                );
            }
        });
    }
}
