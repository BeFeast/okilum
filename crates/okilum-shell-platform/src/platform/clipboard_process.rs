//! Finite, bounded transport for same-executable native clipboard readers.
//! Linux app tests share only TIMEOUT via the injected Windows paste provider;
//! the transport itself runs on macOS/Windows or in this crate's unit tests.
#[cfg(any(target_os = "macos", windows, test))]
use gpui_component::input::clipboard::ClipboardReadError as Error;
#[cfg(all(unix, any(target_os = "macos", test)))]
use rustix::fs::{fcntl_getfl, fcntl_setfl, OFlags};
#[cfg(all(unix, any(target_os = "macos", test)))]
use std::io::ErrorKind;
use std::time::Duration;
#[cfg(any(target_os = "macos", windows, test))]
use std::{
    io::Read,
    process::{Child, Command, Stdio},
    time::Instant,
};

#[cfg(any(target_os = "macos", windows, test))]
pub(super) const MAX_BYTES: usize = 8 * 1024 * 1024;
// Windows flavors use base64 plus a sequence number. One bounded DIB may
// acquire a 14-byte BMP header; plain reads still pass MAX_BYTES below.
#[cfg(any(target_os = "macos", windows, test))]
const MAX_FRAME_BYTES: usize =
    (crate::note_paste::offer::MAX_IMAGE_BYTES + 14).div_ceil(3) * 4 + 32;
pub(super) const TIMEOUT: Duration = Duration::from_secs(2);

#[cfg(any(target_os = "macos", windows, test))]
struct Reap(Child);
#[cfg(any(target_os = "macos", windows, test))]
impl Drop for Reap {
    fn drop(&mut self) {
        // Kill is harmless after a successful wait; wait also reaps every early return.
        let _ = self.0.kill();
        let status = self.0.wait();
        #[cfg(all(test, target_os = "linux"))]
        tests::REAPED.with(|reaped| {
            *reaped.borrow_mut() = Some((self.0.id(), status));
        });
        #[cfg(all(test, windows))]
        windows_tests::REAPED.with(|reaped| {
            *reaped.borrow_mut() = Some((self.0.id(), status));
        });
        #[cfg(not(any(all(test, target_os = "linux"), all(test, windows))))]
        let _ = status;
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
    thread_local! {
        pub(super) static REAPED: std::cell::RefCell<Option<(u32, std::io::Result<std::process::ExitStatus>)>> = const { std::cell::RefCell::new(None) };
    }

    #[test]
    fn windows_clipboard_pipe_deadline_and_cancel_kill_and_reap_child() {
        for cancel in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let marker = temp.path().join("reader.ready");
            // cmd's builtins avoid cold PowerShell/.NET startup exceeding the
            // very deadline being tested. No descendants inherit the pipe.
            let mut command = Command::new("cmd.exe");
            command
                .raw_arg(r#"/D /Q /C echo ready>"%OKILUM_TEST_MARKER%" & for /L %i in (0,0,1) do @rem wait"#)
                .env("OKILUM_TEST_MARKER", &marker)
                .creation_flags(CREATE_NO_WINDOW);
            REAPED.with(|slot| *slot.borrow_mut() = None);
            let start = Instant::now();
            let ready =
                || std::fs::read_to_string(&marker).is_ok_and(|text| text.trim() == "ready");
            let result = read(&mut command, start + TIMEOUT, || cancel && ready());
            assert_eq!(
                result,
                Err(if cancel {
                    Error::Cancelled
                } else {
                    Error::Timeout
                })
            );
            assert!(ready(), "child-start positive control");
            let (actual, status) = REAPED
                .with(|slot| slot.borrow_mut().take())
                .expect("cleanup ran");
            assert!(actual > 0, "actual spawned child handle was waited/reaped");
            assert!(!status.expect("wait reaped the process").success());
            assert!(start.elapsed() < Duration::from_secs(4));
        }
    }
}

#[cfg(any(target_os = "macos", windows, test))]
pub(super) fn read(
    command: &mut Command,
    deadline: Instant,
    cancelled: impl Fn() -> bool,
) -> Result<Option<String>, Error> {
    read_with_limit(command, deadline, cancelled, MAX_BYTES)
}

/// Each caller keeps its payload budget. The admission ceiling also fits the
/// existing bounded Windows image flavor encoded as base64 plus framing.
#[cfg(any(target_os = "macos", windows, test))]
pub(super) fn read_with_limit(
    command: &mut Command,
    deadline: Instant,
    cancelled: impl Fn() -> bool,
    max_bytes: usize,
) -> Result<Option<String>, Error> {
    if max_bytes > MAX_FRAME_BYTES {
        return Err(Error::TooLarge);
    }
    if cancelled() {
        return Err(Error::Cancelled);
    }
    if Instant::now() >= deadline {
        return Err(Error::Timeout);
    }
    let child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| Error::Io)?;
    let mut child = Reap(child);
    let stdout = child.0.stdout.take().ok_or(Error::Io)?;
    #[cfg(windows)]
    return read_windows(child, stdout, deadline, cancelled, max_bytes);
    #[cfg(all(unix, any(target_os = "macos", test)))]
    {
        read_unix(&mut child, stdout, deadline, cancelled, max_bytes)
    }
}

#[cfg(all(unix, any(target_os = "macos", test)))]
fn read_unix(
    child: &mut Reap,
    mut stdout: std::process::ChildStdout,
    deadline: Instant,
    cancelled: impl Fn() -> bool,
    max_bytes: usize,
) -> Result<Option<String>, Error> {
    {
        let flags = fcntl_getfl(&stdout).map_err(|_| Error::Io)?;
        fcntl_setfl(&stdout, flags | OFlags::NONBLOCK).map_err(|_| Error::Io)?;
    }
    let mut bytes = Vec::new();
    let mut buffer = [0u8; 8192];
    let mut eof = false;
    loop {
        if cancelled() {
            return Err(Error::Cancelled);
        }
        if Instant::now() >= deadline {
            return Err(Error::Timeout);
        }
        if !eof {
            match stdout.read(&mut buffer) {
                Ok(0) => eof = true,
                Ok(n) => {
                    // One status byte precedes an optional exact UTF-8 payload.
                    if bytes.len().saturating_add(n) > max_bytes + 1 {
                        return Err(Error::TooLarge);
                    }
                    bytes.extend_from_slice(&buffer[..n]);
                    continue;
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(_) => return Err(Error::Io),
            }
        }
        if let Some(status) = child.0.try_wait().map_err(|_| Error::Io)? {
            if !status.success() {
                return Err(Error::Io);
            }
            if eof {
                if cancelled() {
                    return Err(Error::Cancelled);
                }
                return decode(&bytes);
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Drain synchronous Windows pipes continuously, including near-limit offers.
/// Only this reader thread blocks; the parent retains deadline/cancel control.
#[cfg(windows)]
fn read_windows(
    mut child: Reap,
    stdout: std::process::ChildStdout,
    deadline: Instant,
    cancelled: impl Fn() -> bool,
    max_bytes: usize,
) -> Result<Option<String>, Error> {
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let reader = std::thread::Builder::new()
        .name("clipboard-pipe".into())
        .spawn(move || {
            let mut bytes = Vec::new();
            // One status byte, at most max_bytes payload, and one overflow
            // byte. A faulty helper cannot allocate an unbounded parent buffer.
            let result = stdout
                .take((max_bytes + 2) as u64)
                .read_to_end(&mut bytes)
                .map_err(|_| Error::Io)
                .and_then(|_| {
                    if bytes.len() > max_bytes + 1 {
                        Err(Error::TooLarge)
                    } else {
                        Ok(bytes)
                    }
                });
            let _ = tx.send(result);
        })
        .map_err(|_| Error::Io)?;
    let result = (|| {
        let mut bytes = None;
        loop {
            if cancelled() {
                return Err(Error::Cancelled);
            }
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .ok_or(Error::Timeout)?;
            if bytes.is_none() {
                match rx.recv_timeout(remaining.min(Duration::from_millis(5))) {
                    Ok(result) => bytes = Some(result?),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(_) => return Err(Error::Io),
                }
            }
            if let Some(status) = child.0.try_wait().map_err(|_| Error::Io)? {
                if !status.success() {
                    return Err(Error::Io);
                }
                if cancelled() {
                    return Err(Error::Cancelled);
                }
                return decode(bytes.as_deref().ok_or(Error::Io)?);
            }
            std::thread::sleep(remaining.min(Duration::from_millis(5)));
        }
    })();
    // This same-executable helper creates no descendants. Killing/reaping it
    // closes the sole writer and unblocks Read before joining on every result.
    drop(child);
    let _ = reader.join();
    result
}

#[cfg(any(target_os = "macos", windows, test))]
fn decode(bytes: &[u8]) -> Result<Option<String>, Error> {
    let (&status, payload) = bytes.split_first().ok_or(Error::Io)?;
    if status == 0 {
        return String::from_utf8(payload.to_vec())
            .map(Some)
            .map_err(|_| Error::InvalidUtf8);
    }
    if !payload.is_empty() {
        return Err(Error::Io);
    }
    match status {
        1 => Ok(None),
        2 => Err(Error::TooLarge),
        3 => Err(Error::InvalidUtf8),
        4 => Err(Error::ChangedOffer),
        6 => Err(Error::Unavailable),
        _ => Err(Error::Io),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    // Capture the actual child handle's wait result, not a reusable /proc PID.
    // read and its RAII cleanup are synchronous; parallel tests use separate slots.
    #[cfg(target_os = "linux")]
    thread_local! {
        pub(super) static REAPED: std::cell::RefCell<Option<(u32, std::io::Result<std::process::ExitStatus>)>> = const { std::cell::RefCell::new(None) };
    }
    fn shell(script: &str) -> Command {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]);
        command
    }
    #[test]
    fn status_protocol_preserves_empty_text_and_exact_utf8() {
        let mut command = shell("printf '\\000a\\r\\nПривет 🧠\\n'");
        assert_eq!(
            read(&mut command, Instant::now() + TIMEOUT, || false).unwrap(),
            Some("a\r\nПривет 🧠\n".into())
        );
        assert_eq!(decode(&[0]), Ok(Some(String::new())));
        assert_eq!(decode(&[1]), Ok(None));
        assert_eq!(decode(&[0, 255]), Err(Error::InvalidUtf8));
        assert_eq!(decode(&[4]), Err(Error::ChangedOffer));
        assert_eq!(decode(&[6]), Err(Error::Unavailable));
        assert_eq!(decode(&[1, 0]), Err(Error::Io));
    }
    #[test]
    fn note_and_flavor_frame_budgets_reach_the_child_without_widening_plain_reads() {
        for limit in [MAX_BYTES * 2 + 64 * 1024, MAX_FRAME_BYTES] {
            assert_eq!(
                read_with_limit(
                    &mut shell("printf '\\000frame reached the child'"),
                    Instant::now() + TIMEOUT,
                    || false,
                    limit,
                ),
                Ok(Some("frame reached the child".into())),
                "the old two-text ceiling rejected valid note/flavor budgets before spawn",
            );
        }
        assert_eq!(
            read_with_limit(
                &mut Command::new("okilum-clipboard-must-not-spawn"),
                Instant::now() + TIMEOUT,
                || false,
                MAX_FRAME_BYTES + 1,
            ),
            Err(Error::TooLarge),
            "an invalid frame budget is refused before spawning",
        );
    }

    #[cfg(target_os = "linux")]
    fn child_refusal(script: &str, cancel: bool, expected: Error) {
        let directory = tempfile::tempdir().unwrap();
        let marker = directory.path().join("reader.pid");
        // Publish only after printf closes the complete PID file. Cancellation
        // must not kill the shell between redirection's create and its write.
        let mut command = shell(&format!(
            "printf '%s\\n' \"$$\" > \"$OKILUM_TEST_PID.tmp\" && mv -- \"$OKILUM_TEST_PID.tmp\" \"$OKILUM_TEST_PID\" && {script}"
        ));
        command.env("OKILUM_TEST_PID", &marker);
        let start = Instant::now();
        let duration = if expected == Error::Timeout {
            Duration::from_millis(250)
        } else {
            TIMEOUT
        };
        REAPED.with(|reaped| *reaped.borrow_mut() = None);
        let published_pid = || {
            let text = std::fs::read_to_string(&marker).ok()?;
            text.strip_suffix('\n')?
                .parse::<u32>()
                .ok()
                .filter(|pid| *pid > 0)
        };
        let result = read(&mut command, start + duration, || {
            cancel && published_pid().is_some()
        });
        assert_eq!(result.as_ref(), Err(&expected));
        let pid = published_pid().expect("the child must publish a complete positive PID");
        let (reaped_pid, status) = REAPED
            .with(|reaped| reaped.borrow_mut().take())
            .expect("read must run the child cleanup before returning");
        assert_eq!(
            reaped_pid, pid,
            "observe the spawned reader, not another child"
        );
        let status = status.expect("wait must successfully reap the reader");
        if matches!(expected, Error::Timeout | Error::Cancelled) {
            use std::os::unix::process::ExitStatusExt as _;
            assert_eq!(
                status.signal(),
                Some(9),
                "the sleeping reader must be killed"
            );
        }
        std::fs::remove_file(marker).unwrap();
        assert!(start.elapsed() < Duration::from_secs(3));
    }
    #[test]
    #[cfg(target_os = "linux")]
    fn timeout_and_cancellation_kill_and_reap_the_reader() {
        for cancel in [false, true] {
            child_refusal(
                "exec sleep 30",
                cancel,
                if cancel {
                    Error::Cancelled
                } else {
                    Error::Timeout
                },
            );
        }
    }
    #[test]
    #[cfg(target_os = "linux")]
    fn oversize_stream_is_bounded_and_reader_is_reaped() {
        child_refusal("exec head -c 8388610 /dev/zero", false, Error::TooLarge);
    }
    #[test]
    fn missing_status_and_failed_child_do_not_become_empty_paste() {
        for script in ["exit 0", "printf '\\000text'; exit 1"] {
            assert_eq!(
                read(&mut shell(script), Instant::now() + TIMEOUT, || false),
                Err(Error::Io)
            );
        }
    }
}
