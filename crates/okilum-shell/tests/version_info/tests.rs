//! Moved from `okilum-shell/src/version_info.rs` (#3241).
use ::core::prelude::v1::test;
use okilum_shell::reader_harness::{
    architecture_label, package, package_part, platform, report, report_with,
};
use okilum_shell_platform::linux_install_display::{
    linux_install_kind, map_channel, owner, CommandOutcome, LinuxInstall, Owner, SystemRepo,
};
use okilum_shell_platform::version_line::{
    arch_name, build_part, channel_label, differing_package, source_commit,
};
use std::ffi::OsStr;
use std::path::Path;

#[test]
fn report_is_one_line_with_every_part() {
    let line = report();
    assert!(!line.contains('\n'), "{line}");
    assert!(line.starts_with("Okilum "), "{line}");
    for part in [" (build ", " — ", " — source "] {
        assert!(line.contains(part), "{part}: {line}");
    }
    assert!(line.contains(arch()), "{line}");
    assert!(platform().ends_with(arch()));
}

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
    use crate::updater::linux_repo::Source;

    for (repo, expected) in [
        (Some(Source::Beta), "Beta"),
        (Some(Source::Stable), "Stable"),
        (Some(Source::Both), "Beta and Stable"),
        (Some(Source::Unknown), "System packages"),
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
    use crate::updater::linux_repo::{Run, Source};
    use std::ffi::OsStr;
    use std::path::Path;
    let pacman_owns = |program: &str, args: &[&OsStr]| match program {
        "pacman" if args.last() == Some(&OsStr::new("/opt/okilum/okilum")) => {
            Run::Success("okilum\n".into())
        }
        "pacman" => Run::Failure {
            code: Some(1),
            stdout: String::new(),
            stderr: format!(
                "error: No package owns {}\n",
                args.last().unwrap().to_string_lossy()
            ),
        },
        _ => Run::Missing,
    };
    assert_eq!(
        linux_install_kind(Some(Path::new("/opt/okilum/okilum")), &pacman_owns, || {
            Source::Beta
        }),
        "pacman okilum-beta",
        "a package-owned binary outside /usr/bin is not standalone"
    );
    assert_eq!(
        linux_install_kind(Some(Path::new("/opt/okilum/okilum")), &pacman_owns, || {
            Source::Unknown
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
        "dpkg-query" => Run::Success("okilum: /usr/bin/okilum\n".into()),
        _ => Run::Missing,
    };
    assert_eq!(
        linux_install_kind(Some(Path::new("/usr/bin/okilum")), &deb, || Source::Unknown),
        "deb package okilum"
    );
    let rpm = |program: &str, _: &[&OsStr]| match program {
        "rpm" => Run::Success("okilum\n".into()),
        _ => Run::Missing,
    };
    assert_eq!(
        linux_install_kind(Some(Path::new("/usr/bin/okilum")), &rpm, || Source::Unknown),
        "rpm package okilum"
    );
    let git = |_: &str, _: &[&OsStr]| Run::Success("okilum-git\n".into());
    assert_eq!(
        linux_install_kind(Some(Path::new("/usr/bin/okilum")), &git, || Source::Stable),
        "pacman okilum-stable okilum-git"
    );
}

/// #3331: a timed-out query establishes nothing; /usr/bin/okilum alone is
/// not taken as proof of a pacman package, nor of a standalone binary.
#[cfg(target_os = "linux")]
#[test]
fn issue3331_unanswered_ownership_is_not_guessed() {
    use crate::updater::linux_repo::{Run, Source};
    use std::ffi::OsStr;
    use std::path::Path;
    let stuck = |program: &str, _: &[&OsStr]| match program {
        "pacman" => Run::NoAnswer,
        _ => Run::Missing,
    };
    let kind = linux_install_kind(Some(Path::new("/usr/bin/okilum")), &stuck, || Source::Beta);
    assert_eq!(kind, "binary (package owner not determined)");
    assert_eq!(
        linux_install_kind(None, &stuck, || Source::Beta),
        "binary (package owner not determined)"
    );
    let none = |_: &str, _: &[&OsStr]| Run::Missing;
    assert_eq!(
        linux_install_kind(Some(Path::new("/usr/bin/okilum")), &none, || Source::Beta),
        "binary (package owner not determined)",
        "no package manager answered"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn issue3331_dpkg_requires_one_exact_undiverted_owner() {
    use crate::updater::linux_repo::Run;
    use std::{ffi::OsStr, path::Path};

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
            "dpkg-query" => Run::Success(output.into()),
            _ => Run::Missing,
        };
        assert_eq!(owner(path, &run), expected, "{output}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn issue3331_database_error_is_not_a_definite_miss() {
    use crate::updater::linux_repo::Run;
    use std::{ffi::OsStr, path::Path};

    let run = |program: &str, _: &[&OsStr]| match program {
        "dpkg-query" => Run::Failure {
            code: Some(2),
            stdout: String::new(),
            stderr: "dpkg-query: error: reading package database\n".into(),
        },
        "pacman" => Run::Failure {
            code: Some(1),
            stdout: String::new(),
            stderr: "error: No package owns /opt/okilum\n".into(),
        },
        _ => Run::Missing,
    };
    assert_eq!(owner(Path::new("/opt/okilum"), &run), Owner::Unknown);
}

#[test]
fn parts_are_named_for_people() {
    assert_eq!(channel("Beta"), "beta channel");
    assert_eq!(channel("Development"), "development");
    assert_eq!(arch_name("aarch64", false), "arm64");
    assert_eq!(arch_name("x86_64", true), "x64");
    assert_eq!(arch_name("x86_64", false), "x86_64");
    assert_eq!(
        source("beed5ef1a2b3c4d5e6f708192a3b4c5d6e7f8091"),
        "beed5ef1"
    );
    assert_eq!(source("unknown (development)"), "unknown (development)");
    assert_eq!(
        build_part("5068", None, "portable", "portable"),
        "build 5068"
    );
    // Positive control: a real channel stays next to the build.
    assert_eq!(
        build_part("5068", None, "beta channel", "installer"),
        "build 5068, beta channel"
    );
}

/// A re-signed stable build: binaries 0.1.12166 inside package 0.1.12401
/// (#1319). Both numbers are named; equal ones are said once.
#[test]
fn a_package_apart_from_the_build_is_named() {
    assert_eq!(
        differing_package("0.1.12166", Some("0.1.12401".into())).as_deref(),
        Some("0.1.12401")
    );
    assert_eq!(
        build_part("12166", Some("0.1.12401"), "stable channel", "installer"),
        "build 12166, package 0.1.12401, stable channel"
    );
    // Controls: the same version, an empty manifest and no install say nothing.
    assert_eq!(
        differing_package("0.1.12166", Some("0.1.12166".into())),
        None
    );
    assert_eq!(differing_package("0.1.12166", Some(String::new())), None);
    assert_eq!(differing_package("0.1.12166", None), None);
    // Mac and Linux have no package version of their own.
    if !cfg!(windows) {
        assert_eq!(package(), None);
        assert_eq!(package_part(), "");
        let line = report_with(package().as_deref(), "Development");
        let build = env!("OKILUM_BUILD_VERSION");
        assert!(
            line.contains(&format!(" (build {build}, development) — ")),
            "{line}"
        );
    }
}
