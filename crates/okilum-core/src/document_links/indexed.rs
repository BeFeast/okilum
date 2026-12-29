//! Rendering consumes captured identities. Filesystem verification belongs to
//! the separate, lazy/background LinkPreparation job, never this resolver.
use super::*;
use crate::vault::LinkKey;
use std::{borrow::Cow, path::Path};

pub struct IndexedResolver<'a> {
    vault: &'a Vault,
    /// The inventory-wide index, fetched lazily: links that never name a file
    /// do not touch it. It is built once per inventory, not per resolver (#2803).
    assets: std::sync::OnceLock<std::sync::Arc<crate::vault::AttachmentIndex>>,
}
impl<'a> IndexedResolver<'a> {
    pub fn new(vault: &'a Vault) -> Self {
        Self {
            vault,
            assets: Default::default(),
        }
    }

    fn assets(&self) -> &crate::vault::AttachmentIndex {
        self.assets.get_or_init(|| self.vault.attachment_index())
    }

    fn asset_paths<'s>(&'s self, key: &str) -> impl Iterator<Item = &'s String> + 's {
        self.assets()
            .paths(self.vault, key)
            .filter(|path| self.vault.link_target_available(path))
    }

    pub(crate) fn vault_root(&self) -> &Path {
        &self.vault.root
    }

    pub fn parse(&self, source: &str, from: &str) -> Vec<ParsedLink> {
        // Unverified external paths cannot justify Obsidian's existing-file
        // fallback for otherwise invalid CommonMark destinations with spaces.
        super::paths::parse_with(source, |target| self.resolve(target, false, from), false)
    }

    pub(crate) fn finish_parse(
        &self,
        source: &str,
        from: &str,
        strict: Vec<ParsedLink>,
    ) -> Vec<ParsedLink> {
        super::paths::finish_parse(
            source,
            strict,
            |target| self.resolve(target, false, from),
            false,
        )
    }

    /// Translate only known, lexical in-vault OS paths. Unknown absolute paths
    /// remain candidates for lazy outside-file verification. No canonicalize.
    fn path<'p>(&self, path: &'p str) -> Cow<'p, str> {
        if !Path::new(path).is_absolute() {
            return Cow::Borrowed(path);
        }
        for root in self
            .vault
            .graph_root
            .iter()
            .chain(std::iter::once(&self.vault.root))
        {
            if root.as_os_str().is_empty() {
                continue;
            }
            if let Ok(relative) = Path::new(path).strip_prefix(root) {
                if !self.vault.graph_alias_path(relative) {
                    return Cow::Owned(format!("/{}", crate::vault::note_path(relative)));
                }
            }
        }
        Cow::Borrowed(path)
    }

    fn asset(&self, path: &str, wiki: bool, from: &str) -> Resolution {
        let key = path.link_key();
        let rooted = key.starts_with('/');
        let explicit = key.starts_with("./") || key.starts_with("../");
        let relative = if rooted || wiki && !explicit {
            self.vault.walk_relative(key.trim_start_matches('/'), "")
        } else {
            self.vault.walk_relative(&key, from)
        };
        let Some(relative) = relative else {
            return Resolution::Unresolved;
        };
        let exact = |key: &str| {
            let matches: Vec<_> = self
                .asset_paths(key)
                .filter(|path| path.link_key() == key)
                .cloned()
                .collect();
            match matches.as_slice() {
                [path] => Resolution::Resolved { path: path.clone() },
                [] => Resolution::Unresolved,
                _ => Resolution::Ambiguous {
                    candidates: matches,
                },
            }
        };
        let local = exact(&relative);
        if local != Resolution::Unresolved {
            return local;
        }
        if rooted
            || explicit
            || self.vault.indexed_occupied(&relative)
            || !self.vault.paths_complete()
        {
            return Resolution::Unresolved;
        }
        let root = exact(&key);
        if root != Resolution::Unresolved {
            return root;
        }
        if self.vault.indexed_occupied(&key) {
            return Resolution::Unresolved;
        }
        let paths: Vec<_> = self.asset_paths(&key).cloned().collect();
        match paths.as_slice() {
            [path] => Resolution::Resolved { path: path.clone() },
            [] => Resolution::Unresolved,
            _ => Resolution::Ambiguous { candidates: paths },
        }
    }

    /// Whether `resolve` treats `target` as a non-Markdown vault file. The
    /// link graph routes exactly these links through `resolve` (#2905).
    pub(crate) fn file_link(&self, target: &str, wiki: bool) -> bool {
        if !wiki && is_external_url(target) {
            return false;
        }
        let raw = target.split('#').next().unwrap_or(target);
        let raw = if wiki {
            raw.trim().to_owned()
        } else {
            decode(raw)
        };
        let path = self.path(&raw);
        let native_absolute = !wiki && Path::new(&raw).is_absolute();
        (native_absolute || !path.contains([':', '\\']))
            && Path::new(path.as_ref())
                .extension()
                .is_some_and(|ext| !ext.eq_ignore_ascii_case("md"))
    }

    pub fn resolve(&self, target: &str, wiki: bool, from: &str) -> ResolvedLink {
        let _phase = crate::open_diagnostics::phase("resolve_links");
        crate::open_diagnostics::count(
            if wiki {
                "wiki_resolutions"
            } else {
                "markdown_resolutions"
            },
            1,
        );
        if !wiki && is_external_url(target) {
            return ResolvedLink {
                url: target.into(),
                status: "external",
                candidates: vec![],
                heading: None,
                reason: None,
            };
        }
        let raw = target.split('#').next().unwrap_or(target);
        let raw = if wiki {
            raw.trim().to_owned()
        } else {
            decode(raw)
        };
        if !wiki && super::has_trailing_folder_slash(target) {
            if let Some(dir) =
                super::folder(target, wiki, self.vault, from, true).filter(|r| r.status == "folder")
            {
                return dir;
            }
        }
        let path = self.path(&raw);
        let native_absolute = !wiki && Path::new(&raw).is_absolute();
        let in_root = self
            .vault
            .graph_root
            .iter()
            .chain(std::iter::once(&self.vault.root))
            .any(|root| !root.as_os_str().is_empty() && Path::new(&raw).starts_with(root));
        let attachment = self.file_link(target, wiki);
        let (resolution, heading) = if attachment {
            let asset_res = self.asset(&path, wiki, from);
            if asset_res == Resolution::Unresolved {
                if let Some(dir) = super::folder(target, wiki, self.vault, from, true) {
                    return dir;
                }
            }
            (asset_res, None)
        } else {
            let normalized_target = if !wiki && path.as_ref() != raw {
                format!(
                    "{}{}",
                    encode(&path),
                    target
                        .split_once('#')
                        .map_or(String::new(), |(_, fragment)| format!("#{fragment}"))
                )
            } else {
                target.to_owned()
            };
            match destination(&normalized_target, wiki) {
                Destination::External(url) => {
                    return ResolvedLink {
                        url,
                        status: "external",
                        candidates: vec![],
                        heading: None,
                        reason: None,
                    }
                }
                Destination::Unsupported(_) if native_absolute && !in_root => {
                    if super::has_trailing_folder_slash(target) {
                        if let Some(dir) = super::folder(target, wiki, self.vault, from, true) {
                            return dir;
                        }
                    }
                    return outside_file(&raw, None);
                }
                Destination::Unsupported(reason) => {
                    if let Some(dir) = super::folder(target, wiki, self.vault, from, true) {
                        return dir;
                    }
                    return ResolvedLink {
                        url: format!(
                            "okilum://unsupported/{}",
                            encode(&format!("{reason} Target: {target}"))
                        ),
                        status: "unsupported",
                        candidates: vec![],
                        heading: None,
                        reason: Some(reason),
                    };
                }
                Destination::Note { heading, .. } => {
                    let resolution = if path.is_empty() {
                        Resolution::Resolved { path: from.into() }
                    } else if wiki {
                        self.vault.resolve_from(&path, from)
                    } else {
                        self.vault.resolve_markdown_indexed(&path, from)
                    };
                    (resolution, heading)
                }
            }
        };
        // Known vault-root spellings retain index identity. Unknown absolute
        // paths are displayed without probing whether an OS file exists there.
        if !wiki
            && Path::new(&raw).is_absolute()
            && !in_root
            && resolution == Resolution::Unresolved
        {
            return outside_file(&raw, heading);
        }
        if attachment {
            match resolution {
                Resolution::Resolved { path } => ResolvedLink {
                    url: format!("okilum://attachment/{}", encode(&path)),
                    status: "attachment",
                    candidates: vec![path],
                    heading: None,
                    reason: None,
                },
                Resolution::Ambiguous { candidates } => ResolvedLink {
                    url: format!("{}{}", render::AMBIGUOUS_SCHEME, encode(target)),
                    status: "ambiguous",
                    candidates,
                    heading: None,
                    reason: None,
                },
                Resolution::Unresolved => ResolvedLink {
                    url: format!("{}{}", render::UNRESOLVED_SCHEME, encode(target)),
                    status: "unresolved",
                    candidates: vec![],
                    heading: None,
                    reason: None,
                },
            }
        } else {
            resolved_note(resolution, target, wiki, heading)
        }
    }
}

fn outside_file(path: &str, heading: Option<String>) -> ResolvedLink {
    ResolvedLink {
        url: format!("okilum://outside-file/{}", encode(path)),
        status: "outside_file",
        candidates: vec![],
        heading,
        reason: Some("File verification is deferred."),
    }
}

#[cfg(test)]
mod edit2803_tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn file_symlink_targets_resolve_only_when_available() {
        use std::{fs, os::unix::fs::symlink};

        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("notes")).unwrap();
        for path in [
            "notes/start.md",
            "available.md",
            "unavailable.md",
            "real.md",
        ] {
            fs::write(root.path().join(path), "# Note").unwrap();
        }
        symlink("../real.md", root.path().join("notes/available.md")).unwrap();
        symlink("missing.md", root.path().join("notes/unavailable.md")).unwrap();
        let vault = Vault::scan_metadata(root.path()).unwrap();
        let resolver = IndexedResolver::new(&vault);
        let (_, report) = crate::open_diagnostics::capture(|| {
            let available = resolver.resolve("available.md", false, "notes/start.md");
            assert_eq!(available.status, "resolved");
            assert_eq!(available.candidates, ["notes/available.md"]);
            for (target, wiki) in [
                ("unavailable.md", false),
                ("./unavailable.md", false),
                ("notes/unavailable", true),
            ] {
                let unavailable = resolver.resolve(target, wiki, "notes/start.md");
                assert_eq!(unavailable.status, "unresolved", "{target}");
                assert!(unavailable.candidates.is_empty(), "{target}");
            }
        });
        assert_eq!(report.phases.get("filesystem").map_or(0, |p| p.calls), 0);
    }

    #[test]
    fn ordinary_note_links_never_build_a_project_attachment_index() {
        let mut vault = Vault::from_note_paths(["note.md".into(), "target.md".into()]);
        vault
            .entries
            .extend((0..4000).map(|i| crate::vault::VaultEntry {
                path: format!("src/package/module_{i}.rs"),
                kind: crate::vault::EntryKind::Attachment,
            }));
        let resolver = IndexedResolver::new(&vault);
        for _ in 0..10 {
            let links = resolver.parse("# Small\n\n[[target]]\n", "note.md");
            assert_eq!(links.len(), 1);
            assert!(resolver.assets.get().is_none());
        }
        assert_eq!(
            resolver
                .resolve("src/package/module_42.rs", true, "note.md")
                .status,
            "attachment"
        );
        assert!(
            resolver.assets.get().is_some(),
            "asset links still use the complete inventory"
        );
    }
}
