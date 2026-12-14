use super::*;
#[cfg(test)]
use okilum_shell_platform::draft_shortcut_gnome::{
    paths, refresh_command, update, Store, CUSTOM, LIST, MEDIA, OWN,
};
pub(super) use okilum_shell_platform::draft_shortcut_gnome::{remove, GSettings};

pub(super) fn set(shortcut: Option<Shortcut>) -> anyhow::Result<()> {
    let binding = shortcut.map(Shortcut::gnome);
    let command = shortcut.map(|_| launch_command()).transpose()?;
    okilum_shell_platform::draft_shortcut_gnome::update(
        &mut GSettings,
        binding.as_deref().zip(command.as_deref()),
    )
}

pub(super) fn refresh() -> anyhow::Result<()> {
    okilum_shell_platform::draft_shortcut_gnome::refresh_command(&mut GSettings, launch_command)
}

fn launch_command() -> anyhow::Result<String> {
    let path = super::linux::executable()?;
    Ok(format!("{} --new-draft", shell_words::quote(&path)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;
    use std::collections::BTreeMap;

    #[derive(Default)]
    struct Memory(BTreeMap<(String, String), String>);

    impl Store for Memory {
        fn read(&self, schema: &str, key: &str) -> anyhow::Result<String> {
            Ok(self
                .0
                .get(&(schema.into(), key.into()))
                .cloned()
                .unwrap_or_else(|| "''".into()))
        }

        fn write(&mut self, schema: &str, key: &str, value: &str) -> anyhow::Result<()> {
            self.0.insert((schema.into(), key.into()), value.into());
            Ok(())
        }

        fn reset(&mut self, schema: &str, key: &str) -> anyhow::Result<()> {
            self.0.remove(&(schema.into(), key.into()));
            Ok(())
        }
    }

    #[test]
    fn draft_shortcut_startup_refreshes_only_the_owned_command() {
        let mut store = Memory::default();
        store
            .write(MEDIA, LIST, "['/custom/com.example/']")
            .unwrap();
        update(&mut store, Some(("<Control><Alt>n", "old --new-draft"))).unwrap();
        let before = store.0.clone();
        let command = "new\u{200b} --new-draft";
        refresh_command(&mut store, || Ok(command.into())).unwrap();
        let own = format!("{CUSTOM}:{OWN}");
        assert_eq!(
            store.read(&own, "command").unwrap(),
            format!("\"{command}\"")
        );
        // gsettings get escapes this character even when set used literal UTF-8.
        store
            .write(&own, "command", r"'new\u200b --new-draft'")
            .unwrap();
        refresh_command(&mut store, || Ok(command.into())).unwrap();
        assert_eq!(
            store.read(&own, "command").unwrap(),
            r"'new\u200b --new-draft'"
        );
        store.write(&own, "command", "\"old --new-draft\"").unwrap();
        assert_eq!(store.0, before);
    }

    #[test]
    fn draft_shortcut_rejects_malformed_gnome_lists() {
        assert!(paths("@as []").unwrap().is_empty());
        for invalid in [
            "['/custom/bad']",
            "[/custom/unquoted/]",
            "['/custom/bad path/']",
        ] {
            assert!(paths(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn draft_binding_create_change_and_remove_preserve_other_bindings() {
        let mut store = Memory::default();
        let list = "['/custom/other/', '/custom/one/']";
        store.write(MEDIA, LIST, list).unwrap();
        let other = format!("{CUSTOM}:/custom/other/");
        store.write(&other, "binding", "'<Control><Alt>p'").unwrap();
        let before = store.0.clone();
        let own = format!("{CUSTOM}:{OWN}");

        update(&mut store, Some(("<Control><Alt>n", "okilum --new-draft"))).unwrap();
        assert_eq!(
            paths(&store.read(MEDIA, LIST).unwrap()).unwrap(),
            ["/custom/other/", "/custom/one/", OWN]
        );
        assert_eq!(store.read(&own, "binding").unwrap(), "'<Control><Alt>n'");
        assert!(update(&mut store, Some(("<Control><Alt>p", "okilum --new-draft"))).is_err());
        assert_eq!(store.read(&own, "binding").unwrap(), "'<Control><Alt>n'");
        update(&mut store, Some(("<Control><Alt>m", "okilum --new-draft"))).unwrap();
        assert_eq!(store.read(&own, "binding").unwrap(), "'<Control><Alt>m'");
        update(&mut store, None).unwrap();
        assert_eq!(store.0, before);
    }

    #[test]
    fn draft_shortcut_uninstall_reports_only_an_owned_gnome_entry() {
        let mut store = Memory::default();
        store.write(MEDIA, LIST, "['/custom/other/']").unwrap();
        assert!(!remove(&mut store).unwrap());
        update(&mut store, Some(("<Control><Alt>n", "okilum --new-draft"))).unwrap();
        assert!(remove(&mut store).unwrap());
        assert_eq!(store.read(MEDIA, LIST).unwrap(), "['/custom/other/']");
        assert!(!remove(&mut store).unwrap());
    }
}
