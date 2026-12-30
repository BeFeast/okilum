//! Linux package ownership and repository labels for the version line (#3331).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SystemRepo {
    Beta,
    Stable,
    Both,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandOutcome {
    Success(String),
    Failure {
        code: Option<i32>,
        stdout: String,
        stderr: String,
    },
    Missing,
    NoAnswer,
}

#[cfg(target_os = "linux")]
pub type Runner<'a> = &'a dyn Fn(&str, &[&std::ffi::OsStr]) -> CommandOutcome;

pub struct LinuxInstall<'a> {
    pub kind: std::borrow::Cow<'a, str>,
    pub repo: Option<SystemRepo>,
}

/// Preserve non-system channel labels, including development and Sprint.
#[cfg(target_os = "linux")]
pub fn map_channel<'a>(channel: &'a str, install: Option<&LinuxInstall<'_>>) -> &'a str {
    if !matches!(
        channel,
        "Beta" | "Stable" | "Beta and Stable" | "System packages"
    ) {
        return channel;
    }
    let Some(install) = install else {
        return channel;
    };
    match install.repo {
        Some(SystemRepo::Beta) => "Beta",
        Some(SystemRepo::Stable) => "Stable",
        Some(SystemRepo::Both) => "Beta and Stable",
        _ => "System packages",
    }
}

#[derive(Debug, PartialEq, Eq)]
#[cfg(any(target_os = "linux", test))]
pub enum Owner {
    Pacman(String),
    Deb(String),
    Rpm(String),
    NotOwned,
    Unknown,
}

#[cfg(target_os = "linux")]
type OwnerQuery<'a> = (&'a str, Vec<&'a std::ffi::OsStr>, fn(String) -> Owner);

#[cfg(target_os = "linux")]
pub fn owner(exe: &std::path::Path, run: Runner<'_>) -> Owner {
    use std::ffi::OsStr;
    let exe = exe.as_os_str();
    let queries: [OwnerQuery; 3] = [
        ("pacman", vec![OsStr::new("-Qqo"), exe], Owner::Pacman),
        ("dpkg-query", vec![OsStr::new("-S"), exe], Owner::Deb),
        (
            "rpm",
            vec![
                OsStr::new("-qf"),
                OsStr::new("--qf"),
                OsStr::new("%{NAME}\\n"),
                exe,
            ],
            Owner::Rpm,
        ),
    ];
    let (mut missed, mut unknown) = (false, false);
    for (program, args, owned) in queries {
        match run(program, &args) {
            CommandOutcome::Success(out) => {
                let name = if program == "dpkg-query" {
                    dpkg_owner(&out, exe)
                } else {
                    let name = out.trim();
                    (!name.is_empty() && !name.contains(char::is_whitespace)).then_some(name)
                };
                if let Some(name) = name {
                    return owned(name.to_owned());
                }
                unknown = true;
            }
            CommandOutcome::Failure {
                code: Some(1),
                stdout,
                stderr,
            } if definite_miss(program, exe, &stdout, &stderr) => missed = true,
            CommandOutcome::Failure { .. } | CommandOutcome::NoAnswer => unknown = true,
            CommandOutcome::Missing => {}
        }
    }
    if missed && !unknown {
        Owner::NotOwned
    } else {
        Owner::Unknown
    }
}

#[cfg(target_os = "linux")]
fn dpkg_owner<'a>(output: &'a str, exe: &std::ffi::OsStr) -> Option<&'a str> {
    let path = exe.to_str()?;
    let mut packages = output.lines().filter_map(|line| {
        let (package, reported) = line.split_once(": ")?;
        (reported == path).then_some(package)
    });
    let package = packages.next()?;
    (!package.is_empty()
        && !package.contains(|c: char| c.is_whitespace() || c == ',')
        && packages.next().is_none())
    .then_some(package)
}

#[cfg(target_os = "linux")]
fn definite_miss(program: &str, exe: &std::ffi::OsStr, stdout: &str, stderr: &str) -> bool {
    let Some(path) = exe.to_str() else {
        return false;
    };
    let expected = match program {
        "pacman" => format!("error: No package owns {path}"),
        "dpkg-query" => format!("dpkg-query: no path found matching pattern {path}"),
        "rpm" => format!("file {path} is not owned by any package"),
        _ => return false,
    };
    (stdout.is_empty() && stderr.trim_end_matches('\n') == expected)
        || (program == "rpm" && stderr.is_empty() && stdout.trim_end_matches('\n') == expected)
}

#[cfg(target_os = "linux")]
pub fn linux_install_kind(
    exe: Option<&std::path::Path>,
    run: Runner<'_>,
    repo: impl FnOnce() -> SystemRepo,
) -> std::borrow::Cow<'static, str> {
    let Some(exe) = exe else {
        return "binary (package owner not determined)".into();
    };
    match owner(exe, run) {
        Owner::Pacman(name) => {
            let kind = match repo() {
                SystemRepo::Beta => "pacman okilum-beta",
                SystemRepo::Stable => "pacman okilum-stable",
                SystemRepo::Both => "pacman okilum-beta and okilum-stable",
                SystemRepo::Unknown => "pacman package",
            };
            if name == "okilum" {
                kind.into()
            } else {
                format!("{kind} {name}").into()
            }
        }
        Owner::Deb(name) => format!("deb package {name}").into(),
        Owner::Rpm(name) => format!("rpm package {name}").into(),
        Owner::NotOwned => "standalone binary".into(),
        Owner::Unknown => "binary (package owner not determined)".into(),
    }
}
