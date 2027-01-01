//! Templates folder state for Settings. I/O and the folder picker are driven
//! by the shell, which supplies each result with the vault generation.

use okilum_core::note_templates::{default_folder, DEFAULT_FOLDER};
use std::path::{Path, PathBuf};

pub struct TemplateFolder {
    root: Option<PathBuf>,
    epoch: u64,
    folder: String,
    pending: bool,
    missing: bool,
    error: Option<String>,
}

impl Default for TemplateFolder {
    fn default() -> Self {
        Self {
            root: None,
            epoch: 0,
            folder: DEFAULT_FOLDER.into(),
            pending: false,
            missing: false,
            error: None,
        }
    }
}

impl TemplateFolder {
    pub fn change_vault(&mut self, root: Option<&Path>, has_storage: bool) -> Option<u64> {
        if self.root.as_deref() == root {
            return None;
        }
        self.root = root.map(Path::to_owned);
        self.epoch += 1;
        self.folder = root.map(default_folder).unwrap_or(DEFAULT_FOLDER).into();
        self.pending = root.is_some() && has_storage;
        self.missing = false;
        self.error =
            (root.is_some() && !has_storage).then(|| "No preference storage is available.".into());
        self.pending.then_some(self.epoch)
    }

    pub fn begin_pick(&mut self) -> u64 {
        self.pending = true;
        self.epoch
    }

    pub fn is_current(&self, epoch: u64) -> bool {
        self.epoch == epoch
    }

    pub fn cancel_pick(&mut self, epoch: u64) -> bool {
        if !self.is_current(epoch) {
            return false;
        }
        self.pending = false;
        true
    }

    pub fn finish_load(&mut self, epoch: u64, result: anyhow::Result<(bool, String)>) -> bool {
        if !self.cancel_pick(epoch) {
            return false;
        }
        match result {
            Ok((missing, folder)) => {
                self.missing = missing;
                self.folder = folder;
            }
            Err(error) => {
                self.missing = false;
                self.error = Some(format!("{error:#}"));
            }
        }
        true
    }

    pub fn finish_save(&mut self, epoch: u64, result: anyhow::Result<String>) -> bool {
        if !self.cancel_pick(epoch) {
            return false;
        }
        match result {
            Ok(folder) => {
                self.missing = false;
                self.folder = folder;
                self.error = None;
            }
            Err(error) => self.error = Some(format!("{error:#}")),
        }
        true
    }

    pub fn folder(&self) -> &str {
        &self.folder
    }

    pub fn pending(&self) -> bool {
        self.pending
    }

    pub fn missing(&self) -> bool {
        self.missing
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reader_settings_returning_to_a_vault_rejects_its_previous_requests() {
        let mut templates = TemplateFolder::default();
        let first = templates
            .change_vault(Some(Path::new("first")), true)
            .unwrap();
        let picker = templates.begin_pick();
        assert!(templates.change_vault(None, false).is_none());
        let next = templates
            .change_vault(Some(Path::new("first")), true)
            .unwrap();

        assert!(!templates.finish_load(first, Ok((true, "Stale".into()))));
        assert!(!templates.cancel_pick(picker));
        assert!(!templates.finish_save(picker, Ok("Stale choice".into())));
        assert!(templates.pending());
        assert!(templates.finish_load(next, Ok((true, "Current".into()))));
        assert_eq!(templates.folder(), "Current");
        assert!(templates.missing());
        assert!(!templates.pending());
    }

    #[test]
    fn reader_settings_save_errors_keep_the_loaded_folder_until_a_successful_pick() {
        let mut templates = TemplateFolder::default();
        let epoch = templates
            .change_vault(Some(Path::new("vault")), true)
            .unwrap();
        assert!(templates.finish_load(epoch, Ok((true, "Old".into()))));
        let pick = templates.begin_pick();
        assert!(templates.finish_save(pick, Err(anyhow::anyhow!("Invalid folder"))));
        assert_eq!(templates.error(), Some("Invalid folder"));
        assert_eq!(templates.folder(), "Old");
        assert!(templates.missing());

        let pick = templates.begin_pick();
        assert!(templates.finish_save(pick, Ok("New".into())));
        assert_eq!(templates.folder(), "New");
        assert_eq!(templates.error(), None);
        assert!(!templates.missing());
    }

    #[test]
    fn reader_settings_missing_storage_reports_an_error_without_loading() {
        let mut templates = TemplateFolder::default();
        assert!(templates
            .change_vault(Some(Path::new("vault")), false)
            .is_none());
        assert_eq!(
            templates.error(),
            Some("No preference storage is available.")
        );
        assert!(!templates.pending());

        assert!(templates.change_vault(None, false).is_none());
        assert_eq!(templates.error(), None);
    }
}
