//! One line that identifies this build in a bug report (#1097): version, build,
//! update channel, OS with its version, architecture, how Okilum was installed
//! and the source commit. About shows a compact form and copies the full line;
//! Help → Copy Version Info and the diagnostic log carry the same line.
use gpui::{App, ClipboardItem, Menu, MenuItem};
pub(crate) use okilum_shell_platform::version_info::os;
#[cfg(target_os = "macos")]
use okilum_shell_platform::version_line::macos_install_label;
pub(crate) use okilum_shell_platform::version_line::{
    architecture_label, build_part, channel_label, differing_package, platform_arch, source_commit,
};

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
            &channel_label(channel_name),
            &install
        ),
        os(),
        architecture_label(),
        install,
        source_commit(env!("OKILUM_SOURCE_COMMIT")),
        test_build()
            .map(|mark| format!(" — test build: {mark}"))
            .unwrap_or_default(),
    )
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

/// ` · Package 0.1.M` after the version on the visible lines, else nothing.
pub(crate) fn package_part() -> String {
    package()
        .map(|package| format!(" · Package {package}"))
        .unwrap_or_default()
}

/// The compact form for the visible About line: `macOS arm64`.
pub(crate) fn platform() -> String {
    platform_arch()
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
        macos_install_label(std::env::current_exe().ok().as_deref())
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
    use okilum_shell_platform::linux_install_display::{self, CommandOutcome, SystemRepo};
    use std::sync::atomic::Ordering;

    if std::env::var_os("APPIMAGE").is_some() || LINUX_INSTALL_STARTED.swap(true, Ordering::Relaxed)
    {
        return;
    }
    let query = cx.background_executor().spawn(async {
        let exe = std::env::current_exe().ok();
        let mut repo = None;
        let runner = |program: &str, args: &[&std::ffi::OsStr]| match run(program, args) {
            crate::updater::linux_repo::Run::Success(stdout) => CommandOutcome::Success(stdout),
            crate::updater::linux_repo::Run::Failure {
                code,
                stdout,
                stderr,
            } => CommandOutcome::Failure {
                code,
                stdout,
                stderr,
            },
            crate::updater::linux_repo::Run::Missing => CommandOutcome::Missing,
            crate::updater::linux_repo::Run::NoAnswer => CommandOutcome::NoAnswer,
        };
        let kind = linux_install_display::linux_install_kind(exe.as_deref(), &runner, || {
            let source = detect(std::path::Path::new("/etc/pacman.conf"), &run, &|path| {
                std::fs::read_to_string(path).ok()
            });
            repo = Some(source);
            match source {
                crate::updater::linux_repo::Source::Beta => SystemRepo::Beta,
                crate::updater::linux_repo::Source::Stable => SystemRepo::Stable,
                crate::updater::linux_repo::Source::Both => SystemRepo::Both,
                crate::updater::linux_repo::Source::Unknown => SystemRepo::Unknown,
            }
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
    use okilum_shell_platform::linux_install_display::{self, SystemRepo};
    if std::env::var_os("APPIMAGE").is_some() {
        return channel;
    }
    let install = linux_install().map(|install| linux_install_display::LinuxInstall {
        kind: std::borrow::Cow::Borrowed(install.kind.as_ref()),
        repo: install.repo.map(|source| match source {
            crate::updater::linux_repo::Source::Beta => SystemRepo::Beta,
            crate::updater::linux_repo::Source::Stable => SystemRepo::Stable,
            crate::updater::linux_repo::Source::Both => SystemRepo::Both,
            crate::updater::linux_repo::Source::Unknown => SystemRepo::Unknown,
        }),
    });
    linux_install_display::map_channel(channel, install.as_ref())
}

/// Reader harness (`tests/reader.rs`, `mod version_info`) (#3241).
#[cfg(all(feature = "reader-test-support", not(test)))]
pub mod reader_harness {
    pub fn architecture_label() -> &'static str {
        okilum_shell_platform::version_line::architecture_label()
    }
    pub fn package() -> Option<String> {
        super::package()
    }
    pub fn package_part() -> String {
        super::package_part()
    }
    pub fn platform() -> String {
        super::platform()
    }
    pub fn report() -> String {
        super::report()
    }
    pub fn report_with(package: Option<&str>, channel_name: &str) -> String {
        super::report_with(package, channel_name)
    }
}
