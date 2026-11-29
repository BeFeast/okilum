//! Which pacman repository delivers Okilum updates (#1036). The package does
//! not record where it came from, so read the enabled repository sections of
//! pacman's configuration. Both enabled is reported as such, never guessed.
//!
//! The updater uses the primary config only. The package probes are used
//! separately for display in About and the copied version line.

#[cfg(target_os = "linux")]
use std::ffi::OsStr;
#[cfg(target_os = "linux")]
use std::path::{Path, PathBuf};
#[cfg(target_os = "linux")]
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Source {
    Beta,
    Stable,
    /// Both repositories are enabled (docs/linux-releases.md says not to).
    Both,
    /// Neither section found: another distribution, a manual install, or
    /// a configuration this check cannot read.
    Unknown,
}

#[cfg(target_os = "linux")]
impl Source {
    fn from_repos<'a>(repos: impl IntoIterator<Item = &'a str>) -> Self {
        let (mut beta, mut stable) = (false, false);
        for repo in repos {
            match repo {
                "okilum-beta" => beta = true,
                "okilum-stable" => stable = true,
                _ => {}
            }
        }
        match (beta, stable) {
            (true, true) => Source::Both,
            (true, false) => Source::Beta,
            (false, true) => Source::Stable,
            (false, false) => Source::Unknown,
        }
    }
}

/// Enabled `[okilum-beta]` / `[okilum-stable]` section headers; commented
/// lines do not count.
pub(crate) fn parse(conf: &str) -> Source {
    let (mut beta, mut stable) = (false, false);
    for line in conf.lines().map(str::trim) {
        match line {
            "[okilum-beta]" => beta = true,
            "[okilum-stable]" => stable = true,
            _ => {}
        }
    }
    match (beta, stable) {
        (true, true) => Source::Both,
        (true, false) => Source::Beta,
        (false, true) => Source::Stable,
        (false, false) => Source::Unknown,
    }
}

/// Read once per launch.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn current() -> Source {
    static SOURCE: std::sync::OnceLock<Source> = std::sync::OnceLock::new();
    *SOURCE.get_or_init(|| {
        std::fs::read_to_string("/etc/pacman.conf")
            .map(|conf| parse(&conf))
            .unwrap_or(Source::Unknown)
    })
}

/// What one external command answered.
#[cfg(target_os = "linux")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Run {
    Success(String),
    Failure {
        code: Option<i32>,
        stdout: String,
        stderr: String,
    },
    Missing,
    NoAnswer,
}

/// Runs `program args…`; injectable for tests.
#[cfg(target_os = "linux")]
pub(crate) type Runner<'a> = &'a dyn Fn(&str, &[&OsStr]) -> Run;

#[cfg(target_os = "linux")]
const TIMEOUT: Duration = Duration::from_secs(2);

#[cfg(target_os = "linux")]
pub(crate) fn run(program: &str, args: &[&OsStr]) -> Run {
    run_with_timeout(program, args, TIMEOUT)
}

#[cfg(target_os = "linux")]
fn run_with_timeout(program: &str, args: &[&OsStr], timeout: Duration) -> Run {
    use std::process::{Command, Stdio};
    use std::time::Instant;

    let deadline = Instant::now() + timeout;
    let mut child = match Command::new(program)
        .args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Run::Missing,
        Err(_) => return Run::NoAnswer,
    };
    // Drain both pipes so a full pipe cannot stall the child.
    let stdout = read_pipe(child.stdout.take().expect("piped stdout"));
    let stderr = read_pipe(child.stderr.take().expect("piped stderr"));
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Run::NoAnswer;
            }
        }
    };
    let read = |pipe: std::sync::mpsc::Receiver<Option<String>>| {
        pipe.recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .ok()
            .flatten()
    };
    let (Some(stdout), Some(stderr)) = (read(stdout), read(stderr)) else {
        return Run::NoAnswer;
    };
    if status.success() {
        Run::Success(stdout)
    } else {
        Run::Failure {
            code: status.code(),
            stdout,
            stderr,
        }
    }
}

#[cfg(target_os = "linux")]
fn read_pipe(
    mut pipe: impl std::io::Read + Send + 'static,
) -> std::sync::mpsc::Receiver<Option<String>> {
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let output = pipe
            .read_to_end(&mut bytes)
            .ok()
            .and_then(|_| String::from_utf8(bytes).ok());
        let _ = send.send(output);
    });
    receive
}

/// pacman's own view, Include files resolved (`pacman-conf --repo-list`);
/// without it, the file is read and its `Include` lines followed.
#[cfg(target_os = "linux")]
pub(crate) fn detect(conf: &Path, run: Runner, read: &dyn Fn(&Path) -> Option<String>) -> Source {
    if let Run::Success(list) = run("pacman-conf", &[OsStr::new("--repo-list")]) {
        return Source::from_repos(list.lines().map(str::trim));
    }
    let mut repos = Vec::new();
    collect(conf, read, 0, &mut repos);
    Source::from_repos(repos.iter().map(String::as_str))
}

/// The meaningful part of a pacman.conf line: `#` starts a comment.
#[cfg(target_os = "linux")]
fn content(line: &str) -> &str {
    line.split('#').next().unwrap_or("").trim()
}

#[cfg(target_os = "linux")]
fn section(line: &str) -> Option<&str> {
    content(line)
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .map(str::trim)
}

#[cfg(target_os = "linux")]
fn include(line: &str) -> Option<&str> {
    let (key, value) = content(line).split_once('=')?;
    (key.trim() == "Include").then_some(value.trim())
}

/// Sections of `path` and of every file it includes, as pacman parses them
/// (an included file may open its own sections). Bounded against loops.
#[cfg(target_os = "linux")]
fn collect(path: &Path, read: &dyn Fn(&Path) -> Option<String>, depth: u8, out: &mut Vec<String>) {
    if depth > 8 {
        return;
    }
    let Some(text) = read(path) else { return };
    for line in text.lines() {
        if let Some(name) = section(line) {
            out.push(name.to_owned());
        } else if let Some(target) = include(line) {
            for file in expand(Path::new(target)) {
                collect(&file, read, depth + 1, out);
            }
        }
    }
}

/// Use the same glob(3) flags as pacman, including literal fallback when
/// no path matches the pattern.
#[cfg(target_os = "linux")]
fn expand(target: &Path) -> Vec<PathBuf> {
    use std::ffi::{CStr, CString};
    use std::os::unix::ffi::OsStrExt;

    let Ok(pattern) = CString::new(target.as_os_str().as_bytes()) else {
        return Vec::new();
    };
    // SAFETY: glob receives a NUL-terminated pattern and an initialized output
    // buffer. Each path is copied before globfree releases the allocation.
    unsafe {
        let mut paths: libc::glob_t = std::mem::zeroed();
        let status = libc::glob(pattern.as_ptr(), libc::GLOB_NOCHECK, None, &mut paths);
        let files = if status == 0 {
            (0..paths.gl_pathc)
                .map(|index| {
                    let path = CStr::from_ptr(*paths.gl_pathv.add(index));
                    PathBuf::from(OsStr::from_bytes(path.to_bytes()))
                })
                .collect()
        } else {
            Vec::new()
        };
        libc::globfree(&mut paths);
        files
    }
}

#[cfg(all(target_os = "linux", test))]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;
    use std::collections::HashMap;

    #[test]
    fn sections_name_the_repository() {
        let base = "[options]\nHoldPkg = pacman\n\n[core]\nInclude = /etc/pacman.d/mirrorlist\n";
        assert_eq!(
            parse(base),
            Source::Unknown,
            "positive control: none configured"
        );
        let beta = format!(
            "{base}\n[okilum-beta]\nSigLevel = Required DatabaseRequired\n\
             Server = https://updates.befeast.com/okilum/arch/beta/$arch\n"
        );
        assert_eq!(parse(&beta), Source::Beta);
        assert_eq!(
            parse(&beta.replace("okilum-beta", "okilum-stable")),
            Source::Stable
        );
        assert_eq!(
            parse(&format!("{beta}\n  [okilum-stable]  \nServer = x\n")),
            Source::Both,
            "both enabled is reported, not resolved"
        );
        assert_eq!(
            parse(&format!("{base}\n#[okilum-beta]\n#Server = x\n")),
            Source::Unknown,
            "a commented-out section is not enabled"
        );
    }

    fn no_commands(_: &str, _: &[&OsStr]) -> Run {
        Run::Missing
    }

    fn files(map: &[(&str, &str)]) -> impl Fn(&Path) -> Option<String> {
        let map: HashMap<PathBuf, String> = map
            .iter()
            .map(|(path, text)| (PathBuf::from(path), (*text).to_owned()))
            .collect();
        move |path| map.get(path).cloned()
    }

    const MAIN: &str = "[options]\nHoldPkg = pacman\n\n[core]\n\
                        Include = /etc/pacman.d/mirrorlist\n\
                        Include = /etc/pacman.d/okilum.conf\n";

    /// #3331: the section lives in an included file, which pacman reads.
    #[test]
    fn issue3331_section_in_an_include_file_is_detected() {
        let read = files(&[
            ("/etc/pacman.conf", MAIN),
            (
                "/etc/pacman.d/mirrorlist",
                "Server = https://mirror/$repo\n",
            ),
            (
                "/etc/pacman.d/okilum.conf",
                "[okilum-beta]\nServer = https://x/beta/$arch\n",
            ),
        ]);
        assert_eq!(
            parse(MAIN),
            Source::Unknown,
            "control: the main file alone names no okilum section"
        );
        assert_eq!(
            detect(Path::new("/etc/pacman.conf"), &no_commands, &read),
            Source::Beta
        );
        let commented = MAIN.replace(
            "Include = /etc/pacman.d/okilum.conf",
            "#Include = /etc/pacman.d/okilum.conf",
        );
        let read_commented = files(&[
            ("/etc/pacman.conf", &commented),
            ("/etc/pacman.d/okilum.conf", "[okilum-beta]\n"),
        ]);
        assert_eq!(
            detect(Path::new("/etc/pacman.conf"), &no_commands, &read_commented),
            Source::Unknown,
            "a commented-out Include is not followed"
        );
        let looping = files(&[("/a", "Include = /a\n[okilum-stable]\n")]);
        assert_eq!(
            detect(Path::new("/a"), &no_commands, &looping),
            Source::Stable,
            "an Include loop ends"
        );
    }

    /// #3331: pacman-conf resolves the configuration, Include files included.
    #[test]
    fn issue3331_pacman_conf_repo_list_wins() {
        let seen = std::cell::RefCell::new(Vec::new());
        let run = |program: &str, args: &[&OsStr]| {
            seen.borrow_mut().push(format!("{program} {args:?}"));
            Run::Success("core\nextra\nokilum-stable\n".into())
        };
        let unreadable = |_: &Path| None;
        assert_eq!(
            detect(Path::new("/etc/pacman.conf"), &run, &unreadable),
            Source::Stable
        );
        assert_eq!(seen.borrow().as_slice(), ["pacman-conf [\"--repo-list\"]"]);
        let none = |_: &str, _: &[&OsStr]| Run::Success("core\nextra\n".into());
        assert_eq!(
            detect(Path::new("/etc/pacman.conf"), &none, &unreadable),
            Source::Unknown
        );
    }

    /// pacman-conf failing or hanging falls back to reading the files; with
    /// nothing readable the answer is Unknown, never a guess.
    #[test]
    fn issue3331_no_answer_is_unknown_not_a_guess() {
        let read = files(&[("/etc/pacman.conf", "[options]\n[okilum-beta]\n")]);
        for answer in [
            Run::Failure {
                code: Some(1),
                stdout: String::new(),
                stderr: String::new(),
            },
            Run::Missing,
            Run::NoAnswer,
        ] {
            let run = |_: &str, _: &[&OsStr]| answer.clone();
            assert_eq!(
                detect(Path::new("/etc/pacman.conf"), &run, &read),
                Source::Beta,
                "{answer:?} falls back to the file"
            );
            assert_eq!(
                detect(Path::new("/etc/pacman.conf"), &run, &|_| None),
                Source::Unknown,
                "{answer:?} and no file is unknown"
            );
        }
    }

    #[test]
    fn issue3331_include_glob_expands_in_order() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("10-okilum.conf"), "[okilum-beta]\n").unwrap();
        std::fs::write(dir.path().join("20-other.conf"), "[okilum-stable]\n").unwrap();
        std::fs::write(dir.path().join("okilum.conf.pacnew"), "[okilum-stable]\n").unwrap();
        let pattern = dir.path().join("*-okilum.conf");
        let main = format!("[options]\nInclude = {}\n", pattern.display());
        let read = |path: &Path| {
            if path == Path::new("/etc/pacman.conf") {
                Some(main.clone())
            } else {
                std::fs::read_to_string(path).ok()
            }
        };
        assert_eq!(
            detect(Path::new("/etc/pacman.conf"), &no_commands, &read),
            Source::Beta,
            "only files matching the pattern are read"
        );
    }

    #[test]
    fn issue3331_include_globs_match_directory_components_and_classes() {
        let dir = tempfile::tempdir().unwrap();
        for (name, repo) in [("active", "okilum-beta"), ("backup", "okilum-stable")] {
            let subdir = dir.path().join(name);
            std::fs::create_dir(&subdir).unwrap();
            std::fs::write(subdir.join("okilum1.conf"), format!("[{repo}]\n")).unwrap();
            std::fs::write(subdir.join("okilum9.conf"), "[okilum-stable]\n").unwrap();
        }
        let conf = dir.path().join("pacman.conf");
        let pattern = dir.path().join("[a]*/okilum[12].conf");
        let primary = format!("[options]\nInclude = {}\n", pattern.display());
        std::fs::write(&conf, &primary).unwrap();
        assert_eq!(
            parse(&primary),
            Source::Unknown,
            "updater uses the primary file"
        );
        assert_eq!(
            detect(&conf, &no_commands, &|path| std::fs::read_to_string(path)
                .ok()),
            Source::Beta,
            "About follows the matching Include"
        );
    }

    /// The real runner returns within its timeout from a stuck command.
    #[cfg(unix)]
    #[test]
    fn issue3331_runner_times_out_and_reports_missing() {
        let started = std::time::Instant::now();
        assert_eq!(
            run_with_timeout("sleep", &[OsStr::new("30")], Duration::from_millis(200)),
            Run::NoAnswer
        );
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(
            run_with_timeout("okilum-no-such-command-3331", &[], TIMEOUT),
            Run::Missing
        );
        assert_eq!(
            run_with_timeout("sh", &[OsStr::new("-c"), OsStr::new("echo hi")], TIMEOUT),
            Run::Success("hi\n".into()),
            "positive control: a quick command answers"
        );
        assert_eq!(
            run_with_timeout("sh", &[OsStr::new("-c"), OsStr::new("exit 1")], TIMEOUT),
            Run::Failure {
                code: Some(1),
                stdout: String::new(),
                stderr: String::new()
            }
        );
    }
}
