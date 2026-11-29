//! Windows uninstall cleanup that must run outside the Velopack hook process.

use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::process::Command;

/// The rest of the uninstall (`windows_uninstall_cleanup.ps1`) has to wait
/// until Velopack's Update.exe exits: Velopack appends to its per-app log
/// after this hook returns, and Explorer records the shortcuts and
/// executables while they are removed. Velopack runs the hook in a job that
/// ends with it, which kills ordinary child processes, so the waiting
/// cleanup is created through WMI (`Win32_Process.Create`), outside that job.
#[cfg(windows)]
pub fn remove_leftovers_after_exit(drafts: &[PathBuf], remove: bool, notify: bool) -> bool {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let Some(local) = dirs::data_local_dir() else {
        return false;
    };
    // Exit status 0 only when WMI answers and reports the process created.
    let launch = format!(
        "try {{ $created = Invoke-CimMethod -ErrorAction Stop -OperationTimeoutSec 8 \
         -ClassName Win32_Process -MethodName Create -Arguments @{{CommandLine='powershell.exe -NoProfile \
         -NonInteractive -WindowStyle Hidden -EncodedCommand {}'}} }} catch {{ exit 1 }}; \
         if ($null -ne $created -and $created.ReturnValue -eq 0) {{ exit 0 }} else {{ exit 1 }}",
        encoded_command(&cleanup_script(&local, drafts, remove, notify))
    );
    let mut command = Command::new("powershell.exe");
    command
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            &launch,
        ])
        .creation_flags(CREATE_NO_WINDOW);
    // A launcher that hangs counts as not started; the hook never waits
    // on it before the Sync stop and the purge.
    run_bounded(&mut command, HELPER_LAUNCH_LIMIT)
}

/// Windows Error Reporting keeps local dumps named after the executable.
#[cfg(windows)]
pub fn remove_crash_dumps() {
    let Some(folder) = dirs::data_local_dir().map(|d| d.join("CrashDumps")) else {
        return;
    };
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        if entry
            .file_name()
            .to_string_lossy()
            .to_ascii_lowercase()
            .starts_with("okilum.exe.")
        {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// How long the hook waits for one detached-helper launch (#3307).
#[cfg(windows)]
const HELPER_LAUNCH_LIMIT: std::time::Duration = std::time::Duration::from_secs(10);

/// Run `command` to completion within `limit`: true only when it exited
/// successfully in time; one still running at the deadline is killed.
fn run_bounded(command: &mut std::process::Command, limit: std::time::Duration) -> bool {
    let Ok(mut child) = command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    else {
        return false;
    };
    let deadline = std::time::Instant::now() + limit;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(50))
            }
            _ => {
                // Termination is asynchronous on Windows: never wait for it.
                let _ = child.kill();
                return false;
            }
        }
    }
}

/// `windows_uninstall_cleanup.ps1` with its install root, local app data and
/// the drafts folder whose remaining journals it lists (empty: none).
fn cleanup_script(local: &Path, drafts: &[PathBuf], remove: bool, notify: bool) -> String {
    let drafts: Vec<String> = drafts.iter().map(|d| d.display().to_string()).collect();
    format!(
        "$Root={}\n$Local={}\n$Drafts={}\n$Remove=${remove}\n$Notify=${notify}\n{}",
        powershell_string(&local.join("BeFeast.Okilum").display().to_string()),
        powershell_string(&local.display().to_string()),
        powershell_string(&drafts.join("\n")),
        include_str!("windows_uninstall_cleanup.ps1")
    )
}

/// A PowerShell expression for `text`, carried as base64 UTF-8: PowerShell
/// also ends single-quoted strings at typographic quotes (`O’Brien`).
fn powershell_string(text: &str) -> String {
    format!(
        "[System.Text.Encoding]::UTF8.GetString([System.Convert]::FromBase64String('{}'))",
        base64_encode(text.as_bytes())
    )
}

/// PowerShell `-EncodedCommand`: base64 of the UTF-16LE script.
fn encoded_command(script: &str) -> String {
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    base64_encode(&bytes)
}

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        for i in 0..4 {
            out.push(if i <= chunk.len() {
                TABLE[(n >> (18 - 6 * i) & 63) as usize] as char
            } else {
                '='
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encoded_command_is_powershell_utf16le_base64() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
        // Checked against Python: base64("ls 'a'".encode("utf-16-le")).
        assert_eq!(encoded_command("ls 'a'"), "bABzACAAJwBhACcA");
    }

    #[test]
    fn windows_cleanup_script_quotes_its_paths_and_covers_shell_records() {
        // A typographic apostrophe ends a single-quoted PowerShell string too.
        let local = Path::new("C:\\Users\\o’brien\\AppData\\Local");
        let drafts = [
            local.join("okilum").join("editor-drafts"),
            PathBuf::from(r"D:\Okilum’s drafts"),
        ];
        let script = cleanup_script(local, &drafts, true, false);
        let root = local.join("BeFeast.Okilum").display().to_string();
        let mut lines = script.lines();
        assert_eq!(
            lines.next(),
            Some(format!("$Root={}", powershell_string(&root)).as_str())
        );
        assert_eq!(
            lines.next(),
            Some(format!("$Local={}", powershell_string(&local.display().to_string())).as_str())
        );
        assert_eq!(
            lines.next(),
            Some(
                format!(
                    "$Drafts={}",
                    powershell_string(&format!("{}\n{}", drafts[0].display(), drafts[1].display()))
                )
                .as_str()
            )
        );
        // Only base64 sits between quotes: no apostrophe of any kind.
        let head: String = script.lines().take(3).collect();
        for quote in ['\u{2018}', '\u{2019}', '\u{201A}', '\u{201B}', '"'] {
            assert!(!head.contains(quote), "{head}");
        }
        assert_eq!(head.matches('\'').count(), 6, "{head}");
        assert_eq!(
            powershell_string("O’Brien"),
            "[System.Text.Encoding]::UTF8.GetString([System.Convert]::FromBase64String('T+KAmUJyaWVu'))"
        );
        assert!(script.contains("Get-ChildItem -LiteralPath $folder"));
        assert!(script.contains("$Drafts -split"));
        assert!(script.contains("MessageBox]::Show($text"));
        assert!(script.contains("\n$Remove=$true\n$Notify=$false\n"));
        let notice_only = cleanup_script(local, &[], false, true);
        assert!(notice_only.contains("FromBase64String(''))\n$Remove=$false\n$Notify=$true\n"));
        for wanted in [
            "velopack_BeFeast.Okilum.log",
            r"Shell\MuiCache",
            r"Compatibility Assistant\Store",
            "ApplicationAssociationToasts",
            r"Search\JumplistData",
            r"Start\TileProperties\W~$id",
            "UserAssist",
        ] {
            assert!(script.contains(wanted), "cleanup misses {wanted}");
        }
    }

    /// #3307: a helper launch that never returns cannot hold the Windows
    /// hook past its budget; it counts as not started and is killed.
    #[cfg(unix)]
    #[test]
    fn a_hanging_helper_launch_is_bounded_and_counts_as_not_started() {
        let limit = std::time::Duration::from_millis(300);
        let started = std::time::Instant::now();
        assert!(!run_bounded(
            std::process::Command::new("/bin/sh").args(["-c", "sleep 30"]),
            limit
        ));
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        assert!(!run_bounded(
            std::process::Command::new("/bin/sh").args(["-c", "exit 1"]),
            limit
        ));
        assert!(!run_bounded(
            &mut std::process::Command::new("/nonexistent/okilum-launcher"),
            limit
        ));
        // Positive control: a launch that succeeds in time.
        assert!(run_bounded(
            std::process::Command::new("/bin/sh").args(["-c", "exit 0"]),
            std::time::Duration::from_secs(5)
        ));
    }
}
