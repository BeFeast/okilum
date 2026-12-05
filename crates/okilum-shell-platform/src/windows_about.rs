//! Windows release channel label for Settings → About.
use std::path::Path;

#[cfg(windows)]
pub fn channel_label(updater_channel: &str) -> String {
    let state = okilum_shell_kit::reader_history::state_directory().ok();
    channel_label_in(updater_channel, state.as_deref())
}

fn channel_label_in(updater_channel: &str, state: Option<&Path>) -> String {
    if !matches!(updater_channel, "Stable" | "Beta") {
        return updater_channel.into();
    }
    // The updater caches its choice at first use. About reads the same
    // preference file as a fresh --build-info process.
    let saved =
        state.and_then(|root| std::fs::read_to_string(root.join("windows-update-channel")).ok());
    match saved.as_deref().map(str::trim) {
        Some("beta") => "Beta channel".into(),
        _ => "Stable channel".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_beta_install_reports_beta_in_about() {
        let state = tempfile::tempdir().unwrap();
        let root = Some(state.path());
        assert_eq!(channel_label_in("Stable", root), "Stable channel");
        std::fs::write(state.path().join("windows-update-channel"), "beta\r\n").unwrap();
        assert_eq!(channel_label_in("Stable", root), "Beta channel");
        assert_eq!(channel_label_in("Portable", root), "Portable");
        assert_eq!(channel_label_in("Needs repair", root), "Needs repair");
    }
}
