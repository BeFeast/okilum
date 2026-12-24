//! A launch that cannot open its first window ends, and says why (#4009).
//!
//! GPUI reports a window it could not create only to the caller, and starts its
//! graphics with a panic when that fails. Without a window nobody sees either,
//! and the process stayed behind hidden: it held the instance lock and answered
//! every later start itself.
//!
//! Until a first window is there, a failure is written to the diagnostic log
//! and told in a native message, and the process ends with [`EXIT`]. The
//! message is another process that needs neither GPUI nor the GPU. The launch
//! ends at once and does not wait for it, so the lock is free while it is read.
//!
//! Nothing is active before [`guard`]: helpers, harnesses and tests that open
//! windows through the same platform keep GPUI's behaviour.
use crate::diagnostic_trace::Trace;
use gpui::App;
use std::{
    path::Path,
    process::{Command, Stdio},
    sync::{Mutex, MutexGuard},
    thread::ThreadId,
    time::Duration,
};

/// The status of a launch that could not open its first window.
pub const EXIT: i32 = 1;
/// A launch may try more windows after one that failed: the start screen after
/// a saved window. None of these waits for anything slow.
const GRACE: Duration = Duration::from_secs(1);
const TITLE: &str = "Okilum could not start";

struct Launch {
    trace: Option<Trace>,
    /// Only this thread opens windows; a panic on another one ends no launch.
    main: ThreadId,
    /// The first window that failed names the cause best.
    failure: Option<String>,
    created: bool,
    /// A window was created and GPUI came back from opening it.
    opened: bool,
    /// Set when the only window of this process says why it did not start.
    refusal: Option<&'static str>,
    wake: Option<async_channel::Sender<()>>,
}

static LAUNCH: Mutex<Option<Launch>> = Mutex::new(None);

fn launch() -> MutexGuard<'static, Option<Launch>> {
    LAUNCH.lock().unwrap_or_else(|poison| poison.into_inner())
}

/// Watch this process. Call on the main thread, before GPUI connects to the
/// display and the GPU; `trace` is `None` where nothing may be written.
pub fn guard(trace: Option<Trace>) {
    let previous = launch().replace(Launch {
        trace,
        main: std::thread::current().id(),
        failure: None,
        created: false,
        opened: false,
        refusal: None,
        wake: None,
    });
    if previous.is_some() {
        return;
    }
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        hook(info);
        // Never wait here: the panic may have come from under this lock.
        let Ok(launch) = LAUNCH.try_lock() else {
            return;
        };
        let here = std::thread::current().id();
        let Some(launch) = launch.as_ref().filter(|l| l.main == here && !l.opened) else {
            return;
        };
        let payload = info.payload();
        let message = (payload.downcast_ref::<String>().map(String::as_str))
            .or_else(|| payload.downcast_ref::<&str>().copied())
            .unwrap_or("panic");
        end(launch, message);
    }));
}

/// The start was refused with `message`, and a window is about to say so. If
/// that window fails too, the native message says it instead.
pub fn refuse(message: &'static str) {
    if launch().is_none() {
        guard(None);
    }
    if let Some(launch) = launch().as_mut() {
        launch.refusal = Some(message);
    }
}

/// Watch the windows of the launch from inside the app.
pub fn watch(cx: &mut App) {
    let (wake, attempts) = async_channel::unbounded();
    match launch().as_mut() {
        Some(launch) => launch.wake = Some(wake),
        None => return,
    }
    cx.spawn(async move |cx| {
        while attempts.recv().await.is_ok() {
            if settled() {
                return;
            }
            cx.background_executor().timer(GRACE).await;
            if settled() {
                return;
            }
            if let Some(launch) = launch().as_ref() {
                end(launch, launch.failure.as_deref().unwrap_or("no window"));
            }
        }
    })
    .detach();
}

/// Whether a window is there. The task that asks runs after GPUI has built and
/// drawn it, so from now on a panic is no longer a failed launch.
fn settled() -> bool {
    launch().as_mut().is_none_or(|launch| {
        launch.opened |= launch.created;
        launch.opened
    })
}

/// Every window the platform creates, or fails to create, comes through here.
pub(crate) fn attempted<T>(window: anyhow::Result<T>) -> anyhow::Result<T> {
    let mut launch = launch();
    let Some(launch) = launch.as_mut().filter(|launch| !launch.opened) else {
        return window;
    };
    let window = match hidden() {
        true => window.and(Err(anyhow::anyhow!(
            "no display server: neither WAYLAND_DISPLAY nor DISPLAY is set"
        ))),
        false => window,
    };
    match &window {
        Ok(_) => launch.created = true,
        Err(error) => {
            let cause = format!("{error:#}");
            if let Some(trace) = &launch.trace {
                trace.event("window_open_failed", serde_json::json!({ "error": cause }));
            }
            launch.failure.get_or_insert(cause);
            if launch.refusal.is_some() {
                end(launch, launch.failure.as_deref().unwrap_or_default());
            }
        }
    }
    if let Some(wake) = &launch.wake {
        let _ = wake.try_send(());
    }
    window
}

/// Without a display server GPUI opens windows on Linux that nobody can see.
/// `GPUI_HEADLESS` asks for them.
fn hidden() -> bool {
    let set = |name| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    cfg!(target_os = "linux")
        && !set("WAYLAND_DISPLAY")
        && !set("DISPLAY")
        && std::env::var_os("GPUI_HEADLESS").is_none()
}

/// Log the cause, start the message and end this process. No quit handler
/// runs: they would save the empty set of windows over the user's.
fn end(launch: &Launch, cause: &str) -> ! {
    let log = launch.trace.as_ref().and_then(Trace::log_file);
    if let Some(trace) = &launch.trace {
        trace.exit_now(
            "first_window_failed",
            serde_json::json!({ "error": cause, "refused": launch.refusal.is_some() }),
        );
    }
    diagnostic_error!("Cannot open the first window: {cause}");
    let text = match launch.refusal {
        Some(refusal) => refusal.to_owned(),
        None => message(cause, log.as_deref()),
    };
    if let Err(error) = show(&text) {
        diagnostic_error!("{TITLE}. {text}\nCannot show this message: {error}");
    }
    leave()
}

/// Exit handlers of a broken graphics driver could hang and keep the lock.
fn leave() -> ! {
    #[cfg(unix)]
    // SAFETY: `_exit` has no preconditions and does not return.
    unsafe {
        libc::_exit(EXIT)
    }
    #[cfg(not(unix))]
    std::process::exit(EXIT)
}

fn message(cause: &str, log: Option<&Path>) -> String {
    let cause = cause.to_lowercase();
    let names = |words: &[&str]| words.iter().any(|word| cause.contains(word));
    let (reason, advice) = if names(&["wayland", "x11", "display server", "headless"]) {
        (
            "it could not connect to the desktop",
            "Start Okilum from a desktop session.",
        )
    } else if names(&[
        "graphics",
        "gpu",
        "directx",
        "direct3d",
        "d3d11",
        "dxgi",
        "directcomposition",
        "metal",
        "vulkan",
        "opengl",
        "adapter",
        "shader",
    ]) {
        (
            "the graphics system of this computer did not start",
            "Restart the computer and update its graphics driver. If this began with an update \
             of Okilum, install the version you had before.",
        )
    } else {
        (
            "the system did not create it",
            "Restart the computer and start Okilum again. If this began with an update of \
             Okilum, install the version you had before.",
        )
    };
    let mut text = format!(
        "Okilum could not open its window: {reason}. Your notes and settings are \
         unchanged.\n\n{advice}"
    );
    if let Some(log) = log {
        text.push_str(&format!("\n\nTechnical details: {}", log.display()));
    }
    text
}

/// Start the native message in a process of its own.
fn show(text: &str) -> std::io::Result<()> {
    let mut command = native(text)?;
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(drop)
}

/// Linux has no message box of its own: use the first tool that is there and
/// works. One that ends with an error at once has shown nothing.
#[cfg(not(any(windows, target_os = "macos")))]
fn native(text: &str) -> std::io::Result<Command> {
    const SCRIPT: &str = r#"
try() {
    command -v "$1" >/dev/null || return 1
    began=$(date +%s)
    "$@" && return 0
    [ $(($(date +%s) - began)) -ge 2 ]
}
zenity() { GSK_RENDERER=cairo command zenity "$@"; }
try zenity --error --no-markup --width=420 --title="$1" --text="$2" ||
    try kdialog --title "$1" --error "$2" ||
    try notify-send --urgency=critical "$1" "$2" ||
    try xmessage -center "$1

$2"
"#;
    let mut command = Command::new("/bin/sh");
    command
        .args(["-c", SCRIPT, "okilum", TITLE, text])
        // These tools belong to the system, not to our AppImage.
        .env_remove("LD_LIBRARY_PATH");
    Ok(command)
}

#[cfg(target_os = "macos")]
fn native(text: &str) -> std::io::Result<Command> {
    let mut command = Command::new("/usr/bin/osascript");
    for line in [
        "on run argv",
        "tell me to activate",
        "display alert (item 1 of argv) message (item 2 of argv) as critical",
        "end run",
    ] {
        command.args(["-e", line]);
    }
    command.args([TITLE, text]);
    Ok(command)
}

#[cfg(windows)]
const MESSAGE_FLAG: &str = "--first-window-message";

/// Windows shows a message box from any process: this executable, which then
/// does nothing else (see [`message_entry`]).
#[cfg(windows)]
fn native(text: &str) -> std::io::Result<Command> {
    let mut command = Command::new(std::env::current_exe()?);
    command.args([MESSAGE_FLAG, text]);
    Ok(command)
}

/// The process that [`native`] starts on Windows: show the message and return
/// the exit code. Call before the updater, the instance lock and GPUI.
#[cfg(windows)]
pub fn message_entry() -> Option<i32> {
    use std::os::windows::ffi::OsStrExt as _;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        MessageBoxW, MB_ICONERROR, MB_OK, MB_SETFOREGROUND, MB_TOPMOST,
    };
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(std::ffi::OsStr::new(MESSAGE_FLAG)) {
        return None;
    }
    let text: Vec<u16> = args.next()?.encode_wide().chain(Some(0)).collect();
    let title: Vec<u16> = TITLE.encode_utf16().chain(Some(0)).collect();
    // SAFETY: both NUL-terminated buffers outlive the synchronous call.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_ICONERROR | MB_SETFOREGROUND | MB_TOPMOST,
        );
    }
    Some(0)
}

#[cfg(test)]
#[path = "first_window_tests.rs"]
mod tests;
