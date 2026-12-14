//! The New draft shortcut combination and its Linux preference file (#3473),
//! moved from the app crate's `draft_shortcut` (#3241). Settings UI and the
//! desktop backends stay in the app crate.
#[cfg(target_os = "linux")]
use serde::{Deserialize, Serialize};
#[cfg(target_os = "linux")]
use std::io::Write as _;
#[cfg(target_os = "linux")]
use std::path::Path;

#[cfg(target_os = "linux")]
pub const DEFAULT: &str = "Ctrl+Alt+N";
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Shortcut {
    pub control: bool,
    pub alt: bool,
    pub shift: bool,
    pub super_key: bool,
    pub key: u8,
}

impl Shortcut {
    pub fn parse(text: &str) -> anyhow::Result<Self> {
        let mut parts = text.split('+').map(str::trim);
        let key = parts.next_back().unwrap_or_default().as_bytes();
        let [key] = key else {
            anyhow::bail!("Use one letter or digit as the last key")
        };
        anyhow::ensure!(
            key.is_ascii_alphanumeric(),
            "Use one letter or digit as the last key"
        );
        let mut shortcut = Self {
            control: false,
            alt: false,
            shift: false,
            super_key: false,
            key: key.to_ascii_uppercase(),
        };
        for modifier in parts {
            let flag = match modifier.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => &mut shortcut.control,
                "alt" | "option" => &mut shortcut.alt,
                "shift" => &mut shortcut.shift,
                "cmd" | "command" | "super" | "meta" => &mut shortcut.super_key,
                _ => anyhow::bail!("Use Ctrl, Alt, Shift or {}", super_label()),
            };
            anyhow::ensure!(!*flag, "Use each modifier once");
            *flag = true;
        }
        anyhow::ensure!(
            shortcut.control || shortcut.alt || shortcut.super_key,
            "Include Ctrl, Alt or {}",
            super_label()
        );
        Ok(shortcut)
    }

    pub fn format(self, modifiers: [&str; 4], separator: &str, lower: bool) -> String {
        let key = char::from(if lower {
            self.key.to_ascii_lowercase()
        } else {
            self.key
        })
        .to_string();
        [self.control, self.alt, self.shift, self.super_key]
            .into_iter()
            .zip(modifiers)
            .filter_map(|(active, name)| active.then_some(name))
            .chain(std::iter::once(key.as_str()))
            .collect::<Vec<_>>()
            .join(separator)
    }

    pub fn label(self) -> String {
        self.format(["Ctrl", "Alt", "Shift", super_label()], "+", false)
    }

    #[cfg(target_os = "linux")]
    pub fn gnome(self) -> String {
        self.format(["<Control>", "<Alt>", "<Shift>", "<Super>"], "", true)
    }

    #[cfg(target_os = "linux")]
    pub fn portal(self) -> String {
        self.format(["CTRL", "ALT", "SHIFT", "LOGO"], "+", true)
    }

    #[cfg(target_os = "linux")]
    pub fn hyprland(self) -> crate::draft_shortcut_hyprland::Shortcut {
        crate::draft_shortcut_hyprland::Shortcut {
            control: self.control,
            alt: self.alt,
            shift: self.shift,
            super_key: self.super_key,
            key: self.key,
        }
    }

    #[cfg(target_os = "linux")]
    pub fn kde(self) -> i32 {
        // Qt::KeyboardModifier | Qt::Key, serialized as QKeySequence.
        i32::from(self.key)
            | (i32::from(self.shift) << 25)
            | (i32::from(self.control) << 26)
            | (i32::from(self.alt) << 27)
            | (i32::from(self.super_key) << 28)
    }
}

const fn super_label() -> &'static str {
    if cfg!(target_os = "macos") {
        "Cmd"
    } else {
        "Super"
    }
}

#[cfg(target_os = "linux")]
use crate::draft_shortcut_uninstall::Kind;

#[cfg(target_os = "linux")]
#[derive(Clone, Deserialize, Serialize)]
pub struct Preference {
    pub enabled: bool,
    pub combination: String,
    #[cfg(target_os = "linux")]
    pub backend: Option<Kind>,
}

#[cfg(target_os = "linux")]
impl Default for Preference {
    fn default() -> Self {
        Self {
            enabled: false,
            combination: DEFAULT.into(),
            #[cfg(target_os = "linux")]
            backend: None,
        }
    }
}

#[cfg(target_os = "linux")]
pub fn read_preference(path: &Path) -> anyhow::Result<Preference> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Preference::default()),
        Err(error) => Err(error.into()),
    }
}

#[cfg(target_os = "linux")]
pub fn persist(path: &Path, value: &Preference) -> anyhow::Result<()> {
    use anyhow::Context as _;
    let parent = path
        .parent()
        .context("Shortcut settings folder is unavailable")?;
    std::fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(&mut file, value)?;
    file.flush()?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

#[cfg(target_os = "linux")]
use crate::draft_shortcut_store::Record;

#[cfg(target_os = "linux")]
impl Record for Preference {
    type Key = crate::draft_shortcut_hyprland::Shortcut;
    fn enabled(&self) -> bool {
        self.enabled
    }
    fn key(&self) -> Option<Self::Key> {
        Shortcut::parse(&self.combination)
            .ok()
            .map(Shortcut::hyprland)
    }
    fn set_key(&mut self, key: Self::Key) {
        self.combination = key.label();
    }
    fn backend(&self) -> Option<Kind> {
        self.backend
    }
    fn set_backend(&mut self, backend: Option<Kind>) {
        self.backend = backend;
    }
    fn persist(&self, path: &Path) -> anyhow::Result<()> {
        persist(path, self)
    }
}
