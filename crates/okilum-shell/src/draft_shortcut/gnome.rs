use super::*;
use anyhow::{bail, ensure, Context as _};
use std::process::Command;

const MEDIA: &str = "org.gnome.settings-daemon.plugins.media-keys";
const CUSTOM: &str = "org.gnome.settings-daemon.plugins.media-keys.custom-keybinding";
const LIST: &str = "custom-keybindings";
const OWN: &str = "/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/com-befeast-okilum-new-draft/";
const NAME: &str = "Okilum: New draft";

trait Store {
    fn read(&self, schema: &str, key: &str) -> anyhow::Result<String>;
    fn write(&mut self, schema: &str, key: &str, value: &str) -> anyhow::Result<()>;
    fn reset(&mut self, schema: &str, key: &str) -> anyhow::Result<()>;
}

struct GSettings;

impl GSettings {
    fn run(args: &[&str]) -> anyhow::Result<String> {
        let output = Command::new("gsettings")
            .args(args)
            .env_remove("LD_LIBRARY_PATH")
            .env_remove("LD_PRELOAD")
            .output()
            .context("Could not run gsettings")?;
        ensure!(
            output.status.success(),
            "gsettings: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
        Ok(String::from_utf8(output.stdout)?.trim().to_owned())
    }
}

impl Store for GSettings {
    fn read(&self, schema: &str, key: &str) -> anyhow::Result<String> {
        Self::run(&["get", schema, key])
    }

    fn write(&mut self, schema: &str, key: &str, value: &str) -> anyhow::Result<()> {
        Self::run(&["set", schema, key, value]).map(drop)
    }

    fn reset(&mut self, schema: &str, key: &str) -> anyhow::Result<()> {
        Self::run(&["reset", schema, key]).map(drop)
    }
}

pub(super) fn set(shortcut: Option<Shortcut>) -> anyhow::Result<()> {
    let binding = shortcut.map(Shortcut::gnome);
    let command = shortcut.map(|_| launch_command()).transpose()?;
    update(&mut GSettings, binding.as_deref().zip(command.as_deref()))
}

/// Removes the owned custom shortcut; true when it was there.
pub(super) fn remove() -> anyhow::Result<bool> {
    remove_owned(&mut GSettings)
}

fn remove_owned(store: &mut impl Store) -> anyhow::Result<bool> {
    let owned = store.read(&format!("{CUSTOM}:{OWN}"), "name")? == format!("'{NAME}'");
    update(store, None)?;
    Ok(owned)
}

pub(super) fn refresh() -> anyhow::Result<()> {
    refresh_command(&mut GSettings, launch_command)
}

fn launch_command() -> anyhow::Result<String> {
    let path = super::linux::executable()?;
    Ok(format!("{} --new-draft", shell_words::quote(&path)))
}

fn refresh_command(
    store: &mut impl Store,
    command: impl FnOnce() -> anyhow::Result<String>,
) -> anyhow::Result<()> {
    let schema = format!("{CUSTOM}:{OWN}");
    if !paths(&store.read(MEDIA, LIST)?)?.contains(&OWN)
        || store.read(&schema, "name")? != format!("'{NAME}'")
    {
        return Ok(());
    }
    let command = command()?;
    if read_command(&store.read(&schema, "command")?).as_deref() != Some(command.as_str()) {
        store.write(&schema, "command", &command_literal(&command))?;
    }
    Ok(())
}

fn command_literal(command: &str) -> String {
    format!("\"{}\"", command.replace('\\', "\\\\").replace('"', "\\\""))
}

// gsettings prints a GVariant string with either quote and may escape Unicode
// format characters. The desired command cannot contain ASCII controls.
fn read_command(literal: &str) -> Option<String> {
    let quote = literal
        .chars()
        .next()
        .filter(|ch| matches!(ch, '\'' | '"'))?;
    let mut chars = literal.strip_prefix(quote)?.strip_suffix(quote)?.chars();
    let mut command = String::new();
    while let Some(ch) = chars.next() {
        command.push(if ch == '\\' {
            match chars.next()? {
                ch @ ('\\' | '\'' | '"') => ch,
                escape @ ('u' | 'U') => {
                    let width = if escape == 'u' { 4 } else { 8 };
                    let code = (0..width).try_fold(0_u32, |code, _| {
                        Some((code << 4) | chars.next()?.to_digit(16)?)
                    })?;
                    char::from_u32(code)?
                }
                _ => return None,
            }
        } else {
            ch
        });
    }
    Some(command)
}

fn paths(value: &str) -> anyhow::Result<Vec<&str>> {
    let value = value.strip_prefix("@as ").unwrap_or(value);
    let list = value
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
        .context("GNOME custom shortcut list is not a string array")?;
    if list.is_empty() {
        return Ok(Vec::new());
    }
    list.split(',')
        .map(|item| {
            let path = item
                .trim()
                .strip_prefix('\'')
                .and_then(|item| item.strip_suffix('\''))
                .context("Invalid GNOME custom shortcut path")?;
            ensure!(
                path.starts_with('/')
                    && path.ends_with('/')
                    && path
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"/_.-".contains(&b)),
                "Invalid GNOME custom shortcut path"
            );
            Ok(path)
        })
        .collect()
}

fn write_paths(store: &mut impl Store, paths: &[&str]) -> anyhow::Result<()> {
    let list = paths
        .iter()
        .map(|path| format!("'{path}'"))
        .collect::<Vec<_>>();
    store.write(MEDIA, LIST, &format!("[{}]", list.join(", ")))
}

fn update(store: &mut impl Store, desired: Option<(&str, &str)>) -> anyhow::Result<()> {
    let schema = format!("{CUSTOM}:{OWN}");
    let current = store.read(MEDIA, LIST)?;
    let mut entries = paths(&current)?;
    let name = store.read(&schema, "name")?;
    let ours = name == format!("'{NAME}'");
    ensure!(
        ours || name == "''",
        "The Okilum shortcut path is already in use"
    );
    let Some((binding, command)) = desired else {
        if ours {
            entries.retain(|entry| *entry != OWN);
            if paths(&current)?.contains(&OWN) {
                write_paths(store, &entries)?;
            }
            // Retain the ownership marker until the other fields are removed.
            for key in ["binding", "command", "name"] {
                store.reset(&schema, key)?;
            }
        }
        return Ok(());
    };
    for path in entries.iter().filter(|path| **path != OWN) {
        let other = store.read(&format!("{CUSTOM}:{path}"), "binding")?;
        if other.trim_matches('\'').eq_ignore_ascii_case(binding) {
            bail!("Another GNOME custom shortcut uses this combination");
        }
    }
    let command = command_literal(command);
    let binding = format!("'{binding}'");
    if ours && entries.contains(&OWN) {
        // Editing a registered shortcut only changes its own fields.
        let previous = store.read(&schema, "command")?;
        store.write(&schema, "command", &command)?;
        if let Err(error) = store.write(&schema, "binding", &binding) {
            store.write(&schema, "command", &previous)?;
            return Err(error);
        }
        return Ok(());
    }
    ensure!(
        !entries.contains(&OWN),
        "The Okilum shortcut path is already in use"
    );
    // Publish the list entry only after all owned fields are in place.
    store.write(&schema, "name", &format!("'{NAME}'"))?;
    let created = (|| {
        store.write(&schema, "command", &command)?;
        store.write(&schema, "binding", &binding)?;
        // Read the list again before publishing to preserve intervening additions.
        let latest = store.read(MEDIA, LIST)?;
        let mut entries = paths(&latest)?;
        if !entries.contains(&OWN) {
            entries.push(OWN);
            write_paths(store, &entries)?;
        }
        Ok(())
    })();
    if created.is_err() {
        for key in ["binding", "command", "name"] {
            store.reset(&schema, key)?;
        }
    }
    created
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
        assert!(!remove_owned(&mut store).unwrap());
        update(&mut store, Some(("<Control><Alt>n", "okilum --new-draft"))).unwrap();
        assert!(remove_owned(&mut store).unwrap());
        assert_eq!(
            paths(&store.read(MEDIA, LIST).unwrap()).unwrap(),
            ["/custom/other/"]
        );
        assert!(!remove_owned(&mut store).unwrap());
    }
}
