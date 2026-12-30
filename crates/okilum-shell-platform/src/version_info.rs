//! The operating system with its version, as the version line names it (#1097).
#[cfg(target_os = "linux")]
pub fn os() -> String {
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
pub fn os() -> String {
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
pub fn os() -> String {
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

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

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
