//! Shipped declarative views and their vault overrides.
mod sidebar;

pub use sidebar::{sidebar_domains, SidebarDomain};

use crate::agent_imports::{Failure, RootedSource, Source as _};
use std::{borrow::Cow, path::Path};

pub const DOMAIN_PATH: &str = "@views/domain.md";
const DOMAIN_SOURCE: &str = include_str!("domain.md");

/// The canonical template is available without installing a file in the vault.
pub fn domain_source(root: &Path) -> Result<Cow<'static, str>, String> {
    Ok(match read_override(root, DOMAIN_PATH)? {
        Some(source) => Cow::Owned(source),
        None => Cow::Borrowed(DOMAIN_SOURCE),
    })
}

pub(super) fn is_domain_reference(target: &str) -> bool {
    matches!(
        super::parse::wikilink(target).unwrap_or(target),
        "@views/domain" | DOMAIN_PATH
    )
}

fn read_override(root: &Path, path: &str) -> Result<Option<String>, String> {
    for source in [root.join("@views"), root.join(path)] {
        match source.symlink_metadata() {
            Ok(meta) if meta.is_symlink() => return Err(format!("Cannot read {path} (symlink)")),
            Ok(_) => (),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("Cannot read {path} ({error})")),
        }
    }
    let rooted = RootedSource::new(root).map_err(|error| format!("{path}: {error:?}"))?;
    match rooted.read(&rooted.root().join(path), 256 * 1024) {
        Ok(source) => Ok(Some(source)),
        Err(Failure::Missing) => Ok(None),
        Err(error) => Err(format!("Cannot read {path} ({error:?})")),
    }
}
