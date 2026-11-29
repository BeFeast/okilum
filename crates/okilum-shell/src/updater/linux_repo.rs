//! Which pacman repository delivers Okilum updates (#1036). The package does
//! not record where it came from, so read the enabled repository sections of
//! pacman's configuration. Both enabled is reported as such, never guessed.
//!
//! Display only (#3331): the result labels About, the version line and the
//! channel name; pacman alone installs and updates the package.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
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

/// What one external command answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Run {
    /// Exit status 0 with this stdout.
    Success(String),
    /// It ran and exited non-zero (for an ownership query: not owned).
    Failure,
    /// The program is not installed.
    Missing,
    /// Timed out or could not be read: nothing is established.
    NoAnswer,
}

/// Runs `program args…`; injectable so tests never start real commands.
pub(crate) type Runner<'a> = &'a dyn Fn(&str, &[&OsStr]) -> Run;

/// About must never wait on a stuck package manager.
const TIMEOUT: Duration = Duration::from_secs(2);

/// The real runner: no stdin, stderr dropped, killed after [`TIMEOUT`].
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn run(program: &str, args: &[&OsStr]) -> Run {
    run_with_timeout(program, args, TIMEOUT)
}

fn run_with_timeout(program: &str, args: &[&OsStr], timeout: Duration) -> Run {
    use std::io::Read;
    use std::process::{Command, Stdio};
    let mut child = match Command::new(program)
        .args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Run::Missing,
        Err(_) => return Run::NoAnswer,
    };
    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Run::NoAnswer;
    };
    // Read on a helper thread so a full pipe cannot stall the child and a
    // stuck child cannot stall the caller.
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut out = Vec::new();
        let _ = send.send(stdout.read_to_end(&mut out).map(|_| out));
    });
    let deadline = std::time::Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Run::NoAnswer;
            }
        }
    };
    let remaining = deadline.saturating_duration_since(std::time::Instant::now());
    let Ok(Ok(out)) = receive.recv_timeout(remaining.max(Duration::from_millis(100))) else {
        return Run::NoAnswer;
    };
    if status.success() {
        Run::Success(String::from_utf8_lossy(&out).into_owned())
    } else {
        Run::Failure
    }
}

/// Enabled `[okilum-beta]` / `[okilum-stable]` section headers of one file;
/// commented lines do not count, `Include` is not followed.
#[cfg(test)]
pub(crate) fn parse(conf: &str) -> Source {
    Source::from_repos(sections(conf).iter().map(String::as_str))
}

/// pacman's own view, Include files resolved (`pacman-conf --repo-list`);
/// without it, the file is read and its `Include` lines followed.
pub(crate) fn detect(conf: &Path, run: Runner, read: &dyn Fn(&Path) -> Option<String>) -> Source {
    if let Run::Success(list) = run("pacman-conf", &[OsStr::new("--repo-list")]) {
        return Source::from_repos(list.lines().map(str::trim));
    }
    let mut repos = Vec::new();
    collect(conf, read, 0, &mut repos);
    Source::from_repos(repos.iter().map(String::as_str))
}

/// The meaningful part of a pacman.conf line: `#` starts a comment.
fn content(line: &str) -> &str {
    line.split('#').next().unwrap_or("").trim()
}

fn section(line: &str) -> Option<&str> {
    content(line)
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .map(str::trim)
}

#[cfg(test)]
fn sections(conf: &str) -> Vec<String> {
    conf.lines()
        .filter_map(section)
        .map(str::to_owned)
        .collect()
}

fn include(line: &str) -> Option<&str> {
    let (key, value) = content(line).split_once('=')?;
    (key.trim() == "Include").then_some(value.trim())
}

/// Sections of `path` and of every file it includes, as pacman parses them
/// (an included file may open its own sections). Bounded against loops.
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

/// pacman expands `Include` with glob(3); this handles a `*` / `?` pattern
/// in the last component, which covers `/etc/pacman.d/*.conf`.
fn expand(target: &Path) -> Vec<PathBuf> {
    let name = target.file_name().and_then(OsStr::to_str).unwrap_or("");
    if !name.contains(['*', '?']) {
        return vec![target.to_owned()];
    }
    let Some(dir) = target.parent() else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(OsStr::to_str)
                .is_some_and(|file| !file.starts_with('.') && wildcard(name, file))
        })
        .collect();
    files.sort();
    files
}

fn wildcard(pattern: &str, text: &str) -> bool {
    match pattern.chars().next() {
        None => text.is_empty(),
        Some('*') => (0..=text.len())
            .filter(|&i| text.is_char_boundary(i))
            .any(|i| wildcard(&pattern[1..], &text[i..])),
        Some(first) => {
            let mut chars = text.chars();
            match chars.next() {
                Some(c) if first == '?' || c == first => {
                    wildcard(&pattern[first.len_utf8()..], chars.as_str())
                }
                _ => false,
            }
        }
    }
}

/// Read once per launch.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn current() -> Source {
    static SOURCE: std::sync::OnceLock<Source> = std::sync::OnceLock::new();
    *SOURCE.get_or_init(|| {
        detect(Path::new("/etc/pacman.conf"), &run, &|path| {
            std::fs::read_to_string(path).ok()
        })
    })
}

#[cfg(test)]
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
        for answer in [Run::Failure, Run::Missing, Run::NoAnswer] {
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
        assert!(wildcard("*.conf", "a.conf") && !wildcard("*.conf", "a.conf.pacnew"));
        assert!(wildcard("?.c*", "a.conf") && !wildcard("?.c*", "ab.conf"));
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
            Run::Failure
        );
    }
}
