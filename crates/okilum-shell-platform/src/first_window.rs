//! A launch that cannot open its first window ends, and says why (#4009).
//!
//! GPUI reports a window it could not create only to the caller, and starts its
//! graphics with a panic when that fails. Without a window nobody sees either,
//! and the process stayed behind hidden: it held the instance lock and answered
//! every later start itself.
//!
//! Until a first window is there, a failure is written to the diagnostic log.
//! Once every [`attempt`] of the launch is over and none has opened a window,
//! the cause is told in a native message and the process ends with [`EXIT`].
//! The message is another process that needs neither GPUI nor the GPU. The
//! launch does not wait for it, so the lock is free while it is read.
//!
//! The first window that is created ends all of this, also the one that
//! explains a refused start: from then on failures and panics are ordinary.
//!
//! Nothing is active before [`guard`]: helpers, harnesses and tests that open
//! windows through the same platform keep GPUI's behaviour.
use crate::diagnostic_trace::{Trace, LOG_FILE};
#[cfg(unix)]
use std::process::Command;
use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        Mutex, MutexGuard, Once,
    },
    thread::ThreadId,
    time::Duration,
};

/// The status of a launch that could not open its first window.
pub const EXIT: i32 = 1;
/// Normally the attempts themselves say when a launch is over. This is only for
/// one that gives no sign after a window failed: a folder on a dead share can
/// block a check, or a window is opened outside any attempt. Such a check can
/// take minutes and still succeed, so this is far longer.
const LAST_RESORT: Duration = Duration::from_secs(10 * 60);
const TITLE: &str = "Okilum could not start";

struct Launch {
    trace: Option<Trace>,
    /// Only this thread opens windows; a panic on another one ends no launch.
    main: ThreadId,
    /// The first window that failed names the cause best.
    failure: Option<String>,
    /// Set when the only window of this process says why it did not start.
    refusal: Option<&'static str>,
    /// Tells [`watch`] that no attempt is left.
    over: Option<async_channel::Sender<()>>,
}

/// The launch, until its first window is created.
static LAUNCH: Mutex<Option<Launch>> = Mutex::new(None);
static ATTEMPTS: AtomicUsize = AtomicUsize::new(0);

fn launch() -> MutexGuard<'static, Option<Launch>> {
    LAUNCH.lock().unwrap_or_else(|poison| poison.into_inner())
}

/// Watch this process. Call on the main thread, before GPUI connects to the
/// display and the GPU; `trace` is `None` where nothing may be written.
pub fn guard(trace: Option<Trace>) {
    *launch() = Some(Launch {
        trace,
        main: std::thread::current().id(),
        failure: None,
        refusal: None,
        over: None,
    });
    static HOOK: Once = Once::new();
    HOOK.call_once(|| {
        let hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            hook(info);
            // Never wait here: the panic may have come from under this lock.
            let Ok(launch) = LAUNCH.try_lock() else {
                return;
            };
            let here = std::thread::current().id();
            let Some(launch) = launch.as_ref().filter(|launch| launch.main == here) else {
                return;
            };
            let payload = info.payload();
            let message = (payload.downcast_ref::<String>().map(String::as_str))
                .or_else(|| payload.downcast_ref::<&str>().copied())
                .unwrap_or("panic");
            end(launch, launch.failure.as_deref().unwrap_or(message));
        }));
    });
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

/// Something that may still open the first window; see [`attempt`].
#[must_use]
pub struct Attempt(());

/// Hold this from the decision to open a window until the window is there or
/// its failure is handled, across everything loaded in between. A fallback
/// takes its own before the attempt it replaces is over.
pub fn attempt() -> Attempt {
    ATTEMPTS.fetch_add(1, Ordering::SeqCst);
    Attempt(())
}

impl Drop for Attempt {
    fn drop(&mut self) {
        if ATTEMPTS.fetch_sub(1, Ordering::SeqCst) != 1 {
            return;
        }
        let over = launch().as_ref().and_then(|launch| launch.over.clone());
        match over.map(|over| over.try_send(())) {
            Some(Ok(()) | Err(async_channel::TrySendError::Full(()))) => {}
            // No app runs that could still open a window.
            None | Some(Err(async_channel::TrySendError::Closed(()))) => give_up(),
        }
    }
}

/// Decide the end of the launch one turn of the main thread after its last
/// attempt. A second start that was answered may still wait in the queue of
/// `reader_instance`: its request woke the loop there earlier, so it is taken
/// before this and has its own attempt. The same holds for files and links from
/// the system. What arrives after this turn, while the process ends, is lost.
pub(crate) fn watch(executor: &gpui::ForegroundExecutor) {
    let (over, ended) = async_channel::bounded(1);
    match launch().as_mut() {
        Some(launch) => launch.over = Some(over),
        None => return,
    }
    // The first window drops the sender with the launch, which ends this.
    let deciding = async move {
        while ended.recv().await.is_ok() {
            let mut turned = false;
            std::future::poll_fn(|cx| {
                if std::mem::replace(&mut turned, true) {
                    return std::task::Poll::Ready(());
                }
                cx.waker().wake_by_ref();
                std::task::Poll::Pending
            })
            .await;
            if ATTEMPTS.load(Ordering::SeqCst) == 0 {
                give_up();
            }
        }
    };
    executor.spawn(deciding).detach();
}

/// End a launch that has no window left to wait for. One where no window
/// failed goes on: it was asked for none, or for one that is still to come.
fn give_up() {
    if let Some(launch) = launch().as_ref() {
        if let Some(cause) = &launch.failure {
            end(launch, cause);
        }
    }
}

/// See [`LAST_RESORT`]. A thread of its own, because the main one may hang.
fn give_up_after(wait: Duration) {
    let waiting = std::thread::Builder::new()
        .name("first-window".into())
        .spawn(move || {
            std::thread::sleep(wait);
            give_up();
        });
    if let Err(error) = waiting {
        diagnostic_error!("Cannot limit the wait for a first window: {error}");
    }
}

/// Every window the platform creates, or fails to create, comes through here.
pub(crate) fn attempted<T>(open: impl FnOnce() -> anyhow::Result<T>) -> anyhow::Result<T> {
    if launch().is_none() {
        return open();
    }
    #[cfg(any(test, feature = "test-support"))]
    let fails = FAILING.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1));
    #[cfg(not(any(test, feature = "test-support")))]
    let fails: Result<usize, usize> = Err(0);
    // GPUI may panic in there, so the lock is not held.
    let window = if fails.is_ok() {
        Err(anyhow::anyhow!("Creating DirectX devices: test"))
    } else if hidden() {
        Err(anyhow::anyhow!(
            "no display server: neither WAYLAND_DISPLAY nor DISPLAY is set"
        ))
    } else {
        open()
    };
    let mut watched = launch();
    match &window {
        Ok(_) => *watched = None,
        Err(error) => {
            if let Some(launch) = watched.as_mut() {
                let cause = format!("{error:#}");
                if let Some(trace) = &launch.trace {
                    trace.event("window_open_failed", serde_json::json!({ "error": cause }));
                }
                if launch.refusal.is_some() {
                    end(launch, &cause);
                }
                if launch.failure.is_none() {
                    launch.failure = Some(cause);
                    give_up_after(LAST_RESORT);
                }
            }
        }
    }
    window
}

#[cfg(any(test, feature = "test-support"))]
static FAILING: AtomicUsize = AtomicUsize::new(0);

/// Test seam: the next `count` windows of a guarded launch cannot be created.
#[cfg(any(test, feature = "test-support"))]
pub fn fail_next_windows(count: usize) {
    FAILING.store(count, Ordering::SeqCst);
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
    if let Some(trace) = &launch.trace {
        trace.exit_now(
            "first_window_failed",
            serde_json::json!({ "error": cause, "refused": launch.refusal.is_some() }),
        );
    }
    diagnostic_error!("Cannot open the first window: {cause}");
    let text = match launch.refusal {
        Some(refusal) => refusal.to_owned(),
        None => message(cause, launch.trace.is_some()),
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

fn message(cause: &str, logged: bool) -> String {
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
    let mut text = format!("Okilum could not open its window: {reason}.\n\n{advice}");
    if logged {
        text.push_str(&format!(
            "\n\nTechnical details are in the file {LOG_FILE} in Okilum’s data folder."
        ));
    }
    text
}

/// Start the native message in a process of its own.
#[cfg(unix)]
fn show(text: &str) -> std::io::Result<()> {
    use std::{os::unix::process::CommandExt as _, process::Stdio};
    let mut command = native(text);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    let limit = descriptor_limit();
    // SAFETY: only async-signal-safe system calls between fork and exec.
    unsafe {
        command.pre_exec(move || {
            close_on_exec(limit);
            Ok(())
        });
    }
    command.spawn().map(drop)
}

/// One more than the highest open descriptor. Reading the table allocates, which
/// is not safe between fork and exec, so it is read just before. That leaves out
/// one that another thread opens in between, above all others and without
/// close-on-exec; the instance lock is open long before.
#[cfg(unix)]
fn descriptor_limit() -> i32 {
    let open = std::fs::read_dir("/dev/fd").into_iter().flatten().flatten();
    let highest = open.filter_map(|entry| entry.file_name().to_str()?.parse::<i32>().ok());
    // Without the table: more than a desktop app has open.
    highest.max().map_or(1 << 16, |highest| highest + 1)
}

/// The message outlives this process, so it must not keep the instance lock or
/// anything else open. Rust opens files that way, a graphics driver may not.
#[cfg(unix)]
fn close_on_exec(limit: i32) {
    #[cfg(target_os = "linux")]
    // All of them at once.
    // SAFETY: only marks descriptors; a kernel before 5.11 refuses the call.
    if unsafe {
        libc::syscall(libc::SYS_close_range, 3, u32::MAX, 4 /* CLOEXEC */)
    } == 0
    {
        return;
    }
    for descriptor in 3..limit {
        // SAFETY: a number that is not open is refused.
        unsafe { libc::fcntl(descriptor, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
}

/// Linux has no message box of its own: use the first tool that is there and
/// works. One that ends with an error at once has shown nothing.
#[cfg(not(any(windows, target_os = "macos")))]
fn native(text: &str) -> Command {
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
    command
}

#[cfg(target_os = "macos")]
fn native(text: &str) -> Command {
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
    command
}

#[cfg(windows)]
const MESSAGE_FLAG: &str = "--first-window-message";

/// Windows shows a message box from any process: this executable, which then
/// does nothing else (see [`message_entry`]). `Command` lets the child inherit
/// every inheritable handle, so this one is created with none.
#[cfg(windows)]
fn show(text: &str) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt as _;
    use windows_sys::Win32::{
        Foundation::CloseHandle,
        System::Threading::{CreateProcessW, PROCESS_INFORMATION, STARTUPINFOW},
    };
    let program = std::env::current_exe()?;
    let program: Vec<u16> = program.as_os_str().encode_wide().chain(Some(0)).collect();
    // Every text is ours and has no quote; one would end the argument.
    let text = text.replace('"', "'");
    let line = format!("okilum {MESSAGE_FLAG} \"{text}\"");
    let mut line: Vec<u16> = line.encode_utf16().chain(Some(0)).collect();
    // SAFETY: plain data, for which all zeroes means that nothing is set.
    let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
    startup.cb = size_of::<STARTUPINFOW>() as u32;
    // SAFETY: as above.
    let mut process: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: the NUL-terminated buffers outlive the call, and the handles it
    // returns are closed once.
    unsafe {
        if CreateProcessW(
            program.as_ptr(),
            line.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            0,
            std::ptr::null(),
            std::ptr::null(),
            &startup,
            &mut process,
        ) == 0
        {
            return Err(std::io::Error::last_os_error());
        }
        CloseHandle(process.hThread);
        CloseHandle(process.hProcess);
    }
    Ok(())
}

/// The process that [`show`] starts on Windows: show the message and return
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
