//! Human-facing fragments of the copied version line (#1097, epic #3241).

/// `build N, beta channel`; a channel that only repeats the install kind
/// (Windows "portable") is said once, in the install part. A package version
/// apart from the build follows it: `build N, package 0.1.M, …`.
pub fn build_part(build: &str, package: Option<&str>, channel: &str, install: &str) -> String {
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

/// The installed package's version when it differs from the compiled one (#1319).
pub fn differing_package(compiled: &str, package: Option<String>) -> Option<String> {
    package.filter(|package| !package.is_empty() && package != compiled)
}

pub fn channel_label(channel: &str) -> String {
    match channel {
        "Beta" | "Stable" => format!("{} channel", channel.to_lowercase()),
        other => other.to_lowercase(),
    }
}

pub fn architecture_label() -> &'static str {
    arch_name(std::env::consts::ARCH, cfg!(windows))
}

pub fn arch_name(arch: &'static str, windows: bool) -> &'static str {
    match arch {
        "aarch64" => "arm64",
        "x86_64" if windows => "x64",
        other => other,
    }
}

pub fn source_commit(commit: &str) -> String {
    if commit.len() >= 8 && commit.bytes().all(|b| b.is_ascii_hexdigit()) {
        commit[..8].to_owned()
    } else {
        commit.to_owned()
    }
}

/// The compact form for the visible About line: `macOS arm64`.
pub fn platform_arch() -> String {
    let os = if cfg!(target_os = "macos") {
        "macOS"
    } else if cfg!(windows) {
        "Windows"
    } else {
        "Linux"
    };
    format!("{os} {}", architecture_label())
}

#[cfg(target_os = "macos")]
pub fn macos_install_label(exe: Option<&std::path::Path>) -> String {
    match exe.and_then(|exe| exe.ancestors().nth(3)) {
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
