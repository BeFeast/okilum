//! Shared storage for local per-vault preferences and ledgers.
use crate::reader_sidebar;
use std::path::Path;

/// Stable per-vault key for local preference and ledger files.
pub fn vault_key(root: &Path) -> String {
    let keyed = reader_sidebar::State::path(Path::new(""), root);
    keyed
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Atomic write for local preference and ledger JSON files.
pub fn atomic_store(path: &Path, json: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    let directory = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(directory)?;
    let temporary = directory.join(format!(".ledger-{}", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut file = std::fs::File::create(&temporary)?;
        file.write_all(json.as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}
