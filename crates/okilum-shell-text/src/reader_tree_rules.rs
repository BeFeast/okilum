//! Bounded off-thread agent-rules shim discovery below the okilum app crate (#1587, epic #3241).
use okilum_core::{
    quick_open::{read_agent_shim, AGENT_SHIM_MAX_BYTES},
    Vault,
};
use std::collections::BTreeSet;

pub fn discover_shims(vault: &Vault) -> BTreeSet<String> {
    vault
        .entries
        .iter()
        .filter(|entry| {
            entry.kind == okilum_core::vault::EntryKind::Markdown
                && matches!(
                    entry.path.rsplit('/').next(),
                    Some("CLAUDE.md" | "GEMINI.md")
                )
        })
        .filter_map(|entry| {
            let path = vault.root.join(&entry.path);
            let metadata = std::fs::symlink_metadata(&path).ok()?;
            if !metadata.is_file() || metadata.len() > AGENT_SHIM_MAX_BYTES {
                return None;
            }
            let file = std::fs::File::open(path).ok()?;
            read_agent_shim(&entry.path, file).then(|| entry.path.clone())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issue1587_discovery_classifies_only_small_provider_shims() {
        let temp = tempfile::tempdir().unwrap();
        for (path, source) in [
            ("CLAUDE.md", "\u{feff} @./AGENTS.md\r\n"),
            ("GEMINI.md", "@AGENTS.md\n# Own rules\n"),
            ("AGENTS.md", "@AGENTS.md\n"),
        ] {
            std::fs::write(temp.path().join(path), source).unwrap();
        }
        std::fs::create_dir(temp.path().join("Large")).unwrap();
        std::fs::write(
            temp.path().join("Large/CLAUDE.md"),
            vec![b' '; 2 * 1024 * 1024],
        )
        .unwrap();
        let vault = Vault::scan_metadata(temp.path()).unwrap();
        assert_eq!(discover_shims(&vault), BTreeSet::from(["CLAUDE.md".into()]));
    }
}
