//! One line that identifies this build in a bug report (#1097): version, build,
//! update channel, OS with its version, architecture, how Okilum was installed
//! and the source commit. About shows a compact form and copies the full line;
//! Help → Copy Version Info and the diagnostic log carry the same line.
use gpui::{App, ClipboardItem, Menu, MenuItem};

gpui::actions!(okilum, [CopyVersionInfo]);

/// What a test build is made of, `main 5fb49b5e + #3107` (#4182): a local build
/// of main plus repairs that are not in it yet. `None` in a published build.
/// It says nothing about updates: the channel and the feed stay as they are.
pub(crate) fn test_build() -> Option<&'static str> {
    Some(env!("OKILUM_TEST_BUILD")).filter(|mark| !mark.is_empty())
}

/// ` · Test build` for the visible one-line forms, else nothing.
pub(crate) fn test_build_part() -> &'static str {
    test_build().map_or("", |_| " · Test build")
}

pub(crate) fn install(cx: &mut App) {
    crate::reader_feedback::install(cx);
    cx.on_action(|_: &CopyVersionInfo, cx| copy(cx));
}

pub(crate) fn copy(cx: &mut App) {
    #[cfg(target_os = "linux")]
    load_linux_install(cx);
    cx.write_to_clipboard(ClipboardItem::new_string(report()));
}

pub(crate) fn help_menu() -> Menu {
    let mut items = vec![
        MenuItem::action("Send feedback…", crate::reader_feedback::SendFeedback),
        MenuItem::action("Copy Version Info", CopyVersionInfo),
        MenuItem::action(
            "Project service storage…",
            crate::reader_service_storage::OpenServiceStorage,
        ),
    ];
    if crate::reader_feedback::sprint::enabled() {
        items.insert(
            0,
            MenuItem::action(
                "Send sprint report",
                crate::reader_feedback::SendSprintReport,
            ),
        );
    }
    Menu {
        name: "Help".into(),
        items,
        disabled: false,
    }
}

/// `Okilum 0.1.10467 (build 10467, beta channel) — macOS 15.6 arm64 — app in
/// /Applications — source beed5ef1`
pub(crate) fn report() -> String {
    report_with(package().as_deref(), crate::updater::channel())
}

/// Format the version line using already-captured updater metadata so callers
/// (such as the startup diagnostic writer thread) can query OS and bundle
/// details off the main thread without racing updater initialization.
pub(crate) fn report_with(package: Option<&str>, channel_name: &str) -> String {
    let install = install_kind();
    #[cfg(target_os = "linux")]
    let channel_name = display_channel(channel_name);
    format!(
        "Okilum {} ({}) — {} {} — {} — source {}{}",
        env!("OKILUM_RELEASE_VERSION"),
        build_part(
            env!("OKILUM_BUILD_VERSION"),
            package,
            &channel(channel_name),
            &install
        ),
        os(),
        arch(),
        install,
        source(env!("OKILUM_SOURCE_COMMIT")),
        test_build()
            .map(|mark| format!(" — test build: {mark}"))
            .unwrap_or_default(),
    )
}

/// `build N, beta channel`; a channel that only repeats the install kind
/// (Windows "portable") is said once, in the install part. A package version
/// apart from the build follows it: `build N, package 0.1.M, …`.
fn build_part(build: &str, package: Option<&str>, channel: &str, install: &str) -> String {
    let build = match package {
        Some(package) => format!("build {build}, package {package}"),
        None => format!("build {build}"),
    };
    if channel == install {
        build
    } else {
        format!("{build}, {channel}")
    }
}

/// The installed package's version, only when it differs from the compiled
/// one: a re-signed Windows build is packaged under a newer number than the
/// binaries inside carry (#1319). Velopack updates by the package version.
pub(crate) fn package() -> Option<String> {
    differing_package(
        env!("OKILUM_RELEASE_VERSION"),
        crate::updater::installed_package(),
    )
}

fn differing_package(compiled: &str, package: Option<String>) -> Option<String> {
    package.filter(|package| !package.is_empty() && package != compiled)
}

/// ` · Package 0.1.M` after the version on the visible lines, else nothing.
pub(crate) fn package_part() -> String {
    package()
        .map(|package| format!(" · Package {package}"))
        .unwrap_or_default()
}

/// The compact form for the visible About line: `macOS arm64`.
pub(crate) fn platform() -> String {
    let os = if cfg!(target_os = "macos") {
        "macOS"
    } else if cfg!(windows) {
        "Windows"
    } else {
        "Linux"
    };
    format!("{os} {}", arch())
}

fn channel(channel: &str) -> String {
    match channel {
        "Beta" | "Stable" => format!("{} channel", channel.to_lowercase()),
        other => other.to_lowercase(),
    }
}

fn arch() -> &'static str {
    arch_name(std::env::consts::ARCH, cfg!(windows))
}

fn arch_name(arch: &'static str, windows: bool) -> &'static str {
    match arch {
        "aarch64" => "arm64",
        "x86_64" if windows => "x64",
        other => other,
    }
}

fn source(commit: &str) -> String {
    if commit.len() >= 8 && commit.bytes().all(|b| b.is_ascii_hexdigit()) {
        commit[..8].to_owned()
    } else {
        commit.to_owned()
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn os() -> String {
    std::fs::read_to_string("/etc/os-release")
        .ok()
        .and_then(|text| os_release_name(&text))
        .unwrap_or_else(|| "Linux".into())
}

/// PRETTY_NAME, else NAME with VERSION_ID; quotes removed.
#[cfg(any(target_os = "linux", test))]
fn os_release_name(text: &str) -> Option<String> {
    let field = |key: &str| {
        text.lines().find_map(|line| {
            let value = line.strip_prefix(key)?.strip_prefix('=')?;
            let value = value.trim().trim_matches('"').trim_matches('\'');
            (!value.is_empty()).then(|| value.to_owned())
        })
    };
    field("PRETTY_NAME").or_else(|| {
        let name = field("NAME")?;
        Some(match field("VERSION_ID") {
            Some(version) => format!("{name} {version}"),
            None => name,
        })
    })
}

#[cfg(target_os = "macos")]
pub(crate) fn os() -> String {
    let version = objc2_foundation::NSProcessInfo::processInfo().operatingSystemVersion();
    if version.patchVersion > 0 {
        format!(
            "macOS {}.{}.{}",
            version.majorVersion, version.minorVersion, version.patchVersion
        )
    } else {
        format!("macOS {}.{}", version.majorVersion, version.minorVersion)
    }
}

#[cfg(windows)]
pub(crate) fn os() -> String {
    let build = windows_value("CurrentBuildNumber");
    let release = windows_value("DisplayVersion");
    windows_name(build.as_deref(), release.as_deref())
}

/// The registry's ProductName still says "Windows 10" on Windows 11, so the
/// name comes from the build number (Windows 11 starts at 22000).
#[cfg(any(windows, test))]
fn windows_name(build: Option<&str>, release: Option<&str>) -> String {
    let number = build.and_then(|b| b.parse::<u32>().ok());
    let mut name = match number {
        Some(n) if n >= 22000 => "Windows 11".to_owned(),
        Some(_) => "Windows 10".to_owned(),
        None => "Windows".to_owned(),
    };
    if let Some(release) = release.filter(|r| !r.is_empty()) {
        name.push(' ');
        name.push_str(release);
    }
    if let Some(build) = build {
        name.push_str(&format!(" (build {build})"));
    }
    name
}

#[cfg(windows)]
fn windows_value(name: &str) -> Option<String> {
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let key = wide(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion");
    let value = wide(name);
    let mut buffer = [0u16; 128];
    let mut size = std::mem::size_of_val(&buffer) as u32;
    // SAFETY: both names are NUL-terminated; the buffer and its byte size match.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if status != 0 {
        return None;
    }
    let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    Some(String::from_utf16_lossy(&buffer[..len]))
}

/// How this copy was installed; AppImage includes its original launch path.
pub(crate) fn install_kind() -> String {
    #[cfg(windows)]
    {
        if crate::updater::channel() == "Portable" {
            "portable".into()
        } else {
            "installer".into()
        }
    }
    #[cfg(target_os = "linux")]
    {
        if let Some(image) = std::env::var_os("APPIMAGE") {
            return format!("AppImage ({:?})", std::path::PathBuf::from(image));
        }
        linux_install()
            .map(|install| install.kind.clone().into_owned())
            .unwrap_or_else(|| {
                if LINUX_INSTALL_STARTED.load(std::sync::atomic::Ordering::Relaxed) {
                    "binary (checking package ownership)"
                } else {
                    "binary (package owner not determined)"
                }
                .into()
            })
    }
    #[cfg(target_os = "macos")]
    {
        let exe = std::env::current_exe().ok();
        // Okilum.app/Contents/MacOS/okilum
        match exe.as_deref().and_then(|exe| exe.ancestors().nth(3)) {
            Some(app) if app.extension().is_some_and(|e| e == "app") => {
                let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
                if app.starts_with("/Applications") {
                    "app in /Applications".into()
                } else if home.is_some_and(|home| app.starts_with(home.join("Applications"))) {
                    "app in ~/Applications".into()
                } else {
                    "app outside /Applications".into()
                }
            }
            _ => "standalone binary".into(),
        }
    }
}

#[cfg(target_os = "linux")]
pub(crate) struct LinuxInstall {
    pub(crate) kind: std::borrow::Cow<'static, str>,
    pub(crate) repo: Option<crate::updater::linux_repo::Source>,
}

#[cfg(target_os = "linux")]
static LINUX_INSTALL: std::sync::OnceLock<LinuxInstall> = std::sync::OnceLock::new();
#[cfg(target_os = "linux")]
static LINUX_INSTALL_STARTED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[cfg(target_os = "linux")]
pub(crate) fn linux_install() -> Option<&'static LinuxInstall> {
    LINUX_INSTALL.get()
}

/// About and Copy request package metadata on demand. Other readers only
/// inspect the cache, so startup diagnostics and the UI never wait for it.
#[cfg(target_os = "linux")]
pub(crate) fn load_linux_install(cx: &mut App) {
    use crate::updater::linux_repo::{detect, run};
    use std::sync::atomic::Ordering;

    if std::env::var_os("APPIMAGE").is_some() || LINUX_INSTALL_STARTED.swap(true, Ordering::Relaxed)
    {
        return;
    }
    let query = cx.background_executor().spawn(async {
        let exe = std::env::current_exe().ok();
        let mut repo = None;
        let kind = linux_install_kind(exe.as_deref(), &run, || {
            let source = detect(std::path::Path::new("/etc/pacman.conf"), &run, &|path| {
                std::fs::read_to_string(path).ok()
            });
            repo = Some(source);
            source
        });
        let _ = LINUX_INSTALL.set(LinuxInstall { kind, repo });
    });
    cx.spawn(async move |cx| {
        query.await;
        cx.update(|cx| cx.refresh_windows());
    })
    .detach();
}

/// Preserve non-system channel labels, including development and Sprint.
#[cfg(target_os = "linux")]
pub(crate) fn display_channel(channel: &str) -> &str {
    if std::env::var_os("APPIMAGE").is_some() {
        return channel;
    }
    map_channel(channel, linux_install())
}

#[cfg(target_os = "linux")]
fn map_channel<'a>(channel: &'a str, install: Option<&LinuxInstall>) -> &'a str {
    use crate::updater::linux_repo::Source;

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
        Some(Source::Beta) => "Beta",
        Some(Source::Stable) => "Stable",
        Some(Source::Both) => "Beta and Stable",
        _ => "System packages",
    }
}

/// Who owns the running executable, asked of the package managers
/// themselves (#3331) rather than inferred from its path.
#[derive(Debug, PartialEq, Eq)]
#[cfg(target_os = "linux")]
enum Owner {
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
fn owner(exe: &std::path::Path, run: crate::updater::linux_repo::Runner) -> Owner {
    use crate::updater::linux_repo::Run;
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
            Run::Success(out) => {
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
            Run::Failure {
                code: Some(1),
                stdout,
                stderr,
            } if definite_miss(program, exe, &stdout, &stderr) => missed = true,
            Run::Failure { .. } | Run::NoAnswer => unknown = true,
            Run::Missing => {}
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
fn linux_install_kind(
    exe: Option<&std::path::Path>,
    run: crate::updater::linux_repo::Runner,
    repo: impl FnOnce() -> crate::updater::linux_repo::Source,
) -> std::borrow::Cow<'static, str> {
    use crate::updater::linux_repo::Source;
    let Some(exe) = exe else {
        return "binary (package owner not determined)".into();
    };
    match owner(exe, run) {
        Owner::Pacman(name) => {
            let kind = match repo() {
                Source::Beta => "pacman okilum-beta",
                Source::Stable => "pacman okilum-stable",
                Source::Both => "pacman okilum-beta and okilum-stable",
                Source::Unknown => "pacman package",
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

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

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

    #[test]
    fn windows_11_is_named_from_the_build_not_the_product_name() {
        assert_eq!(
            windows_name(Some("22631"), Some("23H2")),
            "Windows 11 23H2 (build 22631)"
        );
        // Positive control: Windows 10 builds stay Windows 10.
        assert_eq!(
            windows_name(Some("19045"), Some("22H2")),
            "Windows 10 22H2 (build 19045)"
        );
        assert_eq!(windows_name(None, None), "Windows");
    }

    #[test]
    fn linux_names_come_from_os_release() {
        assert_eq!(
            os_release_name("NAME=\"Arch Linux\"\nPRETTY_NAME=\"Arch Linux\"\nID=arch\n")
                .as_deref(),
            Some("Arch Linux")
        );
        assert_eq!(
            os_release_name("NAME=Fedora\nVERSION_ID=40\n").as_deref(),
            Some("Fedora 40")
        );
        assert_eq!(os_release_name("ID=unknown\n"), None);
    }
}
