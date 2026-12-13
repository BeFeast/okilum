//! Read-only launchd liveness, never lifecycle or publication authority.
//!
//! An in-place app update can unlink the running helper's original image. Its
//! code-path inspection can then fail while launchd and its child remain live.
//! Health must not confuse that lifecycle-readiness failure with a stopped job.
use anyhow::{ensure, Result};

pub const LABEL: &str = "com.befeast.okilum.sync";

/// Parse only top-level launchctl list fields, excluding nested arguments and
/// dictionaries. LastExitStatus describes the previous run, not the current PID.
fn listed_pid(text: &str) -> Result<Option<u32>> {
    let mut label = None;
    let mut pid = None;
    for line in text
        .lines()
        .filter(|line| line.starts_with('\t') && !line.starts_with("\t\t"))
    {
        let Some((key, value)) = line.trim().split_once(" = ") else {
            continue;
        };
        match key {
            "\"Label\"" => {
                ensure!(label.is_none(), "duplicate launchd label");
                label = Some(value.trim_end_matches(';').trim_matches('"'));
            }
            "\"PID\"" => {
                ensure!(pid.is_none(), "duplicate launchd PID");
                let value = value.trim_end_matches(';').parse::<u32>()?;
                ensure!(value > 0 && value <= i32::MAX as u32, "invalid launchd PID");
                pid = Some(value);
            }
            _ => {}
        }
    }
    ensure!(label == Some(LABEL), "unexpected launchd service");
    Ok(pid)
}

#[cfg(target_os = "macos")]
fn process_live(pid: u32) -> Result<bool> {
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of_val(&info) as i32;
    let read = unsafe {
        libc::proc_pidinfo(
            pid as i32,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut info as *mut libc::proc_bsdinfo).cast(),
            size,
        )
    };
    ensure!(read == size, "launchd process observation unavailable");
    ensure!(
        info.pbi_pid == pid && info.pbi_uid == unsafe { libc::geteuid() },
        "launchd process identity changed"
    );
    // Darwin SZOMB=5; a zombie no longer supervises a child. Image paths are
    // deliberately unnecessary here: Sparkle may have removed the old bundle.
    Ok(info.pbi_status != 5)
}

/// launchd's current PID for the account helper job, or None when the job is
/// absent or not running. Read-only.
#[cfg(target_os = "macos")]
pub fn account_helper_pid() -> Result<Option<u32>> {
    listed_job_pid(std::time::Instant::now() + std::time::Duration::from_secs(2))
}

#[cfg(target_os = "macos")]
fn listed_job_pid(deadline: std::time::Instant) -> Result<Option<u32>> {
    use super::inventory::output_status;
    let (status, bytes) = output_status(
        std::process::Command::new("/bin/launchctl").args(["list", LABEL]),
        deadline,
        65536,
    )?;
    if status.code() == Some(113) {
        return Ok(None);
    }
    ensure!(status.success(), "launchd observation failed: {status}");
    listed_pid(std::str::from_utf8(&bytes)?)
}

#[cfg(target_os = "macos")]
pub fn account_helper_running() -> Result<bool> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    let Some(pid) = listed_job_pid(deadline)? else {
        return Ok(false);
    };
    let live = process_live(pid)?;
    ensure!(
        listed_job_pid(deadline)? == Some(pid),
        "launchd generation changed during observation"
    );
    Ok(live)
}

#[cfg(any(target_os = "macos", test))]
#[derive(Debug, Clone, PartialEq, Eq)]
enum ObservedProcess {
    Readable {
        name: Vec<u8>,
        path: Vec<u8>,
        is_self: bool,
    },
    Exited,
    UnreadableAlive,
}

#[cfg(any(target_os = "macos", test))]
fn is_sync_process_bytes(bytes: &[u8]) -> Result<bool> {
    let text = std::str::from_utf8(bytes)?.to_ascii_lowercase();
    Ok(text.contains("syncthing")
        || text.contains("okilum-sync-supervisor")
        || text.contains("com.befeast.okilum.sync"))
}

/// Fail-closed absence evaluator for retrying an unconfirmed `Dispatched`
/// registration. Returns `Ok(true)` if the launchd job or any live account
/// process matches Sync, `Ok(false)` only when both the launchd job lookup and
/// a complete scan of every live account process (including the self positive
/// control) confirm absence, and `Err` on any incomplete visibility or query
/// failure.
#[cfg(any(target_os = "macos", test))]
fn evaluate_retry_helper_running(
    job_running: Result<bool>,
    processes: Result<Vec<ObservedProcess>>,
) -> Result<bool> {
    if job_running? {
        return Ok(true);
    }
    let entries = processes?;
    let mut self_seen = false;
    for entry in entries {
        match entry {
            ObservedProcess::Exited => {}
            ObservedProcess::UnreadableAlive => {
                anyhow::bail!(
                    "account process visibility is incomplete; cannot confirm Sync helper absence"
                );
            }
            ObservedProcess::Readable {
                name,
                path,
                is_self,
            } => {
                if is_sync_process_bytes(&name)? || is_sync_process_bytes(&path)? {
                    return Ok(true);
                }
                if is_self {
                    self_seen = true;
                }
            }
        }
    }
    ensure!(
        self_seen,
        "account process scan did not observe its positive control"
    );
    Ok(false)
}

#[cfg(target_os = "macos")]
fn scan_account_processes(deadline: std::time::Instant) -> Result<Vec<ObservedProcess>> {
    use rustix::{
        io::Errno,
        process::{geteuid, test_kill_process, Pid},
    };
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt, path::Path, time::Instant};

    // Darwin proc_info.h: filter by effective UID in the kernel.
    const PROC_UID_ONLY: u32 = 4;
    let uid = geteuid().as_raw();
    let size = unsafe { libc::proc_listpids(PROC_UID_ONLY, uid, std::ptr::null_mut(), 0) };
    ensure!(
        size > 0 && size < 4_000_000,
        "cannot size account process inventory"
    );
    let entry_size = std::mem::size_of::<i32>();
    let mut pids = vec![0i32; size as usize / entry_size * 2 + 128];
    let capacity = std::mem::size_of_val(pids.as_slice());
    let bytes = unsafe {
        libc::proc_listpids(
            PROC_UID_ONLY,
            uid,
            pids.as_mut_ptr().cast(),
            capacity as i32,
        )
    };
    ensure!(
        bytes > 0 && (bytes as usize) < capacity && (bytes as usize).is_multiple_of(entry_size),
        "account process inventory is unavailable or truncated"
    );
    pids.truncate(bytes as usize / entry_size);

    let self_pid = std::process::id() as i32;
    let self_exe = std::env::current_exe()?;
    let mut path_buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let mut observed = Vec::with_capacity(pids.len());
    for raw in pids {
        ensure!(
            Instant::now() < deadline,
            "helper absence process scan deadline elapsed"
        );
        if raw <= 0 {
            continue;
        }
        let pid = Pid::from_raw(raw).expect("positive process ID");
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let info_size = std::mem::size_of_val(&info) as i32;
        let read = unsafe {
            libc::proc_pidinfo(
                raw,
                libc::PROC_PIDTBSDINFO,
                1, // include zombies so exited processes are distinguished from unreadable live ones
                (&mut info as *mut libc::proc_bsdinfo).cast(),
                info_size,
            )
        };
        if read == info_size {
            ensure!(
                info.pbi_pid == raw as u32,
                "account process identity changed during scan"
            );
            if info.pbi_status == 5 {
                // Darwin SZOMB: a zombie cannot supervise or run Sync.
                observed.push(ObservedProcess::Exited);
                continue;
            }
            let length = unsafe {
                libc::proc_pidpath(raw, path_buf.as_mut_ptr().cast(), path_buf.len() as u32)
            };
            if length > 0 && (length as usize) < path_buf.len() {
                let name: Vec<u8> = info
                    .pbi_name
                    .iter()
                    .take_while(|&&c| c != 0)
                    .map(|&c| c as u8)
                    .collect();
                let path = path_buf[..length as usize].to_vec();
                let is_self = raw == self_pid && Path::new(OsStr::from_bytes(&path)) == self_exe;
                observed.push(ObservedProcess::Readable {
                    name,
                    path,
                    is_self,
                });
                continue;
            }
        }
        if test_kill_process(pid) == Err(Errno::SRCH) {
            observed.push(ObservedProcess::Exited);
        } else {
            observed.push(ObservedProcess::UnreadableAlive);
        }
    }
    Ok(observed)
}

/// Retry-specific fail-closed probe: returns `Ok(false)` only when both the
/// launchd job lookup and a complete scan of every live account process
/// confirm that no Sync helper or runtime is running.
#[cfg(target_os = "macos")]
pub(crate) fn account_helper_or_runtime_running(deadline: std::time::Instant) -> Result<bool> {
    ensure!(
        std::time::Instant::now() < deadline,
        "helper absence check deadline elapsed"
    );
    evaluate_retry_helper_running(account_helper_running(), scan_account_processes(deadline))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_launchd_pid_is_independent_of_old_exit_status_and_nested_fields() -> Result<()> {
        let running = "{\n\t\"Label\" = \"com.befeast.okilum.sync\";\n\t\"LastExitStatus\" = 256;\n\t\"PID\" = 42;\n\t\"Nested\" = {\n\t\t\"PID\" = 999;\n\t};\n};\n";
        assert_eq!(listed_pid(running)?, Some(42));
        assert_eq!(listed_pid(&running.replace("\t\"PID\" = 42;\n", ""))?, None);
        for invalid in [
            running.replace(LABEL, "org.example.other"),
            running.replace("42;", "0;"),
            running.replace("42;", "-1;"),
            running.replace("42;", "42;\n\t\"PID\" = 43;"),
            String::new(),
        ] {
            assert!(listed_pid(&invalid).is_err());
        }
        Ok(())
    }

    #[test]
    fn retry_helper_absence_probe_fails_closed_on_incomplete_visibility() -> Result<()> {
        let self_proc = ObservedProcess::Readable {
            name: b"okilum".to_vec(),
            path: b"/Applications/Okilum.app/Contents/MacOS/okilum".to_vec(),
            is_self: true,
        };
        // Complete visibility with no sync process and exited transient PID -> absent.
        assert!(!evaluate_retry_helper_running(
            Ok(false),
            Ok(vec![self_proc.clone(), ObservedProcess::Exited]),
        )?);
        // Unreadable live process must fail closed, never return Ok(false).
        assert!(evaluate_retry_helper_running(
            Ok(false),
            Ok(vec![self_proc.clone(), ObservedProcess::UnreadableAlive]),
        )
        .is_err());
        // Live helper outside launchd job lookup must report running (Ok(true)).
        assert!(evaluate_retry_helper_running(
            Ok(false),
            Ok(vec![
                self_proc.clone(),
                ObservedProcess::Readable {
                    name: b"okilum-sync-sup".to_vec(),
                    path: b"/Applications/Okilum.app/Contents/MacOS/okilum-sync-supervisor"
                        .to_vec(),
                    is_self: false,
                },
            ]),
        )?);
        // Missing self positive control must fail closed.
        assert!(
            evaluate_retry_helper_running(Ok(false), Ok(vec![ObservedProcess::Exited])).is_err()
        );
        // Launchd job lookup failure or process scan failure must fail closed.
        assert!(evaluate_retry_helper_running(
            Err(anyhow::anyhow!("launchd query failed")),
            Ok(vec![self_proc.clone()]),
        )
        .is_err());
        assert!(evaluate_retry_helper_running(
            Ok(false),
            Err(anyhow::anyhow!("proc_listpids truncated")),
        )
        .is_err());
        // Live launchd job reports running immediately.
        assert!(evaluate_retry_helper_running(
            Ok(true),
            Ok(vec![self_proc])
        )?);
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn running_unlinked_image_remains_live_and_exit_is_observed() -> Result<()> {
        use std::{fs, process::Command};
        let root = tempfile::tempdir()?;
        let executable = root.path().join("sleep");
        fs::copy("/bin/sleep", &executable)?;
        let mut child = Command::new(&executable).arg("60").spawn()?;
        let observed = (|| -> Result<()> {
            assert!(process_live(child.id())?);
            fs::remove_file(&executable)?;
            assert!(!executable.exists());
            assert!(
                process_live(child.id())?,
                "an unlinked live helper is not down"
            );
            Ok(())
        })();
        let _ = child.kill();
        let _ = child.wait();
        observed?;
        assert!(process_live(child.id()).is_err());
        Ok(())
    }
}
