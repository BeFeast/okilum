//! Paste settings kept in the UI state store; the paste engine stays in the app.
use okilum_core::vault_descriptor::{self, Layout, LayoutState};
use serde::{Deserialize, Serialize};
use std::path::{Component, Path};

/// Default for Settings → Editor → "Ask before copying files larger than".
pub const DEFAULT_ASK_ABOVE_MB: u32 = 100;

/// Global image import policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Options {
    pub enabled: bool,
    pub quality: u32,
    pub keep_original: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            enabled: true,
            quality: 85,
            keep_original: false,
        }
    }
}

impl Options {
    pub fn normalized(self) -> Self {
        Self {
            quality: self.quality.clamp(1, 100),
            ..self
        }
    }

    pub fn disabled() -> Self {
        Self {
            enabled: false,
            ..Self::default()
        }
    }
}

/// How Settings → Vaults configures where new pasted/dropped attachments go (#3637).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttachmentLocationMode {
    /// No Okilum override: follow `.obsidian/app.json`, managed layout, or vault defaults.
    Default,
    /// A specific folder inside the vault (e.g. `attachments`, `Media/Images`, or `/` for root).
    VaultFolder,
    /// Same folder as the note being edited (`./`).
    NoteFolder,
    /// Subfolder under the current note's folder (`./<name>`).
    NoteSubfolder,
}

impl AttachmentLocationMode {
    pub const ALL: [Self; 4] = [
        Self::Default,
        Self::VaultFolder,
        Self::NoteFolder,
        Self::NoteSubfolder,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Default => "Default",
            Self::VaultFolder => "Vault folder",
            Self::NoteFolder => "Same folder as note",
            Self::NoteSubfolder => "Subfolder under note",
        }
    }
}

/// Parse a stored per-vault attachment folder string into its UI mode and editable path.
pub fn parse_attachment_setting(raw: Option<&str>) -> (AttachmentLocationMode, String) {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return (AttachmentLocationMode::Default, String::new());
    };
    let normalized = raw.replace('\\', "/");
    if normalized == "." || normalized == "./" {
        return (AttachmentLocationMode::NoteFolder, String::new());
    }
    if let Some(rest) = normalized.strip_prefix("./") {
        let sub = rest.trim_matches('/');
        if sub.is_empty() {
            return (AttachmentLocationMode::NoteFolder, String::new());
        }
        return (AttachmentLocationMode::NoteSubfolder, sub.to_owned());
    }
    if normalized == "/" {
        return (AttachmentLocationMode::VaultFolder, "/".to_owned());
    }
    (
        AttachmentLocationMode::VaultFolder,
        normalized.trim_matches('/').to_owned(),
    )
}

fn valid_relative_segments(path: &str) -> bool {
    !path.is_empty()
        && !path.contains(['\\', ':'])
        && !path.chars().any(char::is_control)
        && path.split('/').all(|part| {
            !part.is_empty()
                && !matches!(part, "." | "..")
                && matches!(
                    Path::new(part).components().next(),
                    Some(Component::Normal(_))
                )
        })
        && !okilum_core::vault::service_path(Path::new(path))
}

fn managed_folder_allowed(layout: &Layout, relative: &str) -> bool {
    let path = relative.to_lowercase();
    [
        layout.roots.log.as_str(),
        layout.roots.views.as_str(),
        layout.roots.knowledge.as_str(),
        "@Schema",
        vault_descriptor::DIRECTORY,
    ]
    .into_iter()
    .all(|protected| {
        let protected = protected.to_lowercase();
        path != protected
            && !path
                .strip_prefix(&protected)
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

fn validate_vault_folder_on_disk(vault_root: &Path, relative: &str) -> Result<(), String> {
    let folder = if relative == "/" {
        vault_root.to_path_buf()
    } else {
        vault_root.join(relative)
    };
    let canonical_root = vault_root
        .canonicalize()
        .map_err(|e| format!("Cannot inspect this vault: {e}"))?;
    for ancestor in folder.ancestors().take_while(|p| p.starts_with(vault_root)) {
        match std::fs::symlink_metadata(ancestor) {
            Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {}
            Ok(_) => {
                return Err("Attachment folders must be real directories inside the vault.".into());
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("Cannot inspect folder: {e}")),
        }
    }
    let existing = folder
        .ancestors()
        .find(|p| p.is_dir())
        .ok_or_else(|| "Choose a folder inside this vault.".to_string())?;
    let canonical = existing
        .canonicalize()
        .map_err(|e| format!("Cannot inspect folder: {e}"))?;
    if !canonical.starts_with(&canonical_root) {
        return Err("Choose a folder inside this vault.".into());
    }
    Ok(())
}

/// Validate and normalize a user's choice in Settings → Vaults → Attachments folder.
/// Returns `Ok(None)` for Default, or `Ok(Some(stored_setting))` for a custom location.
pub fn validate_attachment_setting(
    vault_root: &Path,
    mode: AttachmentLocationMode,
    input: &str,
) -> Result<Option<String>, String> {
    match mode {
        AttachmentLocationMode::Default => Ok(None),
        AttachmentLocationMode::NoteFolder => {
            if matches!(LayoutState::load(vault_root), LayoutState::Unsupported) {
                return Err("This vault layout is unsupported.".into());
            }
            Ok(Some("./".to_owned()))
        }
        AttachmentLocationMode::NoteSubfolder => {
            if matches!(LayoutState::load(vault_root), LayoutState::Unsupported) {
                return Err("This vault layout is unsupported.".into());
            }
            let cleaned = input
                .trim()
                .replace('\\', "/")
                .trim_start_matches("./")
                .trim_matches('/')
                .to_owned();
            if cleaned.is_empty() {
                return Err("Enter a subfolder name, such as attachments or assets.".into());
            }
            if !valid_relative_segments(&cleaned) {
                return Err("Enter a valid subfolder name inside the note's folder.".into());
            }
            Ok(Some(format!("./{cleaned}")))
        }
        AttachmentLocationMode::VaultFolder => {
            let trimmed = input.trim().replace('\\', "/");
            if trimmed.is_empty() {
                return Err(
                    "Enter a folder inside this vault, such as attachments or Media.".into(),
                );
            }
            let stored = if trimmed == "/" {
                "/".to_owned()
            } else {
                let cleaned = trimmed.trim_matches('/').to_owned();
                if !valid_relative_segments(&cleaned) {
                    return Err(
                        "Enter a folder inside this vault, such as attachments or Media.".into(),
                    );
                }
                cleaned
            };
            match LayoutState::load(vault_root) {
                LayoutState::Unsupported => {
                    return Err("This vault layout is unsupported.".into());
                }
                LayoutState::Managed(layout) => {
                    let check = if stored == "/" { "" } else { stored.as_str() };
                    if !managed_folder_allowed(&layout, check) {
                        return Err("Attachments cannot be saved in this managed folder.".into());
                    }
                }
                LayoutState::Legacy => {}
            }
            validate_vault_folder_on_disk(vault_root, &stored)?;
            Ok(Some(stored))
        }
    }
}

/// Convert a native-picker folder path into a vault-relative attachment folder setting.
pub fn picked_vault_folder(vault_root: &Path, chosen: &Path) -> Result<String, String> {
    let root = vault_root
        .canonicalize()
        .map_err(|e| format!("Cannot inspect this vault: {e}"))?;
    let chosen_canonical = chosen
        .canonicalize()
        .map_err(|e| format!("Cannot inspect the chosen folder: {e}"))?;
    if !chosen_canonical.is_dir() {
        return Err("Choose a folder inside this vault.".into());
    }
    let relative = chosen_canonical
        .strip_prefix(&root)
        .map_err(|_| "Choose a folder inside this vault.".to_string())?;
    let folder = if relative.as_os_str().is_empty() {
        "/".to_owned()
    } else {
        relative
            .components()
            .map(|c| c.as_os_str().to_str())
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| "Use a UTF-8 folder path.".to_string())?
            .join("/")
    };
    validate_attachment_setting(vault_root, AttachmentLocationMode::VaultFolder, &folder)?
        .ok_or_else(|| "Choose a folder inside this vault.".to_string())
}

/// Human-readable description of what `Default` currently resolves to for `vault_root`.
pub fn describe_default_attachment_folder(vault_root: &Path) -> String {
    if let Some(setting) = okilum_core::vault_conventions::obsidian_attachment_setting(vault_root) {
        let trimmed = setting.trim();
        if !trimmed.is_empty() {
            return format!("Obsidian setting ({trimmed})");
        }
    }
    match LayoutState::load(vault_root) {
        LayoutState::Managed(layout) => match layout.attachments {
            Some(path) if !path.trim().is_empty() => format!("vault layout ({path})"),
            _ => "vault layout (not configured)".into(),
        },
        LayoutState::Unsupported => "unsupported vault layout".into(),
        LayoutState::Legacy => {
            let folders = okilum_core::vault_conventions::defaults();
            let image_dir = folders.legacy_attachment_folder(true);
            let file_dir = folders.legacy_attachment_folder(false);
            let legacy_root_exists = Path::new(image_dir)
                .parent()
                .is_some_and(|parent| vault_root.join(parent).is_dir());
            if !legacy_root_exists && vault_root.join("attachments").is_dir() {
                "attachments".into()
            } else {
                format!("{image_dir} / {file_dir}")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_round_trips_all_modes() {
        assert_eq!(
            parse_attachment_setting(None),
            (AttachmentLocationMode::Default, String::new())
        );
        assert_eq!(
            parse_attachment_setting(Some("  ")),
            (AttachmentLocationMode::Default, String::new())
        );
        assert_eq!(
            parse_attachment_setting(Some("./")),
            (AttachmentLocationMode::NoteFolder, String::new())
        );
        assert_eq!(
            parse_attachment_setting(Some(".")),
            (AttachmentLocationMode::NoteFolder, String::new())
        );
        assert_eq!(
            parse_attachment_setting(Some("./assets")),
            (AttachmentLocationMode::NoteSubfolder, "assets".into())
        );
        assert_eq!(
            parse_attachment_setting(Some("/")),
            (AttachmentLocationMode::VaultFolder, "/".into())
        );
        assert_eq!(
            parse_attachment_setting(Some("Media/Images/")),
            (AttachmentLocationMode::VaultFolder, "Media/Images".into())
        );
    }

    #[test]
    fn validate_accepts_valid_and_rejects_escape_or_service_paths() {
        let vault = tempfile::tempdir().unwrap();
        let root = vault.path();
        assert_eq!(
            validate_attachment_setting(root, AttachmentLocationMode::Default, "ignored"),
            Ok(None)
        );
        assert_eq!(
            validate_attachment_setting(root, AttachmentLocationMode::NoteFolder, ""),
            Ok(Some("./".into()))
        );
        assert_eq!(
            validate_attachment_setting(root, AttachmentLocationMode::NoteSubfolder, "assets"),
            Ok(Some("./assets".into()))
        );
        assert_eq!(
            validate_attachment_setting(root, AttachmentLocationMode::VaultFolder, "Media/Shots"),
            Ok(Some("Media/Shots".into()))
        );
        assert_eq!(
            validate_attachment_setting(root, AttachmentLocationMode::VaultFolder, "/"),
            Ok(Some("/".into()))
        );
        for bad in [
            "",
            " ",
            "..",
            "../outside",
            "a/../b",
            ".obsidian/x",
            ".okilum",
        ] {
            assert!(
                validate_attachment_setting(root, AttachmentLocationMode::VaultFolder, bad)
                    .is_err(),
                "vault folder should reject {bad:?}"
            );
            assert!(
                validate_attachment_setting(root, AttachmentLocationMode::NoteSubfolder, bad)
                    .is_err(),
                "note subfolder should reject {bad:?}"
            );
        }
    }

    #[test]
    fn validate_rejects_managed_protected_roots() {
        let vault = tempfile::tempdir().unwrap();
        let root = vault.path();
        let fixture = include_bytes!("../../../tests/fixtures/lifecycle-vault/.okilum/vault.json");
        std::fs::create_dir(root.join(".okilum")).unwrap();
        std::fs::write(root.join(".okilum/vault.json"), fixture).unwrap();

        for protected in [
            "log/media",
            "@views/img",
            "knowledge/files",
            "@Schema/a",
            ".okilum",
        ] {
            assert!(
                validate_attachment_setting(root, AttachmentLocationMode::VaultFolder, protected)
                    .is_err(),
                "should reject protected {protected}"
            );
        }
        assert_eq!(
            validate_attachment_setting(root, AttachmentLocationMode::VaultFolder, "state/media"),
            Ok(Some("state/media".into()))
        );
    }
}
