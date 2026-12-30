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

/// Who owns the running executable, asked of the package managers
/// themselves (#3331) rather than inferred from its path.
#[derive(Debug, PartialEq, Eq)]
#[cfg(any(target_os = "linux", test))]
pub enum Owner {
    Pacman(String),
    Deb(String),
    Rpm(String),
    /// Every package manager present said it does not own the file.
    NotOwned,
    /// A query timed out or could not be read; nothing is established.
    Unknown,
}

/// One package-manager ownership query: program, arguments, owner constructor.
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
    // Diversions and multiple owners are ambiguous. A multiarch suffix is
    // part of the package identity and is preserved.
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
    // A database error (including one printed alongside a miss) leaves
    // ownership unresolved.
    (stdout.is_empty() && stderr.trim_end_matches('\n') == expected)
        || (program == "rpm" && stderr.is_empty() && stdout.trim_end_matches('\n') == expected)
}

/// Linux install kind outside an AppImage: the owning package, with the
/// pacman repository only when the configuration names one.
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

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;
    use std::ffi::OsStr;
    use std::path::Path;

    #[cfg(target_os = "linux")]
    #[test]
    fn issue3331_uncached_display_preserves_the_channel() {
        // Startup diagnostics and an immediate Copy can run before the probe finishes.
        for name in ["Beta", "Stable", "Beta and Stable", "System packages"] {
            assert_eq!(map_channel(name, None), name);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn issue3331_cached_display_uses_the_detected_repo_for_system_channels() {
        for (repo, expected) in [
            (Some(SystemRepo::Beta), "Beta"),
            (Some(SystemRepo::Stable), "Stable"),
            (Some(SystemRepo::Both), "Beta and Stable"),
            (Some(SystemRepo::Unknown), "System packages"),
            (None, "System packages"),
        ] {
            let install = LinuxInstall {
                kind: "binary".into(),
                repo,
            };
            assert_eq!(map_channel("Beta", Some(&install)), expected);
            assert_eq!(map_channel("Sprint", Some(&install)), "Sprint");
        }
    }

    /// #3331: ownership comes from the package manager, not the path.
    #[cfg(target_os = "linux")]
    #[test]
    fn issue3331_install_kind_from_package_ownership() {
        let pacman_owns = |program: &str, args: &[&OsStr]| match program {
            "pacman" if args.last() == Some(&OsStr::new("/opt/okilum/okilum")) => {
                CommandOutcome::Success("okilum\n".into())
            }
            "pacman" => CommandOutcome::Failure {
                code: Some(1),
                stdout: String::new(),
                stderr: format!(
                    "error: No package owns {}\n",
                    args.last().unwrap().to_string_lossy()
                ),
            },
            _ => CommandOutcome::Missing,
        };
        assert_eq!(
            linux_install_kind(Some(Path::new("/opt/okilum/okilum")), &pacman_owns, || {
                SystemRepo::Beta
            }),
            "pacman okilum-beta",
            "a package-owned binary outside /usr/bin is not standalone"
        );
        assert_eq!(
            linux_install_kind(Some(Path::new("/opt/okilum/okilum")), &pacman_owns, || {
                SystemRepo::Unknown
            }),
            "pacman package",
            "no configured repository: only the package is said"
        );
        assert_eq!(
            linux_install_kind(Some(Path::new("/home/u/okilum")), &pacman_owns, || {
                panic!("an unowned binary does not read the repository")
            }),
            "standalone binary",
            "control: pacman ran and does not own it"
        );
        let deb = |program: &str, _: &[&OsStr]| match program {
            "dpkg-query" => CommandOutcome::Success("okilum: /usr/bin/okilum\n".into()),
            _ => CommandOutcome::Missing,
        };
        assert_eq!(
            linux_install_kind(Some(Path::new("/usr/bin/okilum")), &deb, || {
                SystemRepo::Unknown
            }),
            "deb package okilum"
        );
        let rpm = |program: &str, _: &[&OsStr]| match program {
            "rpm" => CommandOutcome::Success("okilum\n".into()),
            _ => CommandOutcome::Missing,
        };
        assert_eq!(
            linux_install_kind(Some(Path::new("/usr/bin/okilum")), &rpm, || {
                SystemRepo::Unknown
            }),
            "rpm package okilum"
        );
        let git = |_: &str, _: &[&OsStr]| CommandOutcome::Success("okilum-git\n".into());
        assert_eq!(
            linux_install_kind(Some(Path::new("/usr/bin/okilum")), &git, || {
                SystemRepo::Stable
            }),
            "pacman okilum-stable okilum-git"
        );
    }

    /// #3331: a timed-out query establishes nothing; /usr/bin/okilum alone is
    /// not taken as proof of a pacman package, nor of a standalone binary.
    #[cfg(target_os = "linux")]
    #[test]
    fn issue3331_unanswered_ownership_is_not_guessed() {
        let stuck = |program: &str, _: &[&OsStr]| match program {
            "pacman" => CommandOutcome::NoAnswer,
            _ => CommandOutcome::Missing,
        };
        let kind = linux_install_kind(Some(Path::new("/usr/bin/okilum")), &stuck, || {
            SystemRepo::Beta
        });
        assert_eq!(kind, "binary (package owner not determined)");
        assert_eq!(
            linux_install_kind(None, &stuck, || SystemRepo::Beta),
            "binary (package owner not determined)"
        );
        let none = |_: &str, _: &[&OsStr]| CommandOutcome::Missing;
        assert_eq!(
            linux_install_kind(Some(Path::new("/usr/bin/okilum")), &none, || {
                SystemRepo::Beta
            }),
            "binary (package owner not determined)",
            "no package manager answered"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn issue3331_dpkg_requires_one_exact_undiverted_owner() {
        let path = Path::new("/opt/okilum-*/okilum");
        for (output, expected) in [
            ("other: /opt/okilum-real/okilum\n", Owner::Unknown),
            (
                "diversion by other from: /opt/okilum-*/okilum\n",
                Owner::Unknown,
            ),
            (
                "diversion by other from: /opt/okilum-*/okilum\nokilum: /opt/okilum-*/okilum\n",
                Owner::Unknown,
            ),
            (
                "other: /opt/okilum-real/okilum\nokilum:amd64: /opt/okilum-*/okilum\n",
                Owner::Deb("okilum:amd64".into()),
            ),
        ] {
            let run = |program: &str, _: &[&OsStr]| match program {
                "dpkg-query" => CommandOutcome::Success(output.into()),
                _ => CommandOutcome::Missing,
            };
            assert_eq!(owner(path, &run), expected, "{output}");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn issue3331_database_error_is_not_a_definite_miss() {
        let run = |program: &str, _: &[&OsStr]| match program {
            "dpkg-query" => CommandOutcome::Failure {
                code: Some(2),
                stdout: String::new(),
                stderr: "dpkg-query: error: reading package database\n".into(),
            },
            "pacman" => CommandOutcome::Failure {
                code: Some(1),
                stdout: String::new(),
                stderr: "error: No package owns /opt/okilum\n".into(),
            },
            _ => CommandOutcome::Missing,
        };
        assert_eq!(owner(Path::new("/opt/okilum"), &run), Owner::Unknown);
    }
}
