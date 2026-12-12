//! Validated, local-only Reader entry points. Validation never creates files.
use std::path::{Path, PathBuf};

use anyhow::{bail, Context as _, Result};
use sha2::{Digest, Sha256};

mod missing_note;
pub(crate) use missing_note::resolve_explicit_path;

/// Resolve the requested path while preserving the name of a vault file link.
pub(super) fn resolve_requested_path(path: &Path, root: Option<&Path>) -> std::io::Result<PathBuf> {
    if let Some(link) = root.and_then(|root| okilum_core::note_symlink::vault_link_path(root, path))
    {
        return Ok(link);
    }
    okilum_core::vault::canonical_root(path)
}

pub(super) fn enclosing_link_vault(path: &Path, roots: &[PathBuf]) -> Option<PathBuf> {
    let parent = path.parent()?;
    if !okilum_core::note_symlink::is_vault_symlink_note_path(path) {
        return None;
    }
    roots
        .iter()
        .filter(|root| path.starts_with(root))
        .max_by_key(|root| root.components().count())
        .cloned()
        .or_else(|| okilum_core::vault_descriptor::find_enclosing_marked_vault(parent, roots))
        .filter(|root| okilum_core::note_symlink::vault_link_path(root, path).is_some())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OpenIntent {
    pub root: PathBuf,
    pub single_file: bool,
    pub note: Option<String>,
    /// Only an explicit open may create a note; validation itself stays read-only.
    pub created_note: bool,
}

impl OpenIntent {
    pub fn validate(
        path: &Path,
        explicit_root: Option<&Path>,
        reusable_root: Option<&Path>,
    ) -> Result<Self> {
        Self::validate_inner(path, explicit_root, reusable_root, true)
    }

    /// A validated snapshot supplies the bytes; still check current path identity
    /// and containment, without hydrating a cloud-backed primary document.
    pub(crate) fn validate_cached(
        path: &Path,
        explicit_root: Option<&Path>,
        reusable_root: Option<&Path>,
    ) -> Result<Self> {
        Self::validate_inner(path, explicit_root, reusable_root, false)
    }

    fn validate_inner(
        path: &Path,
        explicit_root: Option<&Path>,
        reusable_root: Option<&Path>,
        read_primary: bool,
    ) -> Result<Self> {
        let path = resolve_requested_path(path, explicit_root.or(reusable_root))
            .context("The requested path is missing or inaccessible")?;
        let explicit_root = explicit_root
            .map(|root| {
                let root = okilum_core::vault::canonical_root(root)
                    .context("The selected root is inaccessible")?;
                if !root.is_dir() {
                    bail!("The selected root must be a directory");
                }
                if !path.starts_with(&root) {
                    bail!("The requested path is outside the selected root");
                }
                Ok(root)
            })
            .transpose()?;
        if path.is_dir() {
            std::fs::read_dir(&path).context("The requested directory cannot be read")?;
            if explicit_root.as_ref().is_some_and(|root| root != &path) {
                bail!("A folder and a different explicit root are contradictory");
            }
            return Ok(Self {
                root: path,
                single_file: false,
                note: None,
                created_note: false,
            });
        }
        let log = okilum_core::log::is_log_path(&path);
        let plain = super::reader_delimited::previewable(&path.to_string_lossy());
        let markdown = path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("md"));
        // Inside an explicitly chosen vault any file opens as it would from the file
        // tree (PDF, image, archive…); a lone file still has to be a document kind.
        let in_vault = explicit_root.is_some();
        let linked = okilum_core::note_symlink::is_vault_symlink_note_path(&path);
        if !(linked || path.is_file()) || !(log || plain || markdown || in_vault) {
            bail!("Choose a local Markdown, CSV, TSV, text, code or log file, or a folder");
        }
        // Fail before constructing a Reader rather than falling back to its first note.
        // Damaged Markdown is displayable read-only; encoding is not an admission gate.
        if read_primary && !linked && (log || plain || !markdown) {
            std::fs::File::open(&path).context("The file cannot be read")?;
        } else if read_primary && !linked {
            let root = explicit_root
                .as_deref()
                .or(reusable_root)
                .filter(|root| path.starts_with(root))
                .or_else(|| path.parent())
                .context("The document has no containing directory")?;
            okilum_core::vault::read_note_source_bytes(root, &path)
                .context("The Markdown file cannot be read")?;
        }
        let parent = path
            .parent()
            .context("The document has no containing directory")?;
        let reusable = reusable_root
            .and_then(|root| okilum_core::vault::canonical_root(root).ok())
            .filter(|root| root.is_dir() && path.starts_with(root));
        let single_file = explicit_root.is_none() && reusable.is_none();
        let root = explicit_root
            .or(reusable)
            .unwrap_or_else(|| parent.to_path_buf());
        let relative = path.strip_prefix(&root)?;
        relative
            .to_str()
            .context("The document path is not valid UTF-8")?;
        let note = okilum_core::vault::note_path(relative);
        Ok(Self {
            single_file,
            root,
            note: Some(note),
            created_note: false,
        })
    }

    /// The caller provides the OS application cache base, never the document root.
    pub fn cache_path(&self, cache_base: &Path) -> PathBuf {
        let digest = Sha256::digest(self.root.as_os_str().as_encoded_bytes());
        cache_base
            .join("okilum")
            .join("reader")
            .join(format!("{digest:x}"))
    }
}

/// One close routine for every user close of a Reader window (#2805): the
/// native platform request and, with Linux client-side decorations (GNOME
/// Wayland), the title bar's own close button, which otherwise removes the
/// window directly and skips the origin record, window geometry, the
/// deleted-note choice and the final save. `true` means close now.
pub(crate) fn request_reader_close(
    reader: &gpui::WeakEntity<super::Reader>,
    origin: &'static str,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    super::reader_diagnostics::window_close_requested(window, cx, origin);
    super::window_state::record_window(window, cx);
    reader
        .update(cx, |reader, cx| reader.prepare_window_close(window, cx))
        .unwrap_or(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;
    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!("okilum-open-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(p.join("notes space")).unwrap();
            std::fs::write(
                p.join("notes space/Заметка.md"),
                "# Landing\n\n[sibling](same.md)\n",
            )
            .unwrap();
            std::fs::write(p.join("notes space/same.md"), "sibling").unwrap();
            std::fs::write(p.join("same.md"), "root collision").unwrap();
            Self(p)
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    /// #1129: a second vault opened in an isolated instance (QA, a portable copy) must not go to
    /// the user's shared cache, whose retention would evict the user's own Reader caches.
    #[test]
    fn an_isolated_instance_keeps_every_vault_cache_and_its_retention_to_itself() {
        use crate::reader_cache::Lease;
        let temp = tempfile::tempdir().unwrap();
        let state = temp.path().join("qa-state");
        let shared = temp.path().join("user-cache");
        let vault = |name: &str| {
            let root = temp.path().join(name);
            std::fs::create_dir_all(&root).unwrap();
            root
        };
        let intent = |root: &Path| OpenIntent {
            root: root.to_path_buf(),
            single_file: false,
            note: None,
            created_note: false,
        };

        // Not isolated: the OS cache (positive control that the two scopes differ).
        let os_base = cache_base_with(None).unwrap();
        assert!(!os_base.starts_with(&state));
        // Isolated: every vault, whichever window opens it, resolves under the state directory.
        let isolated = cache_base_with(Some(state.clone())).unwrap();
        assert_eq!(isolated, state.join("cache"));
        let (a, b) = (vault("vault-a"), vault("vault-b"));
        for root in [&a, &b] {
            let path = intent(root).cache_path(&isolated);
            assert!(
                path.starts_with(state.join("cache/okilum/reader")),
                "{path:?}"
            );
            assert_ne!(path, intent(root).cache_path(&os_base));
        }

        // Retention orders caches by the modification time of their `.usage/<hash>.opened`
        // marker. Set explicit times instead of waiting for the clock to tick: how far apart two
        // writes land depends on the filesystem's timestamp granularity and on how loaded the
        // machine is, and a test that relies on it fails now and then (#1171).
        let opened_at = |path: &Path, seconds: u64| {
            let name = path.file_name().unwrap().to_str().unwrap().to_owned();
            let marker = path
                .parent()
                .unwrap()
                .join(".usage")
                .join(format!("{name}.opened"));
            std::fs::OpenOptions::new()
                .write(true)
                .open(marker)
                .unwrap()
                .set_modified(
                    std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(seconds),
                )
                .unwrap();
        };
        // The user's own Reader holds three registered vault caches in the shared base.
        let mut theirs = Vec::new();
        for n in 0..3u64 {
            let root = vault(&format!("theirs-{n}"));
            let path = intent(&root).cache_path(&shared);
            let lease = Lease::acquire(path.clone(), &root).unwrap();
            lease.mark_published().unwrap();
            opened_at(&path, 1_000 + n);
            std::fs::write(path.join("reader-startup.json"), "derived cache").unwrap();
            theirs.push(path);
        }
        // The isolated instance opens four vaults, the first the least recently opened;
        // retention (three kept) must evict exactly that one, among its own caches.
        let mut evicted = Vec::new();
        let mut mine = Vec::new();
        for n in 0..4u64 {
            let root = vault(&format!("mine-{n}"));
            let path = intent(&root).cache_path(&isolated);
            let lease = Lease::acquire(path.clone(), &root).unwrap();
            lease.mark_published().unwrap();
            opened_at(&path, 2_000 + n);
            evicted.extend(lease.prune().unwrap().removed);
            mine.push(path);
        }
        assert_eq!(
            evicted,
            [mine[0].clone()],
            "positive control: retention ran, and evicted the oldest of its own caches"
        );
        assert!(evicted[0].starts_with(state.join("cache")), "{evicted:?}");
        for path in theirs {
            assert!(
                path.join("reader-startup.json").is_file(),
                "the user's cache {path:?} is untouched"
            );
        }
    }

    #[test]
    fn exact_file_and_root_precedence_do_not_select_namesake() {
        let f = Fixture::new();
        let file = f.0.join("notes space/Заметка.md");
        let before = std::fs::read(&file).unwrap();
        let alone = OpenIntent::validate(&file, None, None).unwrap();
        assert_eq!(alone.root, f.0.join("notes space"));
        assert_eq!(alone.note.as_deref(), Some("Заметка.md"));
        std::fs::create_dir(f.0.join(".obsidian")).unwrap();
        let hinted = OpenIntent::validate(&file, None, None).unwrap();
        assert_eq!(hinted, alone);
        assert!(hinted.single_file);
        let explicit = OpenIntent::validate(&file, Some(&alone.root), Some(&f.0)).unwrap();
        assert!(!explicit.single_file);
        assert_eq!(explicit.root, alone.root);
        assert_eq!(
            OpenIntent::validate(&file, None, Some(&alone.root)).unwrap(),
            explicit
        );
        assert_eq!(std::fs::read(file).unwrap(), before);
        assert!(!f.0.join(".okilum-index").exists());
        assert!(!hinted
            .cache_path(&std::env::temp_dir().join("cache"))
            .starts_with(&f.0));
    }
    #[test]
    fn refusals_have_successful_exact_open_positive_control() {
        let f = Fixture::new();
        let file = f.0.join("same.md");
        assert_eq!(
            OpenIntent::validate(&file, Some(&f.0), None)
                .unwrap()
                .note
                .as_deref(),
            Some("same.md")
        );
        assert!(
            OpenIntent::validate(&file, Some(&f.0.join("notes space")), None)
                .unwrap_err()
                .to_string()
                .contains("outside")
        );
        assert!(OpenIntent::validate(&f.0.join("absent.md"), None, None).is_err());
        std::fs::write(f.0.join("other.txt"), "text").unwrap();
        assert!(OpenIntent::validate(&f.0.join("other.txt"), None, None).is_ok());
        std::fs::write(f.0.join("other.bin"), "text").unwrap();
        assert!(OpenIntent::validate(&f.0.join("other.bin"), None, None).is_err());
        assert!(OpenIntent::validate(&f.0.join("notes space"), Some(&f.0), None).is_err());
        assert_eq!(OpenIntent::validate(&f.0, None, None).unwrap().root, f.0);
    }
    #[test]
    fn damaged_text_documents_open_but_unsupported_files_stay_rejected() {
        let f = Fixture::new();
        let names = ["service.log", "events.JSONL", "events.ndjson", "app.logfmt"];
        for name in names {
            // Logs and damaged Markdown both admit a read-only display.
            std::fs::write(f.0.join(name), b"{\"level\":\"info\"}\n\xff\xfe\n").unwrap();
            let intent = OpenIntent::validate(&f.0.join(name), None, None).unwrap();
            assert!(intent.single_file, "{name}");
            assert_eq!(intent.note.as_deref(), Some(name));
            assert_eq!(intent.root, f.0.canonicalize().unwrap());
        }
        std::fs::write(f.0.join("binary.md"), b"\xff\xfe").unwrap();
        assert_eq!(
            OpenIntent::validate(&f.0.join("binary.md"), None, None)
                .unwrap()
                .note
                .as_deref(),
            Some("binary.md")
        );
        assert_eq!(std::fs::read(f.0.join("binary.md")).unwrap(), [0xff, 0xfe]);
        // Code files open directly since #998; other kinds stay rejected.
        std::fs::write(f.0.join("data.json"), b"{}").unwrap();
        assert!(
            OpenIntent::validate(&f.0.join("data.json"), None, None)
                .unwrap()
                .single_file
        );
        std::fs::write(f.0.join("archive.zip"), b"PK").unwrap();
        assert!(OpenIntent::validate(&f.0.join("archive.zip"), None, None)
            .unwrap_err()
            .to_string()
            .contains("code or log file"));
        assert!(OpenIntent::validate(&f.0.join("absent.log"), None, None).is_err());
    }
    #[test]
    fn any_file_opens_inside_an_explicit_vault() {
        // `--vault <v> --note x.zip` opens like a click in the file tree (#1080).
        let f = Fixture::new();
        for name in ["archive.zip", "scan.pdf", "photo.png"] {
            std::fs::write(f.0.join(name), b"PK").unwrap();
            let intent = OpenIntent::validate(&f.0.join(name), Some(&f.0), None).unwrap();
            assert!(!intent.single_file, "{name}");
            assert_eq!(intent.note.as_deref(), Some(name));
        }
        assert!(OpenIntent::validate(&f.0.join("absent.zip"), Some(&f.0), None).is_err());
    }
}

pub(crate) enum Command {
    Help,
    Launch(Box<super::Opts>),
    /// Remove this user's Okilum data, keeping vaults (#974).
    UninstallData {
        assume_yes: bool,
    },
    /// Print what the binary was built with, for QA tooling (#1043).
    BuildInfo,
}

pub(crate) fn parse_args(
    args: impl IntoIterator<Item = std::ffi::OsString>,
    mut opts: super::Opts,
) -> Result<Command> {
    let mut args = args.into_iter();
    let mut positional = None;
    let mut literal = false;
    let mut explicit_reader = false;
    let mut explicit_vault = false;
    while let Some(arg) = args.next() {
        if !literal && arg == "--" {
            literal = true;
            continue;
        }
        if !literal && (arg == "--help" || arg == "-h") {
            return Ok(Command::Help);
        }
        if !literal && arg == "--build-info" {
            if args.next().is_some() {
                bail!("--build-info takes no other arguments");
            }
            return Ok(Command::BuildInfo);
        }
        if !literal && arg == "--uninstall-data" {
            // Standalone: never combined with a document or vault launch.
            let rest: Vec<_> = args.by_ref().collect();
            return match rest
                .iter()
                .map(|a| a.to_str())
                .collect::<Vec<_>>()
                .as_slice()
            {
                [] => Ok(Command::UninstallData { assume_yes: false }),
                [Some("--yes")] => Ok(Command::UninstallData { assume_yes: true }),
                _ => bail!("--uninstall-data accepts only --yes"),
            };
        }
        let mut value = || {
            args.next()
                .context("An option is missing its required value")
        };
        if !literal {
            match arg.to_str() {
                Some("--restore-vault-window") => {
                    let root = PathBuf::from(value()?);
                    let note = value()?
                        .into_string()
                        .map_err(|_| anyhow::anyhow!("Note path must be UTF-8"))?;
                    opts.restart_windows
                        .push(super::reader_update_restart::Window::Vault {
                            root,
                            note: Some(note).filter(|note| !note.is_empty()),
                        });
                    continue;
                }
                Some("--restore-quick-window") => {
                    let root = PathBuf::from(value()?);
                    let note = value()?
                        .into_string()
                        .map_err(|_| anyhow::anyhow!("Note path must be UTF-8"))?;
                    opts.restart_windows
                        .push(super::reader_update_restart::Window::Quick {
                            root,
                            note: Some(note).filter(|note| !note.is_empty()),
                        });
                    continue;
                }
                Some("--restore-file-window") => {
                    opts.restart_windows
                        .push(super::reader_update_restart::Window::File {
                            path: PathBuf::from(value()?),
                        });
                    continue;
                }
                Some("--update-restart-attempt") => {
                    opts.update_restart_attempt = value()?.into_string().ok();
                    continue;
                }
                Some("--vault") => {
                    explicit_reader = true;
                    explicit_vault = true;
                    opts.vault = Some(value()?.into());
                    continue;
                }
                Some("--new-draft") => {
                    opts.new_draft = true;
                    continue;
                }
                Some("--single-file") => {
                    explicit_reader = true;
                    opts.single_file = true;
                    continue;
                }
                Some("--index-dir") => {
                    opts.index_dir = Some(value()?.into());
                    continue;
                }
                Some("--note") => {
                    explicit_reader = true;
                    let note = value()?
                        .into_string()
                        .map_err(|_| anyhow::anyhow!("Note path must be UTF-8"))?;
                    opts.note = Some(okilum_core::vault::note_path(Path::new(&note)));
                    continue;
                }
                Some("--query") => {
                    opts.query = Some(
                        value()?
                            .into_string()
                            .map_err(|_| anyhow::anyhow!("Query must be UTF-8"))?,
                    );
                    continue;
                }
                Some("--managed-workspace") => {
                    opts.managed_workspace = true;
                    continue;
                }
                Some("--brain-endpoint") => {
                    let address: std::net::SocketAddr =
                        value()?.to_str().context("Invalid endpoint")?.parse()?;
                    if !address.ip().is_loopback() {
                        bail!("--brain-endpoint requires a loopback IP:PORT");
                    }
                    opts.brain_endpoint = Some(address);
                    continue;
                }
                Some("--html") => {
                    opts.use_html = true;
                    continue;
                }
                Some("--jump") => {
                    opts.jump = true;
                    continue;
                }
                Some("--copy-source") => {
                    opts.copy_source = true;
                    continue;
                }
                Some("--no-history") => {
                    opts.no_history = true;
                    continue;
                }
                Some(s) if s.starts_with('-') => bail!("Unknown option: {s}"),
                _ => {}
            }
        }
        // `okilum okilum://…` (OS handlers pass the clicked link) (#1049).
        if !literal && arg.to_str().is_some_and(|a| has_scheme(a, "okilum:")) {
            if opts
                .link
                .replace(arg.to_string_lossy().into_owned())
                .is_some()
            {
                bail!("Open one link per CLI invocation");
            }
            continue;
        }
        // `%u` in the .desktop file may hand a local file as a file: URL.
        let arg = match arg.to_str() {
            Some(a) if !literal && has_scheme(a, "file:") => file_url_path(a)?.into_os_string(),
            _ => arg,
        };
        // Several log files open together in one view (#1160); anything
        // else is one path per invocation.
        let path = PathBuf::from(arg);
        match &positional {
            None => positional = Some(path),
            Some(first)
                if okilum_core::log::is_log_path(first) && okilum_core::log::is_log_path(&path) =>
            {
                opts.extra_logs.push(path)
            }
            Some(_) => {
                bail!("Open one file or folder per CLI invocation; several log files open together")
            }
        }
    }
    if opts.new_draft {
        if explicit_reader
            || positional.is_some()
            || opts.link.is_some()
            || !opts.restart_windows.is_empty()
            || opts.brain_endpoint.is_some()
            || opts.managed_workspace
        {
            bail!("--new-draft cannot be combined with another launch target");
        }
        opts.vault = None;
    }
    if !opts.restart_windows.is_empty() {
        if positional.is_some()
            || explicit_reader
            || opts.link.is_some()
            || opts.brain_endpoint.is_some()
            || opts.managed_workspace
        {
            bail!("Update window restoration cannot be combined with another launch target");
        }
        opts.vault = None;
    }
    #[cfg(not(all(unix, feature = "brain")))]
    if opts.brain_endpoint.is_some() || opts.managed_workspace {
        bail!("Brain and managed workspace are unavailable in this Reader build");
    }
    if opts.brain_endpoint.is_some() || opts.managed_workspace {
        if positional.is_some() || explicit_reader {
            bail!("A Reader path cannot be combined with a managed launch");
        }
        // An explicit managed launch takes precedence over inherited Reader defaults.
        opts.vault = None;
    }
    if opts.single_file {
        if explicit_vault {
            bail!("--single-file cannot be combined with --vault");
        }
        if opts.link.is_some() {
            bail!("--single-file cannot be combined with a link");
        }
        if positional.is_none() {
            bail!("--single-file requires a file path");
        }
        // An explicit single-file launch takes precedence over inherited OKILUM_VAULT.
        opts.vault = None;
    }
    if let Some(path) = positional {
        if opts.note.is_some() {
            bail!("A positional path cannot be combined with --note");
        }
        if opts.jump {
            bail!("--jump cannot replace an explicitly requested document");
        }
        opts.open_path = Some(path);
    } else if opts.vault.is_some() {
        if opts
            .note
            .as_ref()
            .is_some_and(|note| Path::new(note).is_absolute())
        {
            bail!("--note must be relative to --vault");
        }
    } else if opts.note.is_some() {
        bail!("--note requires --vault");
    }
    Ok(Command::Launch(Box::new(opts)))
}

/// Where derived caches live. An isolated instance (an absolute `OKILUM_STATE_DIR`: QA, a
/// portable copy) owns them under `<state>/cache`, exactly as it owns its config under
/// `<state>/config`, for every window and the first-run folder picker. Without that, a second
/// vault opened in such an instance went to the user's shared cache, and its retention (the three
/// most recently opened vaults) evicted caches that belong to the user's own Reader (#1129).
pub(crate) fn cache_base() -> Result<PathBuf> {
    cache_base_with(crate::reader_history::isolated_state_directory())
}

fn cache_base_with(isolated_state: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(state) = isolated_state {
        return Ok(state.join("cache"));
    }
    #[cfg(target_os = "macos")]
    let base = std::env::var_os("HOME").map(|home| PathBuf::from(home).join("Library/Caches"));
    #[cfg(all(unix, not(target_os = "macos")))]
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")));
    #[cfg(windows)]
    let base = dirs::cache_dir();
    base.filter(|p| p.is_absolute())
        .context("No absolute application cache directory is available; supply --index-dir")
}

/// Compute without touching the filesystem; preparation validates before writes.
pub(crate) fn cache_candidate_path(root: &Path) -> Result<PathBuf> {
    Ok(OpenIntent {
        root: root.to_path_buf(),
        single_file: false,
        note: None,
        created_note: false,
    }
    .cache_path(&cache_base()?))
}

pub(crate) fn cache_path_for(root: &Path, opts: &super::Opts) -> Result<PathBuf> {
    if let Some(path) = &opts.index_dir {
        return Ok(path.clone());
    }
    #[cfg(test)]
    if let Some(base) = &opts.cache_base_override {
        return Ok(OpenIntent {
            root: root.to_owned(),
            single_file: false,
            note: None,
            created_note: false,
        }
        .cache_path(base));
    }
    cache_candidate_path(root)
}

/// Compatibility seam for the session owner. Cache validation belongs to the
/// background preparation job, never to creation of a Reader window.
#[allow(dead_code)]
pub(crate) fn apply_intent(opts: &mut super::Opts, intent: &OpenIntent) -> Result<()> {
    opts.vault = Some(intent.root.clone());
    opts.note = intent.note.clone();
    Ok(())
}

/// `value` starts with `scheme` (case-insensitive) and has more after it.
/// `get` keeps a multi-byte first character from panicking the slice.
fn has_scheme(value: &str, scheme: &str) -> bool {
    value.len() > scheme.len()
        && value
            .get(..scheme.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(scheme))
}

pub(crate) fn file_url_path(value: &str) -> Result<PathBuf> {
    let url = url::Url::parse(value).context("Invalid file-open URL")?;
    if url.scheme() != "file"
        || url.query().is_some()
        || url.fragment().is_some()
        || url
            .host_str()
            .is_some_and(|host| host != "localhost" && !host.is_empty())
    {
        bail!("Only local file URLs without query or fragment can be opened");
    }
    url.to_file_path()
        .map_err(|_| anyhow::anyhow!("The file-open URL is not a local path"))
}

use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex, v_flex, ActiveTheme as _, Disableable as _, Root, Sizable, TitleBar,
};

#[derive(Default)]
pub(crate) struct Readers(Vec<(WeakEntity<super::Reader>, PathBuf)>);
impl Global for Readers {}

/// Live Readers of this process, any window.
pub(crate) fn readers(cx: &App) -> Vec<Entity<super::Reader>> {
    cx.try_global::<Readers>()
        .map(|readers| readers.0.iter().filter_map(|(r, _)| r.upgrade()).collect())
        .unwrap_or_default()
}

pub(crate) fn register(reader: WeakEntity<super::Reader>, root: PathBuf, cx: &mut App) {
    if cx.try_global::<Readers>().is_some() {
        let entity_id = reader.entity_id();
        let readers = &mut cx.global_mut::<Readers>().0;
        readers.retain(|(old, _)| old.entity_id() != entity_id && old.upgrade().is_some());
        readers.push((reader, root.clone()));
        super::reader_open_windows::record_soon(cx);
        super::vault_name::watch(root, cx);
        // Refresh successor resolution on other open archive windows so a newly
        // opened successor vault flips "Locate vault …" to "Open in vault …".
        cx.defer(move |cx| {
            for other in super::reader_open::readers(cx) {
                if other.entity_id() != entity_id && other.read(cx).archive_state.is_archive() {
                    other.update(cx, |reader, cx| reader.refresh_archive_state(false, cx));
                }
            }
        });
    }
}

/// Another open Reader window (not `except`) shows `root`. Never reads
/// `except`, so a Reader may ask about itself while it is being updated.
pub(crate) fn root_open_elsewhere(root: &Path, except: EntityId, cx: &App) -> bool {
    cx.try_global::<Readers>().is_some_and(|readers| {
        readers.0.iter().any(|(reader, registered)| {
            reader.entity_id() != except
                && registered == root
                && reader
                    .upgrade()
                    .is_some_and(|r| cx.windows().contains(&r.read(cx).reader_window))
        })
    })
}

fn reusable_roots(cx: &App) -> Vec<PathBuf> {
    cx.try_global::<Readers>()
        .map(|readers| {
            readers
                .0
                .iter()
                .rev()
                .filter(|(reader, _)| {
                    reader.upgrade().is_some_and(|r| {
                        let reader = r.read(cx);
                        !reader.single_file && cx.windows().contains(&reader.reader_window)
                    })
                })
                .map(|(_, root)| root.clone())
                .collect()
        })
        .unwrap_or_default()
}

actions!(reader_open, [OpenFile, OpenFolder, NewVault, NewWindow]);

#[cfg(target_os = "macos")]
pub(crate) const NEW_SCRATCH_KEY: &str = "cmd-alt-n";
#[cfg(not(target_os = "macos"))]
pub(crate) const NEW_SCRATCH_KEY: &str = "alt-n";

pub(crate) fn install(cx: &mut App) {
    cx.set_global(Readers::default());
    cx.set_global(super::reader_startup::Startup::default());
    #[cfg(target_os = "macos")]
    let (file_key, folder_key) = ("cmd-o", "cmd-shift-o");
    #[cfg(not(target_os = "macos"))]
    let (file_key, folder_key) = ("ctrl-o", "ctrl-shift-o");
    cx.bind_keys([
        KeyBinding::new(file_key, OpenFile, None),
        KeyBinding::new(folder_key, OpenFolder, None),
        // Secondary fallback from #3436; bound first so NEW_SCRATCH_KEY
        // has highest precedence in menus, tooltips and hints (#3458).
        KeyBinding::new("secondary-f7", super::NewUntitled, None),
        KeyBinding::new(NEW_SCRATCH_KEY, super::NewUntitled, None),
    ]);
    #[cfg(target_os = "macos")]
    cx.bind_keys([KeyBinding::new("cmd-shift-n", NewWindow, None)]);
    #[cfg(not(target_os = "macos"))]
    cx.bind_keys([KeyBinding::new("ctrl-shift-n", NewWindow, None)]);
    cx.on_action(|_: &NewWindow, cx| new_window(cx));
    cx.on_action(|_: &OpenFile, cx| pick(false, cx));
    cx.on_action(|_: &OpenFolder, cx| pick(true, cx));
    cx.on_action(|_: &NewVault, cx| new_vault(cx));
    // Reader windows handle this themselves. The start screen and other
    // windows without a Reader use the app's draft storage directly.
    cx.on_action(|_: &super::NewUntitled, cx| super::reader_startup::new_file(cx));
    // The start screen's keys and its New file (#3208).
    super::reader_welcome::install(cx);
}

pub(crate) fn file_menu() -> Menu {
    Menu {
        name: "File".into(),
        disabled: false,
        items: vec![
            MenuItem::action("New Untitled File", super::NewUntitled),
            MenuItem::action("Recent (all vaults)…", super::ShowRecentFiles),
            MenuItem::action("Open File…", OpenFile),
            MenuItem::action("Open Folder…", OpenFolder),
            MenuItem::action("New Vault…", NewVault),
            MenuItem::action("New Window", NewWindow),
        ],
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ControlsPresentation {
    Entry,
    Toolbar,
}

pub(crate) fn controls(presentation: ControlsPresentation) -> impl IntoElement {
    h_flex()
        .gap_2()
        .child(
            Button::new("open-reader-file")
                .debug_selector(|| "reader-open-file".into())
                .label("Open file…")
                .when(presentation == ControlsPresentation::Toolbar, |button| {
                    button.small()
                })
                .when(presentation == ControlsPresentation::Entry, |button| {
                    button.primary()
                })
                .on_click(|_, _, cx| pick(false, cx)),
        )
        .child(
            Button::new("open-reader-folder")
                .debug_selector(|| "reader-open-folder".into())
                .label("Open folder…")
                .when(presentation == ControlsPresentation::Toolbar, |button| {
                    button.small()
                })
                .when(presentation == ControlsPresentation::Entry, |button| {
                    button.primary()
                })
                .on_click(|_, _, cx| pick(true, cx)),
        )
}

/// The picker's confirm button. A vault opens editable, so the folder button
/// promises nothing more (#1122, #1116); the same text on every OS.
fn picker_prompt(folder: bool) -> &'static str {
    if folder {
        "Open folder"
    } else {
        "Open Markdown, CSV, TSV, text or log file"
    }
}

fn pick(folder: bool, cx: &mut App) {
    let result = cx.prompt_for_paths(PathPromptOptions {
        files: !folder,
        directories: folder,
        multiple: false,
        prompt: Some(picker_prompt(folder).into()),
    });
    cx.spawn(async move |cx| {
        let result = match result.await {
            Ok(result) => result,
            Err(error) => Err(anyhow::anyhow!("File picker failed: {error}")),
        };
        let result = cx
            .background_executor()
            .spawn(async move { picker_path(result, folder) })
            .await;
        cx.update(|cx| match result {
            Ok(Some(path)) => dispatch_path(&path, cx),
            Ok(None) => {}
            Err(error) => show_error(error, cx),
        });
    })
    .detach();
}

/// Name a new folder in the system save dialog, create it and open it as a
/// vault (#1357): someone without notes can start without making a folder in
/// a file dialog first.
fn new_vault(cx: &mut App) {
    #[cfg(windows)]
    let home = dirs::home_dir();
    #[cfg(not(windows))]
    let home = std::env::var_os("HOME").map(PathBuf::from);
    // Documents when there is one, as Obsidian and most editors suggest.
    let start = home
        .map(|home| {
            let documents = home.join("Documents");
            if documents.is_dir() {
                documents
            } else {
                home
            }
        })
        .unwrap_or_else(std::env::temp_dir);
    let result = cx.prompt_for_new_path(&start, Some("Notes"));
    cx.spawn(async move |cx| {
        let chosen = match result.await {
            Ok(Ok(chosen)) => chosen,
            Ok(Err(error)) => {
                cx.update(|cx| show_error(anyhow::anyhow!("Folder dialog failed: {error}"), cx));
                return;
            }
            Err(_) => None,
        };
        let Some(path) = chosen else {
            return;
        };
        let created = cx
            .background_executor()
            .spawn(async move { create_vault_folder(&path).map(|()| path) })
            .await;
        cx.update(|cx| match created {
            // The folder was made to be a vault, never a folder view (#3098).
            Ok(path) => dispatch_vault(&path, cx),
            Err(error) => show_error(error, cx),
        });
    })
    .detach();
}

/// The folder for a new vault: created, or an empty folder that is already
/// there (the save dialog lets you pick one). Anything else is refused rather
/// than opened, so «New Vault» never turns out to be an existing vault.
pub(crate) fn create_vault_folder(path: &Path) -> Result<()> {
    match std::fs::create_dir(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let empty = std::fs::read_dir(path)
                .ok()
                .is_some_and(|mut entries| entries.next().is_none());
            if empty {
                Ok(())
            } else {
                bail!(
                    "“{}” already exists. Choose another name, or use Open folder… for an existing vault.",
                    path.file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_else(|| path.display().to_string())
                )
            }
        }
        Err(error) => Err(error).context("The new vault folder couldn’t be created"),
    }
}

pub(crate) fn picker_path(
    result: Result<Option<Vec<PathBuf>>>,
    folder: bool,
) -> Result<Option<PathBuf>> {
    let Some(paths) = result? else {
        return Ok(None);
    };
    if paths.len() != 1 {
        bail!("Select exactly one file or folder");
    }
    let path = paths.into_iter().next().unwrap();
    let metadata =
        std::fs::metadata(&path).context("The selected path is missing or inaccessible")?;
    if (folder && !metadata.is_dir()) || (!folder && !metadata.is_file()) {
        bail!(
            "Select {}",
            if folder {
                "a directory"
            } else {
                "a Markdown, CSV, TSV, text or log file"
            }
        );
    }
    Ok(Some(path))
}

pub(crate) fn dispatch_urls(urls: Vec<String>, cx: &mut App) {
    for url in urls {
        if has_scheme(&url, "okilum:") {
            open_deep_link(&url, cx);
            continue;
        }
        if let Some(url) = url.strip_prefix(VAULT_URL_PREFIX) {
            match file_url_path(url) {
                Ok(path) => dispatch_vault(&path, cx),
                Err(error) => show_error(error, cx),
            }
            continue;
        }
        if let Some(url) = url.strip_prefix(SINGLE_FILE_URL_PREFIX) {
            match file_url_path(url) {
                Ok(path) => dispatch_single_file(&path, cx),
                Err(error) => show_error(error, cx),
            }
            continue;
        }
        match file_url_path(&url) {
            Ok(path) => dispatch_path(&path, cx),
            Err(error) => show_error(error, cx),
        }
    }
}

/// Vault roots this machine knows: open windows first, then reading history.
pub(crate) fn open_vault_roots_except(except: Option<EntityId>, cx: &App) -> Vec<PathBuf> {
    cx.try_global::<Readers>()
        .map(|readers| {
            readers
                .0
                .iter()
                .rev()
                .filter(|(reader, _)| {
                    except != Some(reader.entity_id())
                        && reader.upgrade().is_some_and(|r| {
                            let reader = r.read(cx);
                            !reader.single_file && cx.windows().contains(&reader.reader_window)
                        })
                })
                .map(|(_, root)| root.clone())
                .collect()
        })
        .unwrap_or_default()
}

/// Focus an already-open full-vault window for `root` (preferring one already
/// showing `note`, then the most recently focused) or open a new vault window,
/// without replacing the caller's window.
pub(crate) fn open_vault_note_reusing_window(
    root: PathBuf,
    note: Option<String>,
    session_directory: Option<PathBuf>,
    cx: &mut App,
) {
    super::reader_startup::supersede(cx);
    let opts = super::Opts {
        vault: Some(root),
        note,
        session_directory,
        ..Default::default()
    };
    if focus_existing(&opts, cx) {
        return;
    }
    if let Err(error) = create_window(opts, None, None, cx) {
        show_error(error, cx);
    }
}

/// A single-file view's folder is not a vault (#1439): a link to its file
/// opens the file on its own again, never the folder as a vault.
fn known_roots(cx: &App) -> Vec<PathBuf> {
    known_roots_from(super::reader_history::state_directory().ok().as_deref(), cx)
}

/// [`known_roots`] with the reading history in `directory`.
fn known_roots_from(directory: Option<&Path>, cx: &App) -> Vec<PathBuf> {
    let mut roots = reusable_roots(cx);
    if let Some(directory) = directory {
        if let Ok(history) = super::reader_history::ReadingHistory::known_vault_roots(directory) {
            for root in history {
                if !roots.contains(&root) {
                    roots.push(root);
                }
            }
        }
    }
    roots
        .into_iter()
        .map(|root| root.canonicalize().unwrap_or(root))
        .collect()
}

/// Open an external `okilum:` link (#1049). Links only navigate: they open a
/// vault the user already opened and a note in it, never create anything.
pub(crate) fn open_deep_link(link: &str, cx: &mut App) {
    let known = known_roots(cx);
    open_deep_link_among(link, &known, cx);
}

/// `open_deep_link` against an explicit list of known vault roots.
fn open_deep_link_among(link: &str, known: &[PathBuf], cx: &mut App) {
    use okilum_core::deep_link::{parse, resolve, Resolution};
    super::reader_startup::supersede(cx);
    // `okilum://control-plane` opens a topic in the Пульт (#3578).
    if let Some(topic) = okilum_core::control_plane::view::parse_topic_link(link) {
        match topic {
            Ok(topic) => open_control_plane_topic(topic, cx),
            Err(message) => show_error(anyhow::anyhow!(message), cx),
        }
        return;
    }
    // `okilum://logs` claims its route, malformed or not (#1441).
    if let Some(remote) = okilum_core::remote_log::link::IncomingLink::parse(link) {
        match remote {
            Ok(remote) => open_remote_logs(remote, known, cx),
            Err(error) => show_error(error, cx),
        }
        return;
    }
    let link = match parse(link) {
        Ok(link) => link,
        Err(refused) => return show_error(anyhow::anyhow!(refused.message()), cx),
    };
    match resolve(&link, known, &|path| path.is_file()) {
        Resolution::Open {
            root,
            rel,
            position,
        } => {
            // #1269: the position as it arrived, before any window takes it.
            if let Some(trace) = super::reader_diagnostics::trace(cx) {
                trace.event(
                    "link_open",
                    serde_json::json!({
                        "line": position.line,
                        "column": position.column,
                        "fragment": position.heading.is_some() || position.block.is_some(),
                        "on_screen": reusable_roots(cx).contains(&root),
                        "trusted": super::reader_ui_state::link_trusted(&root, cx),
                    }),
                );
            }
            let opts = super::Opts {
                vault: Some(root.clone()),
                note: Some(rel),
                landing: Some(position),
                reusable_roots: reusable_roots(cx),
                ..Default::default()
            };
            // A vault already on screen, or one the user let links open
            // before, opens at once; the first link to any other asks.
            let open_now = opts.reusable_roots.contains(&root)
                || super::reader_ui_state::link_trusted(&root, cx);
            if open_now {
                if let Err(error) = open_window(opts, cx) {
                    show_error(error, cx);
                }
            } else {
                confirm_link_vault(root, opts, cx);
            }
        }
        // Outside every known vault (#1414, #1439): the file on its own, as
        // a single-file view. Its folder is asked about once, like a vault,
        // and never becomes one.
        Resolution::SingleFile { file, position } => {
            let (Some(root), Some(note)) = (
                file.parent().map(Path::to_path_buf),
                file.file_name()
                    .and_then(|name| name.to_str())
                    .map(str::to_owned),
            ) else {
                return show_error(anyhow::anyhow!("This file couldn\u{2019}t be opened."), cx);
            };
            let opts = super::Opts {
                vault: Some(root.clone()),
                note: Some(note),
                single_file: true,
                landing: Some(position),
                ..Default::default()
            };
            if super::reader_ui_state::link_trusted(&root, cx) {
                if let Err(error) = open_window(opts, cx) {
                    show_error(error, cx);
                }
            } else {
                confirm_link_vault(root, opts, cx);
            }
        }
        // Several vaults share the name: the user picks, never a guess.
        Resolution::Choose {
            vault,
            roots,
            position,
        } => choose_link_vault(vault, roots, position, cx),
        Resolution::Unavailable(message) => show_error(anyhow::anyhow!(message), cx),
    }
}

/// Open a Kibana log link in its source's window in the vault it names.
/// Same consent rule as notes: a vault on screen or already trusted for
/// links opens at once; any other asks first.
/// The topic opens in the most recently registered vault window (topic links
/// carry no vault): its Пульт selects the topic's project.
fn open_control_plane_topic(topic: String, cx: &mut App) {
    let reader = readers(cx).into_iter().rev().find(|reader| {
        let reader = reader.read(cx);
        !reader.single_file && cx.windows().contains(&reader.reader_window)
    });
    let Some(reader) = reader else {
        return show_error(
            anyhow::anyhow!("Open your vault in Okilum first; the topic link opens in its Пульт."),
            cx,
        );
    };
    let handle = reader.read(cx).reader_window;
    let _ = handle.update(cx, |_, window, cx| {
        window.activate_window();
        reader.update(cx, |reader, cx| {
            reader.open_control_plane_topic(topic, window, cx);
        });
    });
}

fn open_remote_logs(
    link: okilum_core::remote_log::link::IncomingLink,
    known: &[PathBuf],
    cx: &mut App,
) {
    let resolved = super::reader_ui_state::state_directory(cx)
        .and_then(|state| link.resolve(known, &state, time::OffsetDateTime::now_utc()));
    let (root, link) = match resolved {
        Ok(resolved) => resolved,
        Err(error) => return show_error(error, cx),
    };
    if reusable_roots(cx).contains(&root) || super::reader_ui_state::link_trusted(&root, cx) {
        show_or_offer_remote_logs(root, link, cx);
    } else {
        let opts = super::Opts {
            vault: Some(root.clone()),
            remote_logs: Some(link),
            ..Default::default()
        };
        confirm_link_vault(root, opts, cx);
    }
}

/// Open an `okilum://logs` link when Logs is on, or show an inline "Logs is
/// off" offer (#3599) in an open Reader window (or a small prompt window if no
/// Reader window is open).
fn show_or_offer_remote_logs(
    root: PathBuf,
    link: okilum_core::remote_log::link::RemoteLink,
    cx: &mut App,
) {
    if super::reader_features::enabled(super::reader_features::Feature::Logs, cx) {
        super::reader_log::remote::show_link(root, link, crate::linux_sprint::app_id(), cx);
        return;
    }
    let open_readers = readers(cx);
    let target = open_readers
        .iter()
        .rev()
        .find(|reader| {
            let reader = reader.read(cx);
            !reader.single_file
                && reader.vault_root == root
                && cx.windows().contains(&reader.reader_window)
        })
        .or_else(|| {
            open_readers
                .iter()
                .rev()
                .find(|reader| cx.windows().contains(&reader.read(cx).reader_window))
        })
        .cloned();
    if let Some(reader) = target {
        let handle = reader.read(cx).reader_window;
        let _ = handle.update(cx, |_, window, cx| {
            window.activate_window();
            reader.update(cx, |reader, cx| {
                reader.offer_logs_link(root, link, cx);
            });
        });
        return;
    }
    offer_logs_link_window(root, link, cx);
}

/// A file or folder the user opened (picker, Finder/Explorer, drop, command
/// line). A folder that is not yet a vault opens as a folder view (#3098).
fn dispatch_path(path: &Path, cx: &mut App) {
    super::reader_startup::supersede(cx);
    let opts = super::Opts {
        open_path: Some(path.to_path_buf()),
        reusable_roots: reusable_roots(cx),
        ..Default::default()
    };
    if let Err(error) = open_window(opts, cx) {
        show_error(error, cx);
    }
}

/// An explicit request to open `root` as a vault: New Vault and the
/// «Open in Okilum as Vault» Finder Service (#2066). A plain folder open goes
/// through [`dispatch_path`] and becomes a folder view instead (#3098).
pub(crate) fn dispatch_vault(root: &Path, cx: &mut App) {
    super::reader_startup::supersede(cx);
    let opts = super::Opts {
        vault: Some(root.to_path_buf()),
        reusable_roots: reusable_roots(cx),
        ..Default::default()
    };
    if let Err(error) = open_window(opts, cx) {
        show_error(error, cx);
    }
}

/// An explicit request to open `path` as a standalone single file without
/// indexing or focusing an enclosing open vault (#3264).
pub(crate) fn dispatch_single_file(path: &Path, cx: &mut App) {
    super::reader_startup::supersede(cx);
    let opts = super::Opts {
        open_path: Some(path.to_path_buf()),
        single_file: true,
        prefer_quick_viewer: true,
        ..Default::default()
    };
    if let Err(error) = open_window(opts, cx) {
        show_error(error, cx);
    }
}

/// Open an outside-vault file in a strictly read-only single-file view (#3491).
/// Consent is still required per folder; the window cannot edit, save, mutate
/// files, or convert the folder into a vault.
pub(crate) fn open_outside_file_read_only(path: &Path, cx: &mut App) {
    super::reader_startup::supersede(cx);
    if !path.is_file() {
        return show_error(anyhow::anyhow!("This file couldn\u{2019}t be opened."), cx);
    }
    let (Some(root), Some(note)) = (
        path.parent().map(Path::to_path_buf),
        path.file_name()
            .and_then(|name| name.to_str())
            .map(str::to_owned),
    ) else {
        return show_error(anyhow::anyhow!("This file couldn\u{2019}t be opened."), cx);
    };
    let opts = super::Opts {
        vault: Some(root.clone()),
        note: Some(note),
        single_file: true,
        read_only: true,
        prefer_quick_viewer: true,
        ..Default::default()
    };
    if super::reader_ui_state::link_trusted(&root, cx) {
        if let Err(error) = open_window(opts, cx) {
            show_error(error, cx);
        }
    } else {
        confirm_link_vault(root, opts, cx);
    }
}

/// Prefix the Finder Service puts on its folder URL so the shared open queue
/// can tell «Open in Okilum as Vault» from an ordinary folder open (#3098).
/// No OS route delivers this scheme; at most it opens a folder as a vault,
/// which the user can always do.
pub(crate) const VAULT_URL_PREFIX: &str = "okilum-open-as-vault+";

/// Prefix the Finder Service puts on its file URL so the shared open queue
/// can tell «Open in Okilum as Single File» from an ordinary file open (#3264).
pub(crate) const SINGLE_FILE_URL_PREFIX: &str = "okilum-open-as-single-file+";

/// Vaults the user already has: open vault windows and full vaults in the
/// reading history (quick-viewer folders are not vaults). Opening one of these
/// folders opens the vault again instead of a folder view (#3098).
fn is_known_vault(folder: &Path, open_vaults: &[PathBuf], state: Option<&Path>) -> bool {
    let same =
        |root: &PathBuf| root == folder || root.canonicalize().ok().as_deref() == Some(folder);
    open_vaults.iter().any(same)
        || state
            .and_then(|state| super::reader_history::ReadingHistory::known_vault_roots(state).ok())
            .is_some_and(|roots| roots.iter().any(same))
}

#[derive(Default)]
struct OpeningDrafts(Vec<PathBuf>);
impl Global for OpeningDrafts {}

pub(super) fn opening_draft_paths(cx: &App) -> impl Iterator<Item = PathBuf> + '_ {
    cx.try_global::<OpeningDrafts>()
        .into_iter()
        .flat_map(|opening| opening.0.iter().cloned())
}

/// Resolve aliases away from the UI thread, then choose or reserve the window
/// in one UI transaction. A window is registered before preparation starts so
/// simultaneous OS deliveries cannot create duplicate vault readers.
pub(crate) fn open_window(opts: super::Opts, cx: &mut App) -> Result<()> {
    let source = opening_source(cx);
    let draft_path = opts.open_path.clone().or_else(|| {
        opts.vault.as_ref().map(|root| {
            opts.note
                .as_ref()
                .map_or_else(|| root.clone(), |note| root.join(note))
        })
    });
    if let Some(path) = &draft_path {
        cx.default_global::<OpeningDrafts>().0.push(path.clone());
    }
    let resolving = resolve(opts, cx);
    cx.spawn(async move |cx| {
        let resolved = resolving.await;
        cx.update(|cx| {
            if let Some(path) = draft_path {
                let opening = &mut cx.global_mut::<OpeningDrafts>().0;
                if let Some(index) = opening.iter().position(|entry| *entry == path) {
                    opening.swap_remove(index);
                }
            }
            finish_open_from(resolved, source, cx);
        });
    })
    .detach();
    Ok(())
}

/// Pure filesystem resolution shared by [`resolve`] and startup preloading.
pub(crate) fn resolve_sync(mut opts: super::Opts, state: Option<PathBuf>) -> Result<super::Opts> {
    let path = opts
        .open_path
        .clone()
        .or_else(|| {
            opts.vault.as_ref().map(|root| {
                opts.note
                    .as_ref()
                    .map_or_else(|| root.clone(), |note| root.join(note))
            })
        })
        .context("No file or vault was requested")?;
    let plain_open = opts.open_path.is_some() && opts.vault.is_none();
    let link_vault = enclosing_link_vault(&path, &opts.reusable_roots);
    let root = opts.vault.as_deref().or(link_vault.as_deref());
    let path = if opts.open_path.is_some() && !opts.existing_path_only {
        let (path, created) = resolve_explicit_path(&path, root)?;
        opts.created_note |= created;
        path
    } else {
        resolve_requested_path(&path, root).context("This file or folder couldn’t be opened.")?
    };
    let explicit_single_file = opts.single_file;
    if explicit_single_file && opts.open_path.is_some() && path.is_dir() {
        bail!("--single-file requires a file, not a folder");
    }
    // #3098: a folder opened like a file is a folder view, with
    // «Open folder as vault» to convert it, unless it already is a vault.
    // A folder view restored after a restart arrives as a single-file
    // request whose path is the folder itself.
    let folder_view = path.is_dir()
        && (opts.single_file
            || (plain_open && {
                #[cfg(not(test))]
                let state = state.or_else(|| super::reader_history::state_directory().ok());
                !is_known_vault(&path, &opts.reusable_roots, state.as_deref())
            }));
    let marked_quick_viewer = plain_open
        && path.is_file()
        && path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
        && okilum_core::vault_descriptor::find_enclosing_marked_vault(&path, &[]).is_some();
    let intent = OpenIntent::validate_cached(
        &path,
        if folder_view { None } else { root },
        if explicit_single_file || marked_quick_viewer {
            None
        } else {
            opts.reusable_roots
                .iter()
                .find(|root| path.starts_with(root))
                .map(PathBuf::as_path)
        },
    )?;
    opts.vault = Some(intent.root.clone());
    opts.single_file |= intent.single_file || folder_view;
    opts.prefer_quick_viewer |= marked_quick_viewer || explicit_single_file;
    if folder_view {
        opts.note = None;
    } else if intent.note.is_some() {
        opts.note = intent.note;
    }
    opts.open_path = None;
    Ok(opts)
}

/// Validate the saved front window off the UI thread after it is already visible.
pub(crate) fn resolve_saved_startup_target(
    mut opts: super::Opts,
    cx: &mut App,
) -> gpui::Task<Result<super::Opts>> {
    if opts.reusable_roots.is_empty() {
        opts.reusable_roots = reusable_roots(cx);
    }
    let state = opts.session_directory.clone();
    #[cfg(test)]
    let state = state.or_else(|| {
        cx.try_global::<super::reader_history::TestSessionDirectory>()
            .map(|directory| directory.0.clone())
    });
    let diagnostics = opts.diagnostics.clone();
    cx.background_executor().spawn(async move {
        let _phase = diagnostics
            .as_ref()
            .map(|trace| trace.phase("startup_saved_front_validation"));
        okilum_shell_kit::reader_startup_saved_target::validation_delay();
        resolve_sync(opts, state)
    })
}

/// Validate a request off the UI thread; `finish_open` then shows it.
pub(crate) fn resolve(mut opts: super::Opts, cx: &mut App) -> gpui::Task<Result<super::Opts>> {
    if opts.reusable_roots.is_empty() {
        opts.reusable_roots = reusable_roots(cx);
    }
    // Where known vaults are listed, as the Reader itself resolves it.
    let state = opts.session_directory.clone();
    #[cfg(test)]
    let state = state.or_else(|| {
        cx.try_global::<super::reader_history::TestSessionDirectory>()
            .map(|directory| directory.0.clone())
    });
    cx.background_executor()
        .spawn(async move { resolve_sync(opts, state) })
}

pub(crate) fn finish_open(resolved: Result<super::Opts>, cx: &mut App) {
    // Startup restoration is not a request to replace an existing window.
    finish_open_from(resolved, None, cx);
}

/// Explicit Settings → Vaults action: bypass the destination preference, just
/// like New Window. An already-open vault duplicates its shared session.
pub(crate) fn open_vault_in_new_window(root: PathBuf, directory: PathBuf, cx: &mut App) {
    super::reader_startup::supersede(cx);
    let resolving = resolve(
        super::Opts {
            vault: Some(root),
            session_directory: Some(directory.clone()),
            #[cfg(test)]
            cache_base_override: Some(directory.join("cache")),
            ..Default::default()
        },
        cx,
    );
    cx.spawn(async move |cx| {
        let resolved = resolving.await;
        cx.update(|cx| match resolved {
            Ok(opts) => {
                if let Some(source) = opts.vault.as_deref().and_then(|root| reader_of(root, cx)) {
                    duplicate_window(source, None, cx).detach();
                } else if let Err(error) = create_window(opts, None, None, cx) {
                    show_error(error, cx);
                }
            }
            Err(error) => show_error(error, cx),
        });
    })
    .detach();
}

#[derive(Default)]
struct LastReader(Option<WeakEntity<super::Reader>>);
impl Global for LastReader {}

pub(crate) fn focused(reader: WeakEntity<super::Reader>, cx: &mut App) {
    cx.default_global::<LastReader>().0 = Some(reader);
}

pub(crate) fn opening_source(cx: &App) -> Option<WeakEntity<super::Reader>> {
    let readers = readers(cx);
    readers
        .iter()
        .rev()
        .find(|r| Some(r.read(cx).reader_window) == cx.active_window())
        .map(Entity::downgrade)
        .or_else(|| {
            cx.try_global::<LastReader>()
                .and_then(|last| last.0.clone())
        })
}

fn finish_open_from(
    resolved: Result<super::Opts>,
    source: Option<WeakEntity<super::Reader>>,
    cx: &mut App,
) {
    let opts = match resolved {
        Ok(opts) => opts,
        Err(error) => return show_error(error, cx),
    };
    if focus_existing(&opts, cx) {
        return;
    }
    let source = source.filter(|weak| {
        weak.upgrade().is_some_and(|reader| {
            let state = reader.read(cx);
            !state.read_only
                && !opts.single_file
                && opts.vault.as_ref() != Some(&state.vault_root)
                && cx.windows().contains(&state.reader_window)
        })
    });
    if let Some(source) = source {
        match super::reader_ui_state::vault_open(cx) {
            "current" => return replace_vault(source, opts, cx),
            "ask" => return ask_vault_destination(source, opts, cx),
            _ => {}
        }
    }
    if let Err(error) = create_window(opts, None, None, cx) {
        show_error(error, cx);
    }
}

fn replace_vault(source: WeakEntity<super::Reader>, opts: super::Opts, cx: &mut App) {
    let Some(reader) = source.upgrade() else {
        return;
    };
    let outgoing = reader.read(cx);
    let handle = outgoing.reader_window;
    let root = outgoing.vault_root.clone();
    let flush_task = handle
        .update(cx, |_, _, cx| {
            reader.update(cx, |reader, cx| {
                // Match the close guard, including conflicts and failed durable saves.
                if !reader.save_source(cx) {
                    return None;
                }
                reader.record_ui_state(reader.ui_state.was_active(), cx);
                Some(super::reader_ui_state::flush_async(cx))
            })
        })
        .ok()
        .flatten();
    let Some(mut flush_task) = flush_task else {
        return;
    };
    const MAX_FLUSHES: usize = 4;
    cx.spawn(async move |cx| {
        for attempt in 1..=MAX_FLUSHES {
            let result = flush_task
                .await
                .context("Could not save UI state before switching vaults");
            let next = cx.update(|cx| {
                let next = result.and_then(|()| {
                    let Some(reader) = source.upgrade() else {
                        return Ok(None);
                    };
                    handle
                        .update(cx, |_, window, cx| {
                            reader.update(cx, |reader, cx| {
                                if reader.vault_root != root || !reader.save_source(cx) {
                                    return Ok(None);
                                }
                                // Capture scroll changes even if the next-frame recorder hasn't run.
                                reader.record_ui_state(reader.ui_state.was_active(), cx);
                                if !super::reader_ui_state::flush_is_current(cx) {
                                    anyhow::ensure!(
                                        attempt < MAX_FLUSHES,
                                        "UI state kept changing while switching vaults. Try again."
                                    );
                                    return Ok(Some(super::reader_ui_state::flush_async(cx)));
                                }
                                // No input can run between checking durability and starting the switch.
                                reader.start_loading(opts.clone(), window, cx);
                                window.activate_window();
                                Ok(None)
                            })
                        })
                        .unwrap_or(Ok(None))
                });
                match next {
                    Ok(next) => next,
                    Err(error) => {
                        show_error(error, cx);
                        None
                    }
                }
            });
            let Some(next) = next else {
                break;
            };
            flush_task = next;
        }
    })
    .detach();
}

struct VaultDestination {
    source: WeakEntity<super::Reader>,
    opts: super::Opts,
    remember: bool,
    focus: FocusHandle,
}

/// The prompt's opening width: the checkbox and the three buttons on one
/// row with room to spare; its height follows its content (#3144).
const DESTINATION_WIDTH: Pixels = px(620.);
/// Narrower windows move the buttons under the checkbox; this keeps the
/// three buttons (one non-shrinking group) and the padding inside.
const DESTINATION_MIN_WIDTH: Pixels = px(440.);
/// A first guess at the content height; the first frame corrects it.
const DESTINATION_HEIGHT: Pixels = px(160.);
/// Matches the prompt's `p_4` padding below the button row.
const DESTINATION_PADDING: Pixels = px(16.);

/// gpui-kit's client-side frame border (`window_border::BORDER_SIZE`).
const FRAME_BORDER: Pixels = px(1.);

/// The viewport height that ends one padding below the last control inside
/// the visible frame. With client-side decorations (Linux CSD) the viewport
/// also holds gpui-kit's bottom shadow (`shadow`, from `window_paddings`)
/// and the frame's 1 px border, both absent on a tiled bottom edge; the
/// frame clips anything below them (#3144).
fn fitted_height(content_bottom: Pixels, shadow: Pixels, decorations: gpui::Decorations) -> Pixels {
    let frame = match decorations {
        gpui::Decorations::Client { tiling } if !tiling.bottom => shadow + FRAME_BORDER,
        _ => px(0.),
    };
    (content_bottom + DESTINATION_PADDING + frame).ceil()
}

/// Buttons of the vault-destination prompt, left to right.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Destination {
    Current,
    New,
    Cancel,
}

/// Windows puts Cancel after the commit buttons; macOS and GNOME put it
/// before them (#3144).
fn destination_order(cancel_last: bool) -> [Destination; 3] {
    use Destination::*;
    if cancel_last {
        [Current, New, Cancel]
    } else {
        [Cancel, Current, New]
    }
}

fn ask_vault_destination(source: WeakEntity<super::Reader>, opts: super::Opts, cx: &mut App) {
    let result = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(super::window_state::default_bounds(
                size(DESTINATION_WIDTH, DESTINATION_HEIGHT),
                cx,
            ))),
            // Not the Reader's 600×400 minimum: the prompt is as tall as its
            // controls (#3144).
            window_min_size: Some(size(DESTINATION_MIN_WIDTH, px(120.))),
            is_minimizable: false,
            ..window_options(cx)
        },
        |window, cx| {
            window.set_window_title("Okilum — Open another vault");
            let view = cx.new(|cx| VaultDestination::new(source, opts, cx));
            view.read(cx).focus.clone().focus(window, cx);
            cx.new(|cx| Root::new(view, window, cx))
        },
    );
    if let Err(error) = result {
        show_error(error, cx);
    }
}

impl VaultDestination {
    fn new(source: WeakEntity<super::Reader>, opts: super::Opts, cx: &mut Context<Self>) -> Self {
        Self {
            source,
            opts,
            remember: false,
            focus: cx.focus_handle(),
        }
    }

    fn source_is_open(&self, cx: &App) -> bool {
        self.source
            .upgrade()
            .is_some_and(|reader| cx.windows().contains(&reader.read(cx).reader_window))
    }

    fn answer(&self, current: bool, window: &mut Window, cx: &mut App) {
        // A pending choice must survive its originating window. Keep the
        // destination explicit instead of silently choosing another window.
        if current && !self.source_is_open(cx) {
            cx.refresh_windows();
            return;
        }
        if self.remember {
            super::reader_ui_state::set_vault_open(if current { "current" } else { "new" }, cx);
        }
        if current {
            replace_vault(self.source.clone(), self.opts.clone(), cx);
        } else if let Err(error) = create_window(self.opts.clone(), None, None, cx) {
            show_error(error, cx);
        }
        window.remove_window();
    }
}
impl Render for VaultDestination {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let source_is_open = self.source_is_open(cx);
        let buttons = destination_order(cfg!(windows)).map(|choice| match choice {
            Destination::Cancel => Button::new("vault-destination-cancel")
                .debug_selector(|| "vault-destination-cancel".into())
                .label("Cancel")
                .on_click(|_, window, _| window.remove_window()),
            Destination::Current => Button::new("vault-destination-current")
                .debug_selector(|| "vault-destination-current".into())
                .label("In this window")
                .disabled(!source_is_open)
                .on_click(cx.listener(|this, _, window, cx| this.answer(true, window, cx))),
            Destination::New => Button::new("vault-destination-new")
                .debug_selector(|| "vault-destination-new".into())
                .label("In a new window")
                .on_click(cx.listener(|this, _, window, cx| this.answer(false, window, cx))),
        });
        v_flex()
            .p(DESTINATION_PADDING)
            .gap_3()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|_, event: &KeyDownEvent, window, _| {
                if event.keystroke.key == "escape" {
                    window.remove_window();
                }
            }))
            // The window is as tall as its controls (#3144): a closed source
            // window adds a line, a long vault name may wrap.
            .on_children_prepainted(move |children, window, _| {
                let Some(bottom) = children.iter().map(|child| child.bottom()).max() else {
                    return;
                };
                let height = fitted_height(
                    bottom,
                    gpui_component::window_paddings(window).bottom,
                    window.window_decorations(),
                );
                let viewport = window.viewport_size();
                if window.is_maximized()
                    || window.is_fullscreen()
                    || (height - viewport.height).abs() < px(1.)
                {
                    return;
                }
                // Asynchronous on Windows; the next frame sees the new size.
                window.resize(size(viewport.width, height));
            })
            .child(TitleBar::new().child("Open another vault"))
            .when(!source_is_open, |view| {
                view.child(
                    "The original window was closed. Open this vault in a new window, or cancel.",
                )
            })
            .child(
                div()
                    .debug_selector(|| "vault-destination-question".into())
                    .child(format!(
                        "Where should {} open?",
                        self.opts
                            .vault
                            .as_deref()
                            .map(|root| super::vault_name::shown(root, cx))
                            .unwrap_or_default()
                    )),
            )
            .child(
                // The checkbox shares the button row, on the left as in
                // Windows' «Don't ask again» prompts (#3144). A narrow window
                // wraps the buttons, still right-aligned, under it.
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .debug_selector(|| "vault-destination-remember".into())
                            .child(
                                gpui_component::checkbox::Checkbox::new(
                                    "remember-vault-destination",
                                )
                                .label("Remember my choice")
                                .checked(self.remember)
                                .on_click(cx.listener(
                                    |this, value: &bool, _, cx| {
                                        this.remember = *value;
                                        cx.notify();
                                    },
                                )),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_grow(1.)
                            .justify_end()
                            .gap_2()
                            .children(buttons),
                    ),
            )
    }
}

fn focus_existing(opts: &super::Opts, cx: &mut App) -> bool {
    if opts.single_file && opts.prefer_quick_viewer {
        return false;
    }
    let active_window = cx.active_window();
    let last_reader = cx
        .try_global::<LastReader>()
        .and_then(|last| last.0.as_ref().map(|weak| weak.entity_id()));
    let existing = cx.try_global::<Readers>().and_then(|readers| {
        let mut best: Option<(u8, Entity<super::Reader>, AnyWindowHandle, Option<String>)> = None;
        for (weak, root) in readers.0.iter().rev() {
            let Some(reader) = weak.upgrade() else {
                continue;
            };
            let state = reader.read(cx);
            if state.single_file || !cx.windows().contains(&state.reader_window) {
                continue;
            }
            let note = if opts.single_file {
                let Some(path) = opts
                    .vault
                    .as_ref()
                    .and_then(|v| opts.note.as_ref().map(|n| v.join(n)))
                else {
                    continue;
                };
                let Ok(relative) = path.strip_prefix(root) else {
                    continue;
                };
                Some(okilum_core::vault::note_path(relative))
            } else {
                if opts.vault.as_ref() != Some(root) {
                    continue;
                }
                opts.note.clone()
            };
            // Prefer a window already showing the target note, then the most
            // recently focused window, then registration order.
            let rank = if note
                .as_deref()
                .is_some_and(|target| state.selected_file() == target)
            {
                3
            } else if Some(state.reader_window) == active_window {
                2
            } else if last_reader == Some(reader.entity_id()) {
                1
            } else {
                0
            };
            if best
                .as_ref()
                .is_none_or(|(best_rank, ..)| rank > *best_rank)
            {
                best = Some((rank, reader.clone(), state.reader_window, note));
            }
        }
        best.map(|(_, reader, handle, note)| (reader, handle, note))
    });
    let Some((reader, handle, note)) = existing else {
        return false;
    };
    if handle
        .update(cx, |_, window, cx| {
            reader.update(cx, |reader, cx| {
                // External delivery wins immediately, including a same-note link
                // or a request queued while the restored document is loading.
                reader.cancel_workspace_restore();
                if !reader.document_ready()
                    && reader.loading.as_ref().is_some_and(|load| !load.active)
                {
                    reader.start_loading(opts.clone(), window, cx);
                } else if let Some(note) = &note {
                    if reader.document_ready() {
                        match &opts.landing {
                            Some(position) => reader.open_link(note, position.clone(), window, cx),
                            None if opts.created_note => reader.open_created_note(note, window, cx),
                            None => reader.open_note(note, None, window, cx),
                        }
                    } else {
                        reader.pane.queued_open_note = Some(note.clone());
                        reader.pane.queued_landing = opts.landing.clone();
                        reader.queued_edit_note = opts.created_note.then(|| note.clone());
                    }
                }
            });
            window.activate_window();
        })
        .is_err()
    {
        return false;
    }
    super::reader_startup::supersede(cx);
    cx.activate(true);
    true
}

pub(crate) fn create_window(
    opts: super::Opts,
    shared: Option<super::reader_session::Shared>,
    duplicate_options: Option<WindowOptions>,
    cx: &mut App,
) -> Result<()> {
    open_reader_window(opts, shared, duplicate_options, None, cx).map(drop)
}

/// `create_window`, returning the new window. With `behind`, the window is a
/// restored one opened after the front window: it is shown behind that
/// window and does not take the keyboard from it.
pub(crate) fn open_reader_window(
    opts: super::Opts,
    shared: Option<super::reader_session::Shared>,
    duplicate_options: Option<WindowOptions>,
    behind: Option<AnyWindowHandle>,
    cx: &mut App,
) -> Result<AnyWindowHandle> {
    let _phase = super::reader_diagnostics::phase(cx, "native_window_open");
    let _key_phase = super::reader_diagnostics::phase(cx, "window_key_and_geometry");
    let key = super::window_state::reader_key(&opts);
    super::reader_ui_state::guard_window_root(&key, cx);
    let (restored_options, frame_key) =
        super::window_state::prepare_slot(window_options(cx), &key, opts.frame_slot, cx);
    // A restored second window of a vault shares the session but keeps its
    // own saved frame; only New Window cascades from its source.
    let restoring = opts.frame_slot.is_some();
    let duplicate = duplicate_options.is_some() && !restoring;
    let mut options = match duplicate_options {
        Some(duplicate_options) if !restoring => duplicate_options,
        _ => restored_options,
    };
    // The window in front: the one with the keyboard now (the user may
    // have switched while a late window waited), else the restored front.
    let behind = behind
        .map(|front| cx.active_window().unwrap_or(front))
        .filter(|front| cx.windows().contains(front));
    if behind.is_some() {
        options.focus = false;
        // A duplicate's options are not `prepare`d: without this AppKit
        // would order it in front as it is created (`reveal_behind` shows it).
        #[cfg(target_os = "macos")]
        {
            options.show = false;
        }
        // Win32 maximizes with SW_MAXIMIZE, which activates the window: a
        // maximized window restored behind would take the front and the
        // keyboard. It fills its display's work area without being zoomed.
        #[cfg(windows)]
        if let Some(WindowBounds::Maximized(_)) = options.window_bounds {
            let display = cx
                .displays()
                .into_iter()
                .find(|display| Some(display.id()) == options.display_id)
                .or_else(|| cx.primary_display());
            if let Some(display) = display {
                options.window_bounds = Some(WindowBounds::Windowed(display.visible_bounds()));
            }
        }
    }
    drop(_key_phase);
    // `open_window` creates the platform window and its renderer, then runs the
    // closure, then draws once. Each step reports its own phase, so the first
    // launch's cost (#1008) is attributed to one of them.
    let platform = super::reader_diagnostics::phase(cx, "window_platform_create");
    let mut first_draw = None;
    let opened = cx.open_window(options, |window, cx| {
        drop(platform);
        let _build = super::reader_diagnostics::phase(cx, "window_view_build");
        super::sync_appearance(window, cx);
        window
            .observe_window_appearance(|window, cx| {
                super::sync_appearance(window, cx);
                window.refresh();
            })
            .detach();
        // A vault window is named by its vault before the first note opens.
        match opts.vault.as_deref().filter(|_| !opts.single_file) {
            Some(root) => window.set_window_title(&super::vault_name::window_title(
                None,
                Some(&super::vault_name::shown(root, cx)),
            )),
            None => window.set_window_title("Okilum — Opening document"),
        }
        if let Some(token) = opts.draft_activation_token.clone() {
            #[cfg(target_os = "linux")]
            window.on_next_frame(move |window, _| {
                if let Err(error) = crate::draft_shortcut::activate_wayland(window, token) {
                    diagnostic_error!("Could not activate draft window: {error:#}");
                }
            });
            #[cfg(not(target_os = "linux"))]
            let _ = token;
        }
        let selected = opts.note.clone().unwrap_or_default();
        let explicit_selection = opts.explicit_duplicate_selection;
        let root_path = opts.vault.clone();
        let full_vault = !opts.single_file;
        let reader = cx.new(|cx| super::Reader::new(opts, window, cx));
        if full_vault {
            if let Some(root) = root_path {
                register(reader.downgrade(), root, cx);
            }
        }
        if let Some(session) = shared {
            reader.update(cx, |reader, cx| {
                reader.attach_session(session, selected, explicit_selection, window, cx)
            });
        }
        // The draw below is the window's first frame: let it show the note.
        reader.update(cx, |reader, cx| reader.stage_first_before_draw(window, cx));
        let weak = reader.downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            request_reader_close(&weak, "native platform request", window, cx)
        });
        let root = cx.new(|cx| Root::new(reader, window, cx));
        super::window_state::track_with_restore(&root, frame_key, !duplicate, window, cx);
        first_draw = super::reader_diagnostics::phase(cx, "window_first_draw");
        root
    });
    drop(first_draw);
    let handle: AnyWindowHandle = opened?.into();
    super::reader_startup::supersede(cx);
    match behind {
        Some(front) => super::window_state::reveal_behind(handle, front, cx),
        None => {
            super::window_state::reveal(handle, cx);
            cx.activate(true);
        }
    }
    Ok(handle)
}

fn new_window(cx: &mut App) {
    let active = cx.active_window();
    let open = cx.windows();
    // The front vault window. With a single-file window in front, New Window
    // opens another window of the vault that holds its file, else of the
    // most recent vault window, instead of doing nothing.
    let readers = readers(cx);
    // Single-file Readers are not registered; read the front one's folder
    // from its window.
    let front_folder = active
        .and_then(|window| window.downcast::<Root>())
        .and_then(|root| root.read(cx).ok())
        .and_then(|root| root.view().clone().downcast::<super::Reader>().ok())
        .map(|reader| reader.read(cx))
        .filter(|reader| reader.single_file)
        .map(|reader| reader.vault_root.clone());
    let mut front = None;
    let mut holding = None;
    let mut recent = None;
    for entity in readers.iter().rev() {
        let reader = entity.read(cx);
        if reader.single_file || !open.contains(&reader.reader_window) {
            continue;
        }
        if Some(reader.reader_window) == active {
            front = Some(entity.downgrade());
            break;
        }
        if front_folder
            .as_ref()
            .is_some_and(|folder| folder.starts_with(&reader.vault_root))
        {
            holding.get_or_insert_with(|| entity.downgrade());
        }
        recent.get_or_insert_with(|| entity.downgrade());
    }
    let Some(source) = front.or(holding).or(recent) else {
        return;
    };
    duplicate_window(source, None, cx).detach();
}

/// An open, full-vault Reader of this vault, if a window shows one.
pub(crate) fn reader_of(root: &Path, cx: &App) -> Option<WeakEntity<super::Reader>> {
    cx.try_global::<Readers>()?.0.iter().find_map(|(weak, _)| {
        let reader = weak.upgrade()?;
        let state = reader.read(cx);
        (state.vault_root == root
            && !state.single_file
            && cx.windows().contains(&state.reader_window))
        .then(|| weak.clone())
    })
}

/// Another window of the vault `source` shows, sharing its session: New
/// Window, and a second window of one vault at restore (#1335). Waits for the
/// source to finish loading; resolves to whether the window opened. It shows
/// `note` when given (the note that window had before a restart, #1375),
/// otherwise the source's note.
pub(crate) fn duplicate_window(
    source: WeakEntity<super::Reader>,
    note: Option<String>,
    cx: &mut App,
) -> Task<bool> {
    duplicate_window_behind(source, note, None, None, cx)
}

pub(super) fn duplicate_selected_window(
    source: WeakEntity<super::Reader>,
    note: String,
    cx: &mut App,
) -> Task<bool> {
    let Some(root) = source
        .upgrade()
        .map(|reader| reader.read(cx).vault_root.clone())
    else {
        return Task::ready(false);
    };
    duplicate_window_with_selection(source, (Some(note), Some(root)), None, None, cx)
}

/// `duplicate_window` for a restored window opened behind `behind`
/// (`open_reader_window`). The source shares its session only once its vault
/// is prepared and its incremental baseline is built (`share_session`), which
/// on a large vault is seconds after its note is shown.
pub(crate) fn duplicate_window_behind(
    source: WeakEntity<super::Reader>,
    note: Option<String>,
    behind: Option<AnyWindowHandle>,
    frame_slot: Option<usize>,
    cx: &mut App,
) -> Task<bool> {
    duplicate_window_with_selection(source, (note, None), behind, frame_slot, cx)
}

fn duplicate_window_with_selection(
    source: WeakEntity<super::Reader>,
    (note, selected_root): (Option<String>, Option<PathBuf>),
    behind: Option<AnyWindowHandle>,
    frame_slot: Option<usize>,
    cx: &mut App,
) -> Task<bool> {
    cx.spawn(async move |cx| loop {
        let outcome = source.update(cx, |reader, cx| {
            if selected_root
                .as_ref()
                .is_some_and(|root| root != &reader.vault_root)
            {
                return None;
            }
            reader.record_ui_state(true, cx);
            let opts = super::Opts {
                vault: Some(reader.vault_root.clone()),
                note: Some(
                    note.clone()
                        .unwrap_or_else(|| reader.pane.current_rel.clone()),
                ),
                session_directory: reader.session_directory.clone(),
                use_html: reader.pane.use_html,
                defer_loading: true,
                explicit_duplicate_selection: selected_root.is_some(),
                frame_slot,
                ..Default::default()
            };
            let session = reader.share_session();
            let failed = session.is_none()
                && !reader.loading.as_ref().is_some_and(|load| load.active)
                && !reader.incremental_active
                && !reader.incremental_initializing
                && !reader.watcher_poll_active;
            Some((
                session.map(|session| (opts, session, reader.reader_window)),
                failed,
            ))
        });
        match outcome {
            Ok(Some((Some((opts, session, source_window)), _))) => {
                break cx.update(|cx| {
                    let options = source_window.update(cx, |_, window, cx| {
                        super::window_state::duplicate_options(window_options(cx), window, cx)
                    });
                    let Ok(options) = options else { return false };
                    match open_reader_window(opts, Some(session), Some(options), behind, cx) {
                        Ok(_) => true,
                        Err(error) => {
                            show_error(error, cx);
                            false
                        }
                    }
                });
            }
            Err(_) | Ok(None) => break false,
            Ok(Some((None, true))) => {
                cx.update(|cx| {
                    show_error(
                        anyhow::anyhow!(
                            "Open the vault successfully before creating another window."
                        ),
                        cx,
                    )
                });
                break false;
            }
            Ok(Some((None, false))) => {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(100))
                    .await
            }
        }
    })
}

pub(crate) fn window_options(cx: &App) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(super::window_state::default_bounds(
            size(px(1500.), px(1000.)),
            cx,
        ))),
        window_min_size: Some(size(px(600.), px(400.))),
        app_id: Some(crate::linux_sprint::app_id().into()),
        #[cfg(target_os = "linux")]
        window_background: WindowBackgroundAppearance::Opaque,
        titlebar: Some(super::reader_titlebar_options()),
        ..TitleBar::window_options()
    }
}

/// Vaults with a «open from a link?» window up, and the latest link for each:
/// repeated links reuse the one prompt instead of stacking (#1049).
#[derive(Default)]
struct LinkPrompts(std::collections::BTreeMap<PathBuf, (AnyWindowHandle, super::Opts)>);
impl Global for LinkPrompts {}

/// The first external link to a vault asks before opening it (#1049,
/// docs/deep-links.md «Security»). Open remembers the vault for links.
fn confirm_link_vault(root: PathBuf, opts: super::Opts, cx: &mut App) {
    let open = cx
        .default_global::<LinkPrompts>()
        .0
        .get(&root)
        .map(|(handle, _)| *handle)
        .filter(|handle| cx.windows().contains(handle));
    if let Some(handle) = open {
        if let Some((_, latest)) = cx.global_mut::<LinkPrompts>().0.get_mut(&root) {
            *latest = opts;
        }
        let _ = handle.update(cx, |_, window, _| window.activate_window());
        return;
    }
    // A prompt closed with its window button left a stale entry.
    cx.global_mut::<LinkPrompts>().0.remove(&root);
    let name = super::vault_name::shown(&root, cx);
    let single_file = opts.single_file;
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(super::window_state::default_bounds(
            size(px(560.), px(240.)),
            cx,
        ))),
        window_min_size: Some(size(px(420.), px(200.))),
        ..window_options(cx)
    };
    let view_root = root.clone();
    let result = cx.open_window(options, |window, cx| {
        window.set_window_title("Okilum — Open link");
        let view = cx.new(|cx| LinkConfirm {
            root: view_root,
            name,
            single_file,
            focus: cx.focus_handle(),
        });
        // Focused from the start, so Enter and Esc answer it (#1271).
        view.read(cx).focus.clone().focus(window, cx);
        cx.new(|cx| Root::new(view, window, cx))
    });
    match result {
        Ok(handle) => {
            cx.global_mut::<LinkPrompts>()
                .0
                .insert(root, (handle.into(), opts));
        }
        Err(error) => show_error(error, cx),
    }
}

/// The user's answer: Open trusts the vault and opens the latest link.
fn answer_link_vault(root: &Path, open: bool, window: &mut Window, cx: &mut App) {
    let pending = cx.default_global::<LinkPrompts>().0.remove(root);
    let Some((_, opts)) = pending.filter(|_| open) else {
        window.remove_window();
        return;
    };
    open_from_prompt(root, opts, window, cx);
}

/// Open a vault the user just chose in a prompt window: choosing it is the
/// consent, so links may open it from now on.
fn open_from_prompt(root: &Path, mut opts: super::Opts, window: &mut Window, cx: &mut App) {
    super::reader_ui_state::trust_for_links(root, cx);
    if let Some(link) = opts.remote_logs.take() {
        // The Kibana window or Logs offer opens synchronously, so the prompt can go now.
        show_or_offer_remote_logs(root.to_owned(), link, cx);
        window.remove_window();
        return;
    }
    if let Err(error) = open_window(opts, cx) {
        window.remove_window();
        show_error(error, cx);
        return;
    }
    // The Reader window is created after a background step. Closing the
    // prompt first would leave no window, which ends the app on Linux, so
    // the prompt goes once the vault's window exists (or after 10 s).
    let prompt = window.window_handle();
    let root = root.to_owned();
    cx.spawn(async move |cx| {
        for _ in 0..200 {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(50))
                .await;
            // A single-file view counts too: it is not a reusable vault.
            if cx.update(|cx| readers(cx).iter().any(|r| r.read(cx).vault_root == root)) {
                break;
            }
        }
        let _ = prompt.update(cx, |_, window, _| window.remove_window());
    })
    .detach();
}

/// The chooser window for a link whose vault name several known vaults
/// share; a newer link replaces it, so there is one at a time.
#[derive(Default)]
struct LinkChooser(Option<AnyWindowHandle>);
impl Global for LinkChooser {}

fn choose_link_vault(
    vault: String,
    roots: Vec<(PathBuf, Option<String>)>,
    position: okilum_core::deep_link::Position,
    cx: &mut App,
) {
    if let Some(old) = cx.default_global::<LinkChooser>().0.take() {
        let _ = old.update(cx, |_, window, _| window.remove_window());
    }
    let choices = roots
        .into_iter()
        .map(|(root, rel)| {
            let opts = rel.map(|rel| super::Opts {
                vault: Some(root.clone()),
                note: Some(rel),
                landing: Some(position.clone()),
                ..Default::default()
            });
            (root, opts)
        })
        .collect::<Vec<_>>();
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(super::window_state::default_bounds(
            size(px(620.), px(160. + 44. * choices.len() as f32)),
            cx,
        ))),
        window_min_size: Some(size(px(420.), px(200.))),
        ..window_options(cx)
    };
    let result = cx.open_window(options, |window, cx| {
        window.set_window_title("Okilum — Open link");
        let view = cx.new(|_| LinkVaultChoice { vault, choices });
        cx.new(|cx| Root::new(view, window, cx))
    });
    match result {
        Ok(handle) => cx.global_mut::<LinkChooser>().0 = Some(handle.into()),
        Err(error) => show_error(error, cx),
    }
}

struct LinkVaultChoice {
    vault: String,
    /// Each known vault with this name; `None` when the note is not there.
    choices: Vec<(PathBuf, Option<super::Opts>)>,
}
impl Render for LinkVaultChoice {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let rows = self.choices.iter().enumerate().map(|(ix, (root, opts))| {
            let button = Button::new(("link-vault-choice", ix)).label("Open");
            let button = match opts.clone() {
                Some(opts) => {
                    let root = root.clone();
                    button.primary().on_click(move |_, window, cx| {
                        cx.default_global::<LinkChooser>().0 = None;
                        let mut opts = opts.clone();
                        opts.reusable_roots = reusable_roots(cx);
                        open_from_prompt(&root, opts, window, cx)
                    })
                }
                None => button.disabled(true),
            };
            h_flex()
                .gap_3()
                .justify_between()
                .child(
                    v_flex()
                        .min_w_0()
                        .when_some(super::vault_name::stored(root, cx), |row, name| {
                            row.child(div().font_weight(FontWeight::MEDIUM).child(name))
                        })
                        .child(okilum_core::vault::display_path(root))
                        .when(opts.is_none(), |row| {
                            row.child(
                                div()
                                    .text_sm()
                                    .text_color(muted)
                                    .child("The note is not in this vault."),
                            )
                        }),
                )
                .child(button)
        });
        v_flex()
            .p_4()
            .gap_3()
            .child(TitleBar::new().child("Open link"))
            .child(format!(
                "Several vaults are named \u{201c}{}\u{201d}. Choose the one this link is for.",
                self.vault
            ))
            .children(rows)
            .child(
                h_flex().justify_end().child(
                    Button::new("link-vault-choice-cancel")
                        .label("Cancel")
                        .on_click(|_, window, cx| {
                            cx.default_global::<LinkChooser>().0 = None;
                            window.remove_window()
                        }),
                ),
            )
    }
}

struct LinkConfirm {
    root: PathBuf,
    name: String,
    /// A file outside every vault (#1414): its folder is asked about, not a vault.
    single_file: bool,
    focus: FocusHandle,
}
impl Render for LinkConfirm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (open_root, cancel_root) = (self.root.clone(), self.root.clone());
        v_flex()
            .track_focus(&self.focus)
            // Enter is the primary button (Open), Esc is Cancel (#1271).
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let open = match event.keystroke.key.as_str() {
                    "enter" => true,
                    "escape" => false,
                    _ => return,
                };
                cx.stop_propagation();
                answer_link_vault(&this.root, open, window, cx);
            }))
            .p_4()
            .gap_3()
            .child(TitleBar::new().child("Open link"))
            .child(if self.single_file {
                format!(
                    "A link asks to open a file in folder \u{201c}{}\u{201d}.",
                    self.name
                )
            } else {
                format!("A link asks to open vault \u{201c}{}\u{201d}.", self.name)
            })
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    // Without Windows' `\\?\` prefix (#1270).
                    .child(okilum_core::vault::display_path(&self.root)),
            )
            .child(if self.single_file {
                "The file opens on its own; the folder does not become a vault. Okilum asks once per folder."
            } else {
                "Okilum asks once per vault."
            })
            .child(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(Button::new("link-vault-cancel").label("Cancel").on_click(
                        move |_, window, cx| answer_link_vault(&cancel_root, false, window, cx),
                    ))
                    .child(
                        Button::new("link-vault-open")
                            .primary()
                            .label("Open")
                            .on_click(move |_, window, cx| {
                                answer_link_vault(&open_root, true, window, cx)
                            }),
                    ),
            )
    }
}

/// Single fallback offer window for an `okilum://logs` link when Logs is off
/// and no Reader window is open (#3599).
#[derive(Default)]
struct LogsLinkOfferPrompt(
    Option<(
        AnyWindowHandle,
        PathBuf,
        okilum_core::remote_log::link::RemoteLink,
    )>,
);
impl Global for LogsLinkOfferPrompt {}

fn offer_logs_link_window(
    root: PathBuf,
    link: okilum_core::remote_log::link::RemoteLink,
    cx: &mut App,
) {
    let existing = cx
        .default_global::<LogsLinkOfferPrompt>()
        .0
        .as_ref()
        .map(|(handle, _, _)| *handle)
        .filter(|handle| cx.windows().contains(handle));
    if let Some(handle) = existing {
        cx.global_mut::<LogsLinkOfferPrompt>().0 = Some((handle, root, link));
        let _ = handle.update(cx, |_, window, _| window.activate_window());
        return;
    }
    cx.global_mut::<LogsLinkOfferPrompt>().0 = None;
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(super::window_state::default_bounds(
            size(px(520.), px(200.)),
            cx,
        ))),
        window_min_size: Some(size(px(400.), px(180.))),
        ..window_options(cx)
    };
    let result = cx.open_window(options, |window, cx| {
        window.set_window_title("Okilum \u{2014} Logs is off");
        let view = cx.new(|cx| LogsLinkOfferView {
            focus: cx.focus_handle(),
        });
        view.read(cx).focus.clone().focus(window, cx);
        cx.new(|cx| Root::new(view, window, cx))
    });
    match result {
        Ok(handle) => {
            cx.global_mut::<LogsLinkOfferPrompt>().0 = Some((handle.into(), root, link));
        }
        Err(error) => show_error(error, cx),
    }
}

fn answer_logs_link_offer(enable: bool, window: &mut Window, cx: &mut App) {
    if !enable {
        cx.default_global::<LogsLinkOfferPrompt>().0 = None;
        window.remove_window();
        return;
    }
    super::reader_features::set_enabled(super::reader_features::Feature::Logs, true, cx);
    if !super::reader_features::enabled(super::reader_features::Feature::Logs, cx) {
        super::reader_toast::error(
            "Could not enable Logs. Check Settings \u{2192} Features.",
            window,
            cx,
        );
        return;
    }
    let pending = cx.default_global::<LogsLinkOfferPrompt>().0.take();
    if let Some((_, root, link)) = pending {
        super::reader_log::remote::show_link(root, link, crate::linux_sprint::app_id(), cx);
    }
    window.remove_window();
}

struct LogsLinkOfferView {
    focus: FocusHandle,
}
impl Render for LogsLinkOfferView {
    fn render(&mut self, _: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .id("logs-link-offer-window")
            .debug_selector(|| "logs-link-offer-window".into())
            .track_focus(&self.focus)
            .on_key_down(|event: &KeyDownEvent, window, cx| {
                let enable = match event.keystroke.key.as_str() {
                    "enter" => true,
                    "escape" => false,
                    _ => return,
                };
                cx.stop_propagation();
                answer_logs_link_offer(enable, window, cx);
            })
            .p_4()
            .gap_3()
            .child(TitleBar::new().child("Logs is off"))
            .child("Logs is off. Turn on Logs to open this link.")
            .child(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(
                        Button::new("logs-link-offer-window-dismiss")
                            .debug_selector(|| "logs-link-offer-window-dismiss".into())
                            .ghost()
                            .label("Not now")
                            .on_click(|_, window, cx| answer_logs_link_offer(false, window, cx)),
                    )
                    .child(
                        Button::new("logs-link-offer-window-enable")
                            .debug_selector(|| "logs-link-offer-window-enable".into())
                            .primary()
                            .label("Turn on Logs")
                            .on_click(|_, window, cx| answer_logs_link_offer(true, window, cx)),
                    ),
            )
    }
}

struct OpenError(String);
impl Render for OpenError {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .p_4()
            .gap_3()
            .child(TitleBar::new().child("Cannot open document"))
            .child(self.0.clone())
            .child(controls(ControlsPresentation::Entry))
    }
}
/// The open-failure text: plain words for the common OS errors, otherwise
/// the outermost, human-written context. The full chain stays in stderr.
fn open_error_text(error: &anyhow::Error) -> String {
    if let Some(parent) = error.downcast_ref::<missing_note::MissingParent>() {
        return parent.to_string();
    }
    use std::io::ErrorKind;
    let io = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<std::io::Error>());
    match io.map(std::io::Error::kind) {
        Some(ErrorKind::PermissionDenied) => {
            "Okilum doesn’t have permission to open this file or folder. Check its \
             permissions, then try again."
                .into()
        }
        Some(ErrorKind::NotFound) => "This file or folder no longer exists. It may have \
                                      been moved, renamed or deleted."
            .into(),
        // `downcast_ref` looks through context, so inspect only the outermost layer.
        Some(_)
            if error
                .chain()
                .next()
                .is_some_and(|e| e.downcast_ref::<std::io::Error>().is_some()) =>
        {
            "This file or folder couldn’t be opened.".into()
        }
        _ => error.to_string(),
    }
}

pub(crate) fn show_error(error: anyhow::Error, cx: &mut App) {
    diagnostic_error!("Cannot open document: {error:#}");
    let message = open_error_text(&error);
    let (options, frame_key) = super::window_state::prepare(window_options(cx), "open-error", cx);
    let result = cx.open_window(options, |window, cx| {
        window.set_window_title("Okilum — Cannot open document");
        let view = cx.new(|_| OpenError(message));
        let root = cx.new(|cx| Root::new(view, window, cx));
        super::window_state::track(&root, frame_key, window, cx);
        root
    });
    match result {
        Ok(handle) => super::window_state::reveal(handle.into(), cx),
        Err(error) => diagnostic_error!("Cannot show open failure: {error:#}"),
    }
}

/// Cold events stay queued until application initialization; warm events use the
/// same dispatcher. There is no polling timer and no backend dependency.
pub(crate) fn receive_events(receiver: async_channel::Receiver<Vec<String>>, cx: &mut App) {
    cx.spawn(async move |cx| {
        while let Ok(urls) = receiver.recv().await {
            cx.update(|cx| dispatch_urls(urls, cx));
        }
    })
    .detach();
}

#[cfg(test)]
mod entry_tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn open_failures_show_plain_words_without_os_errors() {
        use std::io::{Error as Io, ErrorKind};
        let denied = anyhow::Error::from(Io::from(ErrorKind::PermissionDenied))
            .context("This file or folder couldn’t be opened.");
        let missing = anyhow::Error::from(Io::from(ErrorKind::NotFound))
            .context("The requested path is missing or inaccessible");
        let other = anyhow::Error::from(Io::other("device not ready (os error 21)"));
        let utf8 = anyhow::Error::from(Io::from(ErrorKind::InvalidData))
            .context("The Markdown file cannot be read as UTF-8");
        for (error, expected) in [
            (&denied, "Okilum doesn’t have permission"),
            (&missing, "This file or folder no longer exists"),
            (&other, "This file or folder couldn’t be opened."),
            (&utf8, "The Markdown file cannot be read as UTF-8"),
        ] {
            let text = open_error_text(error);
            assert!(text.starts_with(expected), "{text}");
            assert!(!text.contains("os error"), "{text}");
            assert!(!text.contains(':'), "{text}");
        }
        // Positive control: the raw chain still carries the OS detail for stderr.
        assert!(format!("{other:#}").contains("os error 21"));
        let authored = anyhow::anyhow!("Select exactly one file or folder");
        assert_eq!(
            open_error_text(&authored),
            "Select exactly one file or folder"
        );
    }

    fn tree(root: &Path) -> std::collections::BTreeMap<PathBuf, Option<Vec<u8>>> {
        fn walk(
            root: &Path,
            dir: &Path,
            out: &mut std::collections::BTreeMap<PathBuf, Option<Vec<u8>>>,
        ) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                let rel = path.strip_prefix(root).unwrap().to_path_buf();
                if path.is_dir() {
                    out.insert(rel, None);
                    walk(root, &path, out);
                } else {
                    out.insert(rel, Some(std::fs::read(path).unwrap()));
                }
            }
        }
        let mut out = std::collections::BTreeMap::new();
        walk(root, root, &mut out);
        out
    }
    fn parse(args: &[&str]) -> Result<super::super::Opts> {
        match parse_args(
            args.iter().map(std::ffi::OsString::from),
            super::super::Opts::default(),
        )? {
            Command::Launch(opts) => Ok(*opts),
            Command::Help => bail!("Unexpected help"),
            Command::UninstallData { .. } => bail!("Unexpected uninstall"),
            Command::BuildInfo => bail!("Unexpected build info"),
        }
    }
    /// #3208: `--no-history` is an option, not a path to open.
    #[test]
    fn issue3208_no_history_is_an_option() {
        let opts = parse(&["--no-history"]).unwrap();
        assert!(opts.no_history);
        assert!(opts.open_path.is_none() && opts.vault.is_none());
        assert!(!parse(&[]).unwrap().no_history, "control: off by default");
    }

    /// #1049: a clicked link arrives as the argument; a `%u` file arrives
    /// as a file: URL. Neither becomes a bogus path.
    #[test]
    fn link_and_file_url_arguments() {
        let opts = parse(&["okilum://v/Notes/Plan.md?line=3"]).unwrap();
        assert_eq!(
            opts.link.as_deref(),
            Some("okilum://v/Notes/Plan.md?line=3")
        );
        assert!(opts.open_path.is_none(), "a link is not a file path");
        assert!(parse(&["OKILUM://v/N/a.md"]).unwrap().link.is_some());
        assert!(parse(&["okilum://v/N/a.md", "okilum://v/N/b.md"]).is_err());
        let file = parse(&["file:///tmp/My%20notes/a.md"]).unwrap();
        assert_eq!(
            file.open_path.as_deref(),
            Some(Path::new("/tmp/My notes/a.md"))
        );
        assert!(file.link.is_none());
        // Positive control: after `--` both are ordinary file names.
        let literal = parse(&["--", "okilum:x"]).unwrap();
        assert!(literal.link.is_none());
        assert_eq!(literal.open_path.as_deref(), Some(Path::new("okilum:x")));
        // Non-ASCII names are paths, not schemes, and never split a character.
        let name = parse(&["öööö.md"]).unwrap();
        assert_eq!(name.open_path.as_deref(), Some(Path::new("öööö.md")));
        assert!(name.link.is_none());
    }

    /// #1160: several log files open together; any other second path is
    /// still refused.
    #[test]
    fn several_log_paths_open_together() {
        let opts = parse(&["a.jsonl", "logs/b.log", "c.ndjson"]).unwrap();
        assert_eq!(opts.open_path.as_deref(), Some(Path::new("a.jsonl")));
        assert_eq!(
            opts.extra_logs,
            [PathBuf::from("logs/b.log"), PathBuf::from("c.ndjson")]
        );
        assert!(parse(&["a.jsonl", "notes.md"]).is_err());
        assert!(parse(&["notes.md", "a.jsonl"]).is_err());
        // Positive control: one path still opens alone.
        let single = parse(&["notes.md"]).unwrap();
        assert!(single.extra_logs.is_empty());
    }

    #[test]
    fn build_info_is_a_standalone_command() {
        let command = |args: &[&str]| {
            parse_args(
                args.iter().map(std::ffi::OsString::from),
                super::super::Opts::default(),
            )
        };
        assert!(matches!(command(&["--build-info"]), Ok(Command::BuildInfo)));
        assert!(command(&["--build-info", "--vault", "/notes"]).is_err());
        // Positive control: after `--` it is a file name.
        assert!(matches!(
            command(&["--", "--build-info"]),
            Ok(Command::Launch(_))
        ));
    }

    #[test]
    fn uninstall_data_is_a_standalone_command() {
        let command = |args: &[&str]| {
            parse_args(
                args.iter().map(std::ffi::OsString::from),
                super::super::Opts::default(),
            )
        };
        assert!(matches!(
            command(&["--uninstall-data"]),
            Ok(Command::UninstallData { assume_yes: false })
        ));
        assert!(matches!(
            command(&["--uninstall-data", "--yes"]),
            Ok(Command::UninstallData { assume_yes: true })
        ));
        assert!(command(&["--uninstall-data", "--vault", "/notes"]).is_err());
        // After `--` it is an ordinary file name, not the command.
        assert!(matches!(
            command(&["--", "--uninstall-data"]),
            Ok(Command::Launch(_))
        ));
    }
    #[gpui::test]
    fn dock_folder_urls_ask_replace_and_remember(cx: &mut TestAppContext) {
        use super::super::{reader_ui_state, Opts};
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let roots: Vec<_> = ["one", "two", "three"]
            .into_iter()
            .map(|name| {
                let root = fixture.path().join(name);
                std::fs::create_dir(&root).unwrap();
                std::fs::write(root.join("note.md"), "# Note").unwrap();
                root.canonicalize().unwrap()
            })
            .collect();
        // Dock deliveries below open folders that already are vaults; a folder
        // that is not yet one opens as a folder view without the prompt (#3098).
        for root in &roots {
            super::super::reader_history::ReadingHistory::record_usable_document(
                &state, root, "note.md",
            )
            .unwrap();
        }
        let opts = |index: usize| Opts {
            vault: Some(roots[index].clone()),
            session_directory: Some(state.clone()),
            note: Some("note.md".into()),
            ..Default::default()
        };
        cx.update(|cx| {
            crate::test_init(cx);
            install(cx);
            cx.set_global(super::super::reader_history::TestSessionDirectory(
                state.clone(),
            ));
            reader_ui_state::install(&state, cx);
            assert_eq!(reader_ui_state::vault_open(cx), "ask");
            finish_open(Ok(opts(0)), cx);
        });
        cx.run_until_parked();
        let source = cx.update(|cx| readers(cx)[0].downgrade());
        let original = cx.update(|cx| source.upgrade().unwrap().read(cx).reader_window);
        cx.update(|cx| {
            focused(source.clone(), cx);
            dispatch_urls(
                vec![url::Url::from_directory_path(&roots[1]).unwrap().into()],
                cx,
            );
        });
        cx.run_until_parked();
        assert_eq!(
            cx.windows().len(),
            2,
            "ask creates a choice, not a second Reader"
        );
        cx.update(|cx| {
            assert_eq!(readers(cx).len(), 1);
            assert_eq!(source.upgrade().unwrap().read(cx).vault_root, roots[0]);
            let prompt = cx.windows().into_iter().find(|w| *w != original).unwrap();
            prompt
                .downcast::<Root>()
                .unwrap()
                .update(cx, |root, window, cx| {
                    let view = root
                        .view()
                        .clone()
                        .downcast::<VaultDestination>()
                        .ok()
                        .unwrap();
                    view.update(cx, |this, cx| {
                        this.remember = true;
                        this.answer(true, window, cx);
                    });
                })
                .unwrap();
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(reader_ui_state::vault_open(cx), "current");
            assert_eq!(source.upgrade().unwrap().read(cx).vault_root, roots[1]);
            assert_eq!(source.upgrade().unwrap().read(cx).reader_window, original);
            reader_ui_state::flush(cx);
            reader_ui_state::install(&state, cx);
            assert_eq!(
                reader_ui_state::vault_open(cx),
                "current",
                "remember survives reload"
            );
            reader_ui_state::set_vault_open("new", cx);
            dispatch_urls(
                vec![url::Url::from_directory_path(&roots[2]).unwrap().into()],
                cx,
            );
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(readers(cx).len(), 2);
            assert_eq!(source.upgrade().unwrap().read(cx).vault_root, roots[1]);
        });
        cx.update(|cx| {
            reader_ui_state::set_vault_open("ask", cx);
            original
                .update(cx, |_, window, _| window.activate_window())
                .unwrap();
            new_window(cx);
        });
        cx.run_until_parked();
        cx.update(|cx| assert_eq!(readers(cx).len(), 3, "New Window bypasses Ask"));
        cx.update(|cx| {
            for handle in cx.windows() {
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            }
        });
    }

    #[gpui::test]
    fn pending_vault_choice_survives_its_source_window_closing(cx: &mut TestAppContext) {
        use super::super::{reader_ui_state, Opts};
        let fixture = tempfile::tempdir().unwrap();
        let roots: Vec<_> = ["first", "requested"]
            .into_iter()
            .map(|name| {
                let root = fixture.path().join(name);
                std::fs::create_dir(&root).unwrap();
                std::fs::write(root.join("note.md"), "# Note").unwrap();
                root.canonicalize().unwrap()
            })
            .collect();
        cx.update(|cx| {
            crate::test_init(cx);
            install(cx);
            reader_ui_state::install(&fixture.path().join("state"), cx);
            finish_open(
                Ok(Opts {
                    vault: Some(roots[0].clone()),
                    ..Default::default()
                }),
                cx,
            );
        });
        cx.run_until_parked();
        let source = cx.update(|cx| readers(cx)[0].clone());
        let original = cx.update(|cx| source.read(cx).reader_window);
        cx.update(|cx| {
            finish_open_from(
                Ok(Opts {
                    vault: Some(roots[1].clone()),
                    ..Default::default()
                }),
                Some(source.downgrade()),
                cx,
            )
        });
        cx.run_until_parked();
        let prompt = cx.windows().into_iter().find(|w| *w != original).unwrap();
        cx.update(|cx| {
            original
                .update(cx, |_, window, _| window.remove_window())
                .unwrap()
        });
        cx.run_until_parked();
        // Keep the Reader entity alive: native-window liveness matters too.
        cx.update(|cx| {
            prompt
                .downcast::<Root>()
                .unwrap()
                .update(cx, |root, window, cx| {
                    let view = root
                        .view()
                        .clone()
                        .downcast::<VaultDestination>()
                        .ok()
                        .unwrap();
                    view.update(cx, |this, cx| {
                        this.remember = true;
                        assert!(!this.source_is_open(cx));
                        this.answer(true, window, cx);
                        assert_eq!(
                            reader_ui_state::vault_open(cx),
                            "ask",
                            "unavailable choice is not remembered"
                        );
                    });
                })
                .unwrap()
        });
        cx.run_until_parked();
        assert!(
            cx.windows().contains(&prompt),
            "request remains available for an explicit new-window choice"
        );
        cx.update(|cx| {
            prompt
                .downcast::<Root>()
                .unwrap()
                .update(cx, |root, window, cx| {
                    let view = root
                        .view()
                        .clone()
                        .downcast::<VaultDestination>()
                        .ok()
                        .unwrap();
                    view.update(cx, |this, cx| this.answer(false, window, cx));
                })
                .unwrap()
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(reader_ui_state::vault_open(cx), "new");
            assert!(reader_of(&roots[1], cx).is_some());
            assert!(!cx.windows().contains(&prompt));
            for handle in cx.windows() {
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            }
        });
    }

    #[gpui::test]
    fn ordinary_startup_restores_local_document_and_first_run_opens_entry(cx: &mut TestAppContext) {
        use super::super::{reader_history::ReadingHistory, reader_startup, Opts};
        let fixture =
            std::env::temp_dir().join(format!("okilum-startup364-{}", uuid::Uuid::new_v4()));
        let state = fixture.join("state");
        let root = fixture.join("vault");
        std::fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        std::fs::write(root.join("last.md"), "# Last document").unwrap();
        cx.update(|cx| {
            crate::test_init(cx);
            install(cx);
            reader_startup::launch(
                Opts {
                    session_directory: Some(state.clone()),
                    ..Default::default()
                },
                cx,
            );
        });
        cx.run_until_parked();
        assert_eq!(cx.windows().len(), 1, "first run offers local entry");
        cx.update(|cx| assert!(cx.global::<Readers>().0.is_empty()));
        ReadingHistory::record_usable_document(&state, &root, "last.md").unwrap();
        cx.update(|cx| {
            reader_startup::launch(
                Opts {
                    session_directory: Some(state.clone()),
                    index_dir: Some(fixture.join("index")),
                    ..Default::default()
                },
                cx,
            )
        });
        cx.run_until_parked();
        assert_eq!(
            cx.windows().len(),
            1,
            "publication removes the entry window"
        );
        cx.update(|cx| {
            let readers = &cx.global::<Readers>().0;
            assert_eq!(readers.len(), 1);
            let reader = readers[0].0.upgrade().unwrap();
            assert_eq!(reader.read(cx).pane.current_rel, "last.md");
            assert_eq!(reader.read(cx).vault_root, root);
            assert!(reader.read(cx).document_ready());
        });
        std::fs::remove_dir_all(fixture).unwrap();
    }

    #[gpui::test]
    fn window_open_reports_platform_view_and_first_draw_inside_native_window_open(
        cx: &mut TestAppContext,
    ) {
        // #1008: the first launch's window cost must be attributable to a step.
        use super::super::{
            reader_diagnostics, reader_history::ReadingHistory, reader_startup, Opts,
        };
        let fixture =
            std::env::temp_dir().join(format!("okilum-window-phases-{}", uuid::Uuid::new_v4()));
        let state = fixture.join("state");
        let root = fixture.join("vault");
        std::fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        std::fs::write(root.join("last.md"), "# Last document").unwrap();
        // A remembered document makes the launch open the Reader window, not the entry.
        ReadingHistory::record_usable_document(&state, &root, "last.md").unwrap();
        cx.update(|cx| {
            crate::test_init(cx);
            install(cx);
            cx.set_global(reader_diagnostics::LaunchTrace(
                reader_diagnostics::Trace::new(Some(state.clone()), None),
            ));
            reader_startup::launch(
                Opts {
                    session_directory: Some(state.clone()),
                    index_dir: Some(fixture.join("index")),
                    ..Default::default()
                },
                cx,
            );
        });
        cx.run_until_parked();
        let wanted = [
            "window_platform_create",
            "window_view_build",
            "window_first_draw",
            "native_window_open",
        ];
        let mut seen: Vec<(String, f64)> = Vec::new();
        // The diagnostic thread writes asynchronously; leave it ample time on a loaded runner.
        for _ in 0..2000 {
            let text =
                std::fs::read_to_string(state.join("reader-diagnostic.log")).unwrap_or_default();
            seen = text
                .lines()
                .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                .filter_map(|event| {
                    let phase = event["phase"].as_str()?.to_string();
                    wanted.contains(&phase.as_str()).then(|| {
                        (
                            phase,
                            event["details"]["duration_ms"].as_f64().unwrap_or(-1.),
                        )
                    })
                })
                .collect();
            if seen.len() >= wanted.len() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let names: Vec<&str> = seen.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, wanted, "each step reports once, the whole last");
        assert!(seen.iter().all(|(_, ms)| *ms >= 0.), "{seen:?}");
        let steps: f64 = seen[..3].iter().map(|(_, ms)| ms).sum();
        assert!(
            steps <= seen[3].1 + 1.,
            "the steps are parts of native_window_open: {seen:?}"
        );
        std::fs::remove_dir_all(fixture).unwrap();
    }

    #[gpui::test]
    fn restored_quick_session_does_not_index_its_folder(cx: &mut TestAppContext) {
        use super::super::{reader_history::ReadingHistory, reader_startup, Opts};
        let fixture =
            std::env::temp_dir().join(format!("okilum-quick-restore-{}", uuid::Uuid::new_v4()));
        let root = fixture.join("notes");
        let state = fixture.join("state");
        let cache = fixture.join("cache");
        std::fs::create_dir_all(root.join(".obsidian")).unwrap();
        std::fs::write(root.join("last.md"), "# Restored quick document").unwrap();
        ReadingHistory::record_document_mode(&state, &root, "last.md", true).unwrap();
        cx.update(|cx| {
            crate::test_init(cx);
            install(cx);
            reader_startup::launch(
                Opts {
                    session_directory: Some(state),
                    index_dir: Some(cache.clone()),
                    ..Default::default()
                },
                cx,
            );
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let readers = &cx.global::<Readers>().0;
            assert_eq!(readers.len(), 1);
            let reader = readers[0].0.upgrade().unwrap();
            assert!(reader.read(cx).single_file);
            assert!(reader.read(cx).document_ready());
            assert_eq!(reader.read(cx).pane.current_rel, "last.md");
        });
        assert!(!cache.exists());
        std::fs::remove_dir_all(fixture).unwrap();
    }

    fn explicit_delivery_wins_startup(cx: &mut TestAppContext, entry_first: bool) {
        use super::super::{reader_history::ReadingHistory, reader_startup, Opts};
        let fixture =
            std::env::temp_dir().join(format!("okilum-startup-delivery-{}", uuid::Uuid::new_v4()));
        let state = fixture.join("state");
        let root = fixture.join("vault");
        std::fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        std::fs::write(root.join("saved.md"), "# Saved").unwrap();
        std::fs::write(root.join("explicit.md"), "# Explicit").unwrap();
        if !entry_first {
            ReadingHistory::record_usable_document(&state, &root, "saved.md").unwrap();
        }
        cx.update(|cx| {
            crate::test_init(cx);
            install(cx);
            cx.set_global(super::super::reader_history::TestSessionDirectory(
                state.clone(),
            ));
            reader_startup::launch(
                Opts {
                    session_directory: Some(state.clone()),
                    index_dir: Some(fixture.join("index")),
                    ..Default::default()
                },
                cx,
            );
        });
        if entry_first {
            cx.run_until_parked();
            assert_eq!(cx.windows().len(), 1, "entry was actually shown");
            cx.update(|cx| assert!(cx.global::<Readers>().0.is_empty()));
        }
        cx.update(|cx| {
            dispatch_urls(
                vec![url::Url::from_file_path(root.join("explicit.md"))
                    .unwrap()
                    .into()],
                cx,
            );
            if entry_first {
                // #1110: the window is created after a background step; the
                // start window must stay until then or the app quits.
                assert_eq!(cx.windows().len(), 1, "start window kept meanwhile");
            }
        });
        cx.run_until_parked();
        assert_eq!(cx.windows().len(), 1, "no stale restore or entry remains");
        cx.update(|cx| {
            let readers = &cx.global::<Readers>().0;
            assert_eq!(readers.len(), 1);
            let reader = readers[0].0.upgrade().unwrap();
            assert_eq!(
                reader.read(cx).pane.current_rel,
                "explicit.md",
                "positive delivery control"
            );
            assert!(reader.read(cx).document_ready());
        });
        std::fs::remove_dir_all(fixture).unwrap();
    }

    #[gpui::test]
    fn explicit_delivery_supersedes_pending_restore(cx: &mut TestAppContext) {
        explicit_delivery_wins_startup(cx, false);
    }

    #[gpui::test]
    fn explicit_delivery_replaces_first_run_entry(cx: &mut TestAppContext) {
        explicit_delivery_wins_startup(cx, true);
    }

    /// #1137: on macOS the app outlives its last window; a reopen (Dock
    /// click, `open -a`) with no window brings back the last vault, or the
    /// start screen when there is none. With a window it opens nothing new.
    #[gpui::test]
    fn reopen_without_windows_restores_the_last_vault_or_the_start_screen(cx: &mut TestAppContext) {
        use super::super::{reader_history::ReadingHistory, reader_startup, Opts};
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let root = fixture.path().join("Notes");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("Plan.md"), "# Plan").unwrap();
        let root = root.canonicalize().unwrap();
        let base = Opts {
            session_directory: Some(state.clone()),
            index_dir: Some(fixture.path().join("index")),
            ..Default::default()
        };
        cx.update(|cx| {
            crate::test_init(cx);
            install(cx);
            cx.set_global(super::super::reader_history::TestSessionDirectory(
                state.clone(),
            ));
            cx.set_global(reader_startup::ReopenBase(base.clone()));
            // macOS keeps the app running without windows (#1137).
            cx.set_quit_mode(gpui::QuitMode::Explicit);
            // No history yet: the first launch shows the start screen.
            reader_startup::launch(base.clone(), cx);
        });
        cx.run_until_parked();
        assert_eq!(cx.windows().len(), 1, "start screen");
        let close_all = |cx: &mut TestAppContext| {
            cx.update(|cx| {
                for window in cx.windows() {
                    let _ = window.update(cx, |_, window, _| window.remove_window());
                }
            });
            cx.run_until_parked();
            assert!(
                cx.update(|cx| cx.windows().is_empty()),
                "all windows closed"
            );
        };
        // Reopen with no window and no history: the start screen again.
        close_all(cx);
        cx.update(reader_startup::reopen);
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(cx.windows().len(), 1);
            assert!(cx
                .global::<Readers>()
                .0
                .iter()
                .all(|(r, _)| r.upgrade().is_none()));
        });
        // With a remembered vault, reopen restores it.
        ReadingHistory::record_usable_document(&state, &root, "Plan.md").unwrap();
        close_all(cx);
        cx.update(reader_startup::reopen);
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(cx.windows().len(), 1, "one window, the vault");
            let reader = cx
                .global::<Readers>()
                .0
                .iter()
                .find_map(|(r, _)| r.upgrade())
                .expect("a Reader was opened");
            assert_eq!(reader.read(cx).vault_root, root);
            assert_eq!(reader.read(cx).pane.current_rel, "Plan.md");
        });
        // Positive control: a reopen while a window exists opens nothing new.
        cx.update(reader_startup::reopen);
        cx.run_until_parked();
        assert_eq!(cx.windows().len(), 1);
    }

    /// #1325: every open vault window comes back after a quit and a launch,
    /// each on its own last note; a vault that is gone is skipped and the
    /// others still open. The set is on disk before the quit (a crash keeps
    /// it), and windows closing as the app ends do not change it.
    #[gpui::test]
    fn launch_reopens_every_vault_window_and_skips_a_missing_one(cx: &mut TestAppContext) {
        use super::super::{
            reader_history::ReadingHistory, reader_open_windows, reader_startup, Opts,
        };
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let roots: Vec<PathBuf> = ["Home", "Work", "Archive"]
            .iter()
            .map(|name| {
                let root = fixture.path().join(name);
                std::fs::create_dir_all(&root).unwrap();
                std::fs::write(root.join("Start.md"), "# Start").unwrap();
                std::fs::write(root.join(format!("{name}.md")), "# Note").unwrap();
                root.canonicalize().unwrap()
            })
            .collect();
        let base = Opts {
            session_directory: Some(state.clone()),
            index_dir: Some(fixture.path().join("index")),
            ..Default::default()
        };
        cx.update(|cx| {
            crate::test_init(cx);
            install(cx);
            cx.set_global(super::super::reader_history::TestSessionDirectory(
                state.clone(),
            ));
            reader_open_windows::install(state.clone(), cx);
            cx.set_global(reader_startup::ReopenBase(base.clone()));
            cx.set_quit_mode(gpui::QuitMode::Explicit);
        });
        for root in &roots {
            let name = root.file_name().unwrap().to_string_lossy().into_owned();
            cx.update(|cx| {
                open_window(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some(format!("{name}.md")),
                        ..base.clone()
                    },
                    cx,
                )
                .unwrap()
            });
            cx.run_until_parked();
        }
        let open_roots = |cx: &mut TestAppContext| {
            cx.update(|cx| {
                let mut open: Vec<(PathBuf, String)> = readers(cx)
                    .iter()
                    .filter(|r| cx.windows().contains(&r.read(cx).reader_window))
                    .map(|r| {
                        (
                            r.read(cx).vault_root.clone(),
                            r.read(cx).pane.current_rel.clone(),
                        )
                    })
                    .collect();
                open.sort();
                open
            })
        };
        // A restore opens one window after another, waiting on timers.
        let settle = |cx: &mut TestAppContext| {
            for _ in 0..60 {
                cx.executor()
                    .advance_clock(std::time::Duration::from_millis(100));
                cx.run_until_parked();
            }
        };
        // Every window shows its note and no notice.
        let all_shown = |cx: &mut TestAppContext| {
            cx.update(|cx| {
                for reader in readers(cx) {
                    let reader = reader.read(cx);
                    if !cx.windows().contains(&reader.reader_window) {
                        continue;
                    }
                    let name = reader.vault_root.file_name().unwrap().to_string_lossy();
                    assert!(reader.document_ready(), "{name} shows its note");
                    assert!(
                        matches!(
                            reader.pane.content.read(cx).preparation_status(),
                            Some(Ok(()))
                        ),
                        "{name} prepared its note"
                    );
                    assert!(reader.link_notice.is_none(), "{name} shows no notice");
                }
            })
        };
        let mut expected: Vec<(PathBuf, String)> = roots
            .iter()
            .map(|root| {
                let name = root.file_name().unwrap().to_string_lossy();
                (root.clone(), format!("{name}.md"))
            })
            .collect();
        expected.sort();
        assert_eq!(
            open_roots(cx),
            expected,
            "three vault windows before the quit"
        );
        // Recorded as they opened, before any quit: a crash keeps this.
        let mut recorded = reader_open_windows::load(&state);
        recorded.sort();
        let mut sorted_roots = roots.clone();
        sorted_roots.sort();
        assert_eq!(recorded, sorted_roots);

        // Focus decides the front window, not the opening order (#1329):
        // Archive opened last, then the focus goes to Work and on to Home.
        // A crash right after keeps Home in front.
        let window_of = |cx: &mut TestAppContext, root: &PathBuf| {
            cx.update(|cx| {
                readers(cx)
                    .into_iter()
                    .map(|r| r.read(cx))
                    .find(|r| r.vault_root == *root)
                    .map(|r| r.reader_window)
                    .unwrap()
            })
        };
        for root in [&roots[1], &roots[0]] {
            let window = window_of(cx, root);
            cx.update(|cx| {
                let _ = window.update(cx, |_, window, _| window.activate_window());
            });
            cx.run_until_parked();
        }
        settle(cx);
        assert_eq!(
            reader_open_windows::load(&state).last(),
            Some(&roots[0]),
            "the window focused last is the front one on disk"
        );

        // Quit, then the windows go away as the app ends.
        cx.update(reader_open_windows::quit);
        cx.update(|cx| {
            for window in cx.windows() {
                let _ = window.update(cx, |_, window, _| window.remove_window());
            }
        });
        cx.run_until_parked();
        assert_eq!(
            reader_open_windows::load(&state).len(),
            3,
            "closing after quit keeps the set"
        );

        // Launch: all three come back, each on its own last note. The windows
        // record their notes as they come up; here another write holds the
        // history lock meanwhile (#1325, muninn gate): the writes wait for it
        // and no window reports it.
        let busy = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(state.join("reader-session.lock"))
            .unwrap();
        busy.try_lock().unwrap();
        cx.update(|cx| {
            cx.set_global(reader_startup::Startup::default());
            reader_startup::launch(base.clone(), cx);
        });
        // Held for 1.5 s, well inside the recorder's patience.
        for _ in 0..15 {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(100));
            cx.run_until_parked();
        }
        drop(busy);
        settle(cx);
        assert_eq!(open_roots(cx), expected, "every vault window reopens");
        assert_eq!(cx.windows().len(), 3, "no start screen next to them");
        all_shown(cx);
        assert_eq!(
            reader_open_windows::load(&state).last(),
            Some(&roots[0]),
            "the restored front window stays the front one"
        );
        for root in &roots {
            assert!(
                ReadingHistory::last_document(&state, root)
                    .unwrap()
                    .is_some(),
                "{} recorded its note once the lock was free",
                root.display()
            );
        }

        // Switching between windows re-records each one's note (the VM 150
        // gate saw the notice there too): with the lock held meanwhile, the
        // writes wait and no window reports it.
        let busy = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(state.join("reader-session.lock"))
            .unwrap();
        busy.try_lock().unwrap();
        for reader in cx.update(|cx| readers(cx)) {
            reader.update(cx, |reader, cx| {
                reader.pane.last_recorded_document = None;
                reader.record_usable_document(cx);
            });
        }
        for _ in 0..15 {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(100));
            cx.run_until_parked();
        }
        drop(busy);
        settle(cx);
        all_shown(cx);

        // A vault folder that is gone is skipped; the other two still open.
        cx.update(reader_open_windows::quit);
        cx.update(|cx| {
            for window in cx.windows() {
                let _ = window.update(cx, |_, window, _| window.remove_window());
            }
        });
        cx.run_until_parked();
        std::fs::remove_dir_all(&roots[1]).unwrap();
        cx.update(|cx| {
            cx.set_global(reader_startup::Startup::default());
            reader_startup::launch(base.clone(), cx);
        });
        settle(cx);
        expected.retain(|(root, _)| root != &roots[1]);
        assert_eq!(open_roots(cx), expected, "the missing vault is skipped");
        assert_eq!(cx.windows().len(), 2);
        all_shown(cx);

        // A damaged reading history does not cost the recorded windows.
        cx.update(reader_open_windows::quit);
        cx.update(|cx| {
            for window in cx.windows() {
                let _ = window.update(cx, |_, window, _| window.remove_window());
            }
        });
        cx.run_until_parked();
        std::fs::write(state.join("update-session.json"), b"{ damaged").unwrap();
        cx.update(|cx| {
            cx.set_global(reader_startup::Startup::default());
            reader_startup::launch(base.clone(), cx);
        });
        settle(cx);
        let reopened: Vec<PathBuf> = open_roots(cx).into_iter().map(|(root, _)| root).collect();
        assert_eq!(
            reopened,
            expected
                .iter()
                .map(|(root, _)| root.clone())
                .collect::<Vec<_>>(),
            "the window set survives a damaged history"
        );
    }

    /// #1335: duplicate windows of a vault (New Window) and closing either the
    /// duplicate or the original keep that vault in the recorded set, and a
    /// launch brings back one window per vault.
    #[gpui::test]
    fn closing_a_duplicate_or_its_original_keeps_the_vault(cx: &mut TestAppContext) {
        use super::super::{
            reader_history::TestSessionDirectory, reader_open_windows, reader_startup, Opts,
        };
        for close_originals in [false, true] {
            let fixture = tempfile::tempdir().unwrap();
            let state = fixture.path().join("state");
            let roots: Vec<PathBuf> = ["Gate1", "Gate2", "Gate3"]
                .iter()
                .map(|name| {
                    let root = fixture.path().join(name);
                    std::fs::create_dir_all(&root).unwrap();
                    std::fs::write(root.join(format!("{name}.md")), "# Note").unwrap();
                    root.canonicalize().unwrap()
                })
                .collect();
            let base = Opts {
                session_directory: Some(state.clone()),
                index_dir: Some(fixture.path().join("index")),
                ..Default::default()
            };
            cx.update(|cx| {
                crate::test_init(cx);
                install(cx);
                cx.set_global(TestSessionDirectory(state.clone()));
                reader_open_windows::install(state.clone(), cx);
                // This fixture explicitly opens several independent vault windows.
                super::super::reader_ui_state::install(&state, cx);
                super::super::reader_ui_state::set_vault_open("new", cx);
                cx.set_global(reader_startup::ReopenBase(base.clone()));
                cx.set_quit_mode(gpui::QuitMode::Explicit);
            });
            let window_of = |cx: &mut TestAppContext, root: &PathBuf| {
                cx.update(|cx| {
                    readers(cx)
                        .into_iter()
                        .filter(|r| cx.windows().contains(&r.read(cx).reader_window))
                        .find(|r| r.read(cx).vault_root == *root)
                        .map(|r| r.read(cx).reader_window)
                        .unwrap()
                })
            };
            // As the gate did: each vault opened, and New Window on the first
            // two before the next vault opens.
            for (i, root) in roots.iter().enumerate() {
                if i > 0 {
                    let previous = window_of(cx, &roots[i - 1]);
                    cx.update(|cx| {
                        let _ = previous.update(cx, |_, window, _| window.activate_window());
                        new_window(cx);
                    });
                    cx.run_until_parked();
                }
                cx.update(|cx| dispatch_vault(root, cx));
                cx.run_until_parked();
            }
            assert_eq!(cx.windows().len(), 5, "three vaults and two duplicates");
            // Close one window of each duplicated vault.
            let doomed: Vec<gpui::AnyWindowHandle> = cx.update(|cx| {
                let open: Vec<_> = readers(cx)
                    .into_iter()
                    .filter(|r| cx.windows().contains(&r.read(cx).reader_window))
                    .map(|r| (r.read(cx).vault_root.clone(), r.read(cx).reader_window))
                    .collect();
                roots[..2]
                    .iter()
                    .map(|root| {
                        let mine: Vec<_> = open.iter().filter(|(r, _)| r == root).collect();
                        assert_eq!(mine.len(), 2, "{} has a duplicate", root.display());
                        mine[if close_originals { 0 } else { 1 }].1
                    })
                    .collect()
            });
            for window in doomed {
                cx.update(|cx| {
                    let _ = window.update(cx, |_, window, _| window.remove_window());
                });
                cx.run_until_parked();
            }
            assert_eq!(cx.windows().len(), 3);
            let mut recorded = reader_open_windows::load(&state);
            recorded.sort();
            assert_eq!(
                recorded, roots,
                "close_originals={close_originals}: recorded set"
            );
            cx.update(reader_open_windows::quit);
            cx.update(|cx| {
                for window in cx.windows() {
                    let _ = window.update(cx, |_, window, _| window.remove_window());
                }
            });
            cx.run_until_parked();
            cx.update(|cx| {
                cx.set_global(reader_startup::Startup::default());
                reader_startup::launch(base.clone(), cx);
            });
            for _ in 0..60 {
                cx.executor()
                    .advance_clock(std::time::Duration::from_millis(100));
                cx.run_until_parked();
            }
            let mut reopened: Vec<PathBuf> = cx.update(|cx| {
                readers(cx)
                    .into_iter()
                    .filter(|r| cx.windows().contains(&r.read(cx).reader_window))
                    .map(|r| r.read(cx).vault_root.clone())
                    .collect()
            });
            reopened.sort();
            assert_eq!(
                reopened, roots,
                "close_originals={close_originals}: restored"
            );
            cx.update(|cx| {
                for window in cx.windows() {
                    let _ = window.update(cx, |_, window, _| window.remove_window());
                }
            });
            cx.run_until_parked();
        }
    }

    /// #1338: each Reader stays bound to its own window. GPUI binds an entity
    /// to the window whose draw last read it, and runs its window callbacks
    /// (the quick-open Enter among them) there; a Reader read while another
    /// window draws took that window's title.
    #[gpui::test]
    fn every_reader_stays_bound_to_its_own_window(cx: &mut TestAppContext) {
        use super::super::Opts;
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let roots: Vec<PathBuf> = ["Amber", "Bravo", "Charlie"]
            .iter()
            .map(|name| {
                let root = fixture.path().join(name);
                std::fs::create_dir_all(&root).unwrap();
                std::fs::write(root.join(format!("{name}.md")), "# Note").unwrap();
                std::fs::write(root.join("Other.md"), "# Other").unwrap();
                root.canonicalize().unwrap()
            })
            .collect();
        cx.update(|cx| {
            crate::test_init(cx);
            install(cx);
            cx.set_global(super::super::reader_history::TestSessionDirectory(
                state.clone(),
            ));
            super::super::reader_ui_state::install(&state, cx);
        });
        for root in &roots {
            cx.update(|cx| {
                open_window(
                    Opts {
                        vault: Some(root.clone()),
                        session_directory: Some(state.clone()),
                        index_dir: Some(fixture.path().join("index")),
                        ..Default::default()
                    },
                    cx,
                )
                .unwrap()
            });
            cx.run_until_parked();
        }
        let readers_now = |cx: &mut TestAppContext| {
            cx.update(|cx| {
                readers(cx)
                    .into_iter()
                    .filter(|r| cx.windows().contains(&r.read(cx).reader_window))
                    .collect::<Vec<_>>()
            })
        };
        let all = readers_now(cx);
        assert_eq!(all.len(), 3);
        // Work in each window as a person does: focus it, open another note,
        // let every window draw.
        for reader in &all {
            let handle = cx.update(|cx| reader.read(cx).reader_window);
            cx.update(|cx| {
                handle
                    .update(cx, |_, window, cx| {
                        window.activate_window();
                        reader.update(cx, |r, cx| r.open_note("Other.md", None, window, cx));
                    })
                    .unwrap();
                for window in cx.windows() {
                    let _ = window.update(cx, |_, window, _| window.refresh());
                }
            });
            cx.run_until_parked();
        }
        cx.update(|cx| {
            for reader in &all {
                let own = reader.read(cx).reader_window;
                let name = reader
                    .read(cx)
                    .vault_root
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                let bound = cx.with_window(reader.entity_id(), |window, _| window.window_handle());
                assert_eq!(
                    bound,
                    Some(own),
                    "{name}'s Reader runs its window callbacks in its own window"
                );
            }
        });
    }

    /// #1327: a renamed vault is named by its display name in its window
    /// titles only; another vault's window keeps its own. Links still name
    /// the folder and open the renamed vault; a blank name is the folder.
    #[gpui::test]
    fn a_renamed_vault_titles_its_windows_and_links_still_open(cx: &mut TestAppContext) {
        use super::super::{vault_name, Opts};
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let roots: Vec<PathBuf> = ["Gate1", "Gate2"]
            .iter()
            .map(|name| {
                let root = fixture.path().join(name);
                std::fs::create_dir_all(&root).unwrap();
                std::fs::write(root.join("Plan.md"), "# Plan").unwrap();
                root.canonicalize().unwrap()
            })
            .collect();
        cx.update(|cx| {
            crate::test_init(cx);
            install(cx);
            cx.set_global(super::super::reader_history::TestSessionDirectory(
                state.clone(),
            ));
            super::super::reader_ui_state::install(&state, cx);
            super::super::reader_ui_state::trust_for_links(&roots[1], cx);
        });
        for root in &roots {
            cx.update(|cx| {
                open_window(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some("Plan.md".into()),
                        session_directory: Some(state.clone()),
                        index_dir: Some(fixture.path().join("index")),
                        ..Default::default()
                    },
                    cx,
                )
                .unwrap()
            });
            cx.run_until_parked();
        }
        let window_of = |cx: &mut TestAppContext, root: &PathBuf| {
            cx.update(|cx| {
                readers(cx)
                    .into_iter()
                    .find(|r| r.read(cx).vault_root == *root)
                    .map(|r| r.read(cx).reader_window)
                    .unwrap()
            })
        };
        let title = |cx: &mut TestAppContext, root: &PathBuf| {
            let window = window_of(cx, root);
            gpui::VisualTestContext::from_window(window, cx).window_title()
        };
        assert_eq!(
            title(cx, &roots[0]).as_deref(),
            Some("Okilum — Plan — Gate1")
        );
        assert_eq!(
            title(cx, &roots[1]).as_deref(),
            Some("Okilum — Plan — Gate2")
        );

        cx.update(|cx| vault_name::set(&roots[1], "  Work  ", cx));
        cx.run_until_parked();
        assert_eq!(
            title(cx, &roots[1]).as_deref(),
            Some("Okilum — Plan — Work"),
            "the renamed vault's window"
        );
        assert_eq!(
            title(cx, &roots[0]).as_deref(),
            Some("Okilum — Plan — Gate1"),
            "the other vault's window keeps its name"
        );
        let copy = || {
            super::super::reader_files::copy_link(
                &roots[1],
                "Plan.md",
                super::super::reader_files::LinkScope::Vault,
                &Default::default(),
            )
            .unwrap()
        };
        let display_name = std::fs::read(roots[1].join(".okilum/vault.json")).unwrap();
        cx.update(|cx| {
            assert_eq!(vault_name::shown(&roots[1], cx), "Work");
            // The link still names the folder, never the display name.
            let link = copy();
            assert!(link.contains("Gate2") && !link.contains("Work"), "{link}");
        });
        // #1414: the identity lives beside the display name, never in it.
        assert_eq!(
            std::fs::read(roots[1].join(".okilum/vault.json")).unwrap(),
            display_name
        );
        // The link opens the renamed vault: its window comes forward, no
        // new window and no error.
        let link = copy();
        cx.update(|cx| open_deep_link_among(&link, &roots, cx));
        cx.run_until_parked();
        assert_eq!(
            cx.windows().len(),
            2,
            "the link reuses the renamed vault's window"
        );

        // A blank name goes back to the folder name.
        cx.update(|cx| vault_name::set(&roots[1], "   ", cx));
        cx.run_until_parked();
        assert_eq!(
            title(cx, &roots[1]).as_deref(),
            Some("Okilum — Plan — Gate2")
        );
    }

    /// #1327: a rename made on another machine arrives as a changed
    /// `.okilum/vault.json` (Syncthing); the open window takes the new name
    /// without a restart. A broken file afterwards means the folder name.
    #[gpui::test]
    fn a_name_synced_from_another_machine_shows_without_restart(cx: &mut TestAppContext) {
        use super::super::{vault_name, Opts};
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let root = fixture.path().join("Gate1");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("Plan.md"), "# Plan").unwrap();
        let root = root.canonicalize().unwrap();
        cx.update(|cx| {
            crate::test_init(cx);
            install(cx);
            cx.set_global(super::super::reader_history::TestSessionDirectory(
                state.clone(),
            ));
            open_window(
                Opts {
                    vault: Some(root.clone()),
                    note: Some("Plan.md".into()),
                    session_directory: Some(state.clone()),
                    index_dir: Some(fixture.path().join("index")),
                    ..Default::default()
                },
                cx,
            )
            .unwrap();
        });
        cx.run_until_parked();
        let window = cx.update(|cx| cx.windows()[0]);
        let title = |cx: &mut TestAppContext| {
            gpui::VisualTestContext::from_window(window, cx).window_title()
        };
        let wait = |cx: &mut TestAppContext| {
            for _ in 0..30 {
                cx.executor()
                    .advance_clock(std::time::Duration::from_millis(100));
                cx.run_until_parked();
            }
        };
        assert_eq!(title(cx).as_deref(), Some("Okilum — Plan — Gate1"));
        // Machine A renamed the vault; Syncthing replaces the file here.
        let file = root.join(vault_name::DIRECTORY).join("vault.json");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, r#"{"version":1,"name":"Work"}"#).unwrap();
        wait(cx);
        assert_eq!(
            title(cx).as_deref(),
            Some("Okilum — Plan — Work"),
            "picked up"
        );
        cx.update(|cx| assert_eq!(vault_name::shown(&root, cx), "Work"));
        // A conflict copy next to it is never read.
        std::fs::write(
            file.with_file_name("vault.sync-conflict-20261015-120000-ABCDEFG.json"),
            r#"{"version":1,"name":"Home"}"#,
        )
        .unwrap();
        wait(cx);
        assert_eq!(title(cx).as_deref(), Some("Okilum — Plan — Work"));
        // A broken file means the folder name, and is left as it is.
        std::fs::write(&file, b"{ broken").unwrap();
        wait(cx);
        assert_eq!(
            title(cx).as_deref(),
            Some("Okilum — Plan — Gate1"),
            "fallback"
        );
        assert_eq!(
            std::fs::read(&file).unwrap(),
            b"{ broken",
            "never rewritten"
        );
    }

    /// #1327: the name is read back from the vault after a restart, and the
    /// restored windows carry it.
    #[gpui::test]
    fn a_vault_name_survives_restart_and_restore(cx: &mut TestAppContext) {
        use super::super::{reader_open_windows, reader_startup, vault_name, Opts};
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let roots: Vec<PathBuf> = ["Gate1", "Gate2", "Gate3"]
            .iter()
            .map(|name| {
                let root = fixture.path().join(name);
                std::fs::create_dir_all(&root).unwrap();
                std::fs::write(root.join("Plan.md"), "# Plan").unwrap();
                root.canonicalize().unwrap()
            })
            .collect();
        let base = Opts {
            session_directory: Some(state.clone()),
            index_dir: Some(fixture.path().join("index")),
            ..Default::default()
        };
        cx.update(|cx| {
            crate::test_init(cx);
            install(cx);
            cx.set_global(super::super::reader_history::TestSessionDirectory(
                state.clone(),
            ));
            reader_open_windows::install(state.clone(), cx);
            cx.set_global(reader_startup::ReopenBase(base.clone()));
            cx.set_quit_mode(gpui::QuitMode::Explicit);
        });
        for root in &roots {
            cx.update(|cx| {
                open_window(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some("Plan.md".into()),
                        ..base.clone()
                    },
                    cx,
                )
                .unwrap()
            });
            cx.run_until_parked();
        }
        cx.update(|cx| vault_name::set(&roots[1], "Work", cx));
        cx.update(reader_open_windows::quit);
        cx.update(|cx| {
            for window in cx.windows() {
                let _ = window.update(cx, |_, window, _| window.remove_window());
            }
            // The next process starts with nothing in memory.
            cx.set_global(vault_name::Names::default());
        });
        cx.run_until_parked();
        cx.update(|cx| {
            cx.set_global(reader_startup::Startup::default());
            reader_startup::launch(base.clone(), cx);
        });
        for _ in 0..60 {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(100));
            cx.run_until_parked();
        }
        let windows: Vec<gpui::AnyWindowHandle> = cx.update(|cx| {
            readers(cx)
                .into_iter()
                .filter(|r| cx.windows().contains(&r.read(cx).reader_window))
                .map(|r| r.read(cx).reader_window)
                .collect()
        });
        let mut titles: Vec<String> = windows
            .into_iter()
            .filter_map(|window| gpui::VisualTestContext::from_window(window, cx).window_title())
            .collect();
        titles.sort();
        assert_eq!(
            titles,
            [
                "Okilum — Plan — Gate1",
                "Okilum — Plan — Gate3",
                "Okilum — Plan — Work",
            ],
            "all three restored, the renamed one by its name"
        );
    }

    /// New Window with a single-file window in front opens another window
    /// of the open vault; it used to do nothing.
    #[gpui::test]
    fn new_window_from_a_single_file_window_opens_the_vault(cx: &mut TestAppContext) {
        use super::super::Opts;
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let root = fixture.path().join("Vault");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("Plan.md"), "# Plan").unwrap();
        std::fs::write(root.join("Loose.md"), "# Loose").unwrap();
        let root = root.canonicalize().unwrap();
        cx.update(|cx| {
            crate::test_init(cx);
            install(cx);
            cx.set_global(super::super::reader_history::TestSessionDirectory(
                state.clone(),
            ));
            open_window(
                Opts {
                    vault: Some(root.clone()),
                    note: Some("Plan.md".into()),
                    session_directory: Some(state.clone()),
                    index_dir: Some(fixture.path().join("index")),
                    ..Default::default()
                },
                cx,
            )
            .unwrap();
        });
        cx.run_until_parked();
        cx.update(|cx| {
            create_window(
                Opts {
                    vault: Some(root.clone()),
                    note: Some("Loose.md".into()),
                    single_file: true,
                    session_directory: Some(state.clone()),
                    index_dir: Some(fixture.path().join("index")),
                    ..Default::default()
                },
                None,
                None,
                cx,
            )
            .unwrap();
        });
        cx.run_until_parked();
        let loose = cx.update(|cx| {
            let vault: Vec<_> = readers(cx)
                .into_iter()
                .filter(|reader| !reader.read(cx).single_file)
                .map(|reader| reader.read(cx).reader_window)
                .collect();
            cx.windows()
                .into_iter()
                .find(|window| !vault.contains(window))
                .unwrap()
        });
        cx.update(|cx| {
            let _ = loose.update(cx, |_, window, _| window.activate_window());
        });
        cx.run_until_parked();
        let vault_windows = |cx: &App| {
            readers(cx)
                .into_iter()
                .filter(|reader| !reader.read(cx).single_file)
                .count()
        };
        assert_eq!(cx.update(|cx| vault_windows(cx)), 1);
        cx.update(new_window);
        cx.run_until_parked();
        assert_eq!(
            cx.update(|cx| vault_windows(cx)),
            2,
            "New Window opened a second window of the vault"
        );
        cx.update(|cx| {
            for handle in cx.windows() {
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            }
        });
    }

    /// #1364: a rename made in a vault window (its sidebar menu or its
    /// dialog runs inside that window's update) retitles that window and
    /// every other window of the vault.
    #[gpui::test]
    fn a_rename_from_inside_a_window_retitles_it_and_its_siblings(cx: &mut TestAppContext) {
        use super::super::{vault_name, Opts};
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let root = fixture.path().join("Gate1");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("Plan.md"), "# Plan").unwrap();
        let root = root.canonicalize().unwrap();
        cx.update(|cx| {
            crate::test_init(cx);
            install(cx);
            cx.set_global(super::super::reader_history::TestSessionDirectory(
                state.clone(),
            ));
            open_window(
                Opts {
                    vault: Some(root.clone()),
                    note: Some("Plan.md".into()),
                    session_directory: Some(state.clone()),
                    index_dir: Some(fixture.path().join("index")),
                    ..Default::default()
                },
                cx,
            )
            .unwrap();
        });
        cx.run_until_parked();
        // A second window of the same vault.
        let first = cx.update(|cx| cx.windows()[0]);
        cx.update(|cx| {
            let _ = first.update(cx, |_, window, _| window.activate_window());
            new_window(cx);
        });
        cx.run_until_parked();
        let windows = cx.update(|cx| cx.windows());
        assert_eq!(windows.len(), 2);
        // Renamed from inside the first window, as its menu and dialog do.
        cx.update(|cx| {
            first
                .update(cx, |_, _, cx| vault_name::set(&root, "Work", cx))
                .unwrap()
        });
        cx.run_until_parked();
        for window in windows {
            assert_eq!(
                gpui::VisualTestContext::from_window(window, cx)
                    .window_title()
                    .as_deref(),
                Some("Okilum — Plan — Work"),
                "every window of the vault has the new name"
            );
        }
    }

    /// #1364: the start screen names a renamed vault (read from the vault at
    /// launch), and a vault without a name by its folder.
    #[gpui::test]
    fn the_start_screen_names_vaults_like_everywhere_else(cx: &mut TestAppContext) {
        use super::super::{reader_history::ReadingHistory, reader_startup, vault_name, Opts};
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let roots: Vec<PathBuf> = ["Gate1", "Gate2", "Gone"]
            .iter()
            .map(|name| {
                let root = fixture.path().join(name);
                std::fs::create_dir_all(&root).unwrap();
                std::fs::write(root.join("Plan.md"), "# Plan").unwrap();
                root.canonicalize().unwrap()
            })
            .collect();
        std::fs::create_dir_all(roots[1].join(vault_name::DIRECTORY)).unwrap();
        std::fs::write(
            roots[1].join(vault_name::DIRECTORY).join("vault.json"),
            r#"{"version":1,"name":"Work"}"#,
        )
        .unwrap();
        for root in &roots {
            ReadingHistory::record_usable_document(&state, root, "Plan.md").unwrap();
        }
        // The last vault is gone, so the start screen lists the others.
        std::fs::remove_dir_all(&roots[2]).unwrap();
        let base = Opts {
            session_directory: Some(state.clone()),
            index_dir: Some(fixture.path().join("index")),
            ..Default::default()
        };
        cx.update(|cx| {
            crate::test_init(cx);
            install(cx);
            cx.set_global(super::super::reader_history::TestSessionDirectory(
                state.clone(),
            ));
            cx.set_quit_mode(gpui::QuitMode::Explicit);
            reader_startup::launch(base.clone(), cx);
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let named = reader_startup::recent_label(&roots[1], cx);
            assert!(named.starts_with("Work — "), "{named}");
            let plain = reader_startup::recent_label(&roots[0], cx);
            assert!(plain.starts_with("Gate1 — "), "{plain}");
        });
    }

    /// #1335: two windows of one vault come back as two after a restart, a
    /// third vault as one; the recorded set lists the vault twice. Night QA
    /// saw A+A → A on Linux and Windows.
    #[gpui::test]
    fn restore_multiple_vaults_ignores_ask_policy(cx: &mut TestAppContext) {
        use super::super::{reader_open_windows, reader_startup, Opts};
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let roots: Vec<PathBuf> = ["Amber", "Bravo"]
            .iter()
            .map(|name| {
                let root = fixture.path().join(name);
                std::fs::create_dir_all(&root).unwrap();
                std::fs::write(root.join(format!("{name}.md")), "# Note").unwrap();
                root.canonicalize().unwrap()
            })
            .collect();
        let base = Opts {
            session_directory: Some(state.clone()),
            index_dir: Some(fixture.path().join("index")),
            ..Default::default()
        };
        cx.update(|cx| {
            crate::test_init(cx);
            install(cx);
            cx.set_global(super::super::reader_history::TestSessionDirectory(
                state.clone(),
            ));
            reader_open_windows::install(state.clone(), cx);
            // This fixture explicitly opens several independent vault windows.
            super::super::reader_ui_state::install(&state, cx);
            super::super::reader_ui_state::set_vault_open("new", cx);
            cx.set_global(reader_startup::ReopenBase(base.clone()));
            cx.set_quit_mode(gpui::QuitMode::Explicit);
        });
        let settle = |cx: &mut TestAppContext| {
            for _ in 0..60 {
                cx.executor()
                    .advance_clock(std::time::Duration::from_millis(100));
                cx.run_until_parked();
            }
        };
        // Amber, a second Amber window (New Window), then Bravo.
        cx.update(|cx| dispatch_vault(&roots[0], cx));
        settle(cx);
        let amber = cx.update(|cx| cx.windows()[0]);
        cx.update(|cx| {
            let _ = amber.update(cx, |_, window, _| window.activate_window());
            new_window(cx);
        });
        settle(cx);
        cx.update(|cx| dispatch_vault(&roots[1], cx));
        settle(cx);
        let count = |cx: &mut TestAppContext| {
            cx.update(|cx| {
                let mut per_vault: Vec<PathBuf> = readers(cx)
                    .into_iter()
                    .filter(|r| cx.windows().contains(&r.read(cx).reader_window))
                    .map(|r| r.read(cx).vault_root.clone())
                    .collect();
                per_vault.sort();
                per_vault
            })
        };
        let expected = vec![roots[0].clone(), roots[0].clone(), roots[1].clone()];
        assert_eq!(
            count(cx),
            expected,
            "two Amber windows and one Bravo before quit"
        );
        let mut recorded = reader_open_windows::load(&state);
        recorded.sort();
        assert_eq!(recorded, expected, "the recorded set lists Amber twice");
        cx.update(|cx| {
            assert_eq!(
                super::super::reader_update_restart::capture(cx).len(),
                3,
                "update restart includes both windows of the same vault"
            );
            super::super::reader_ui_state::set_vault_open("ask", cx);
            super::super::reader_ui_state::flush(cx);
        });
        cx.update(reader_open_windows::quit);
        cx.update(|cx| {
            for window in cx.windows() {
                let _ = window.update(cx, |_, window, _| window.remove_window());
            }
        });
        cx.run_until_parked();
        cx.update(|cx| {
            cx.set_global(reader_startup::Startup::default());
            super::super::reader_ui_state::install(&state, cx);
            assert_eq!(super::super::reader_ui_state::vault_open(cx), "ask");
            reader_startup::launch(base.clone(), cx);
        });
        settle(cx);
        assert_eq!(
            count(cx),
            expected,
            "both Amber windows and Bravo come back"
        );
        assert_eq!(cx.windows().len(), 3, "no start screen next to them");
    }

    #[gpui::test]
    fn switching_one_duplicate_to_quick_keeps_the_other_vault_session(cx: &mut TestAppContext) {
        use super::super::{reader_open_windows, Opts};
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("notes");
        let state = fixture.path().join("state");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("note.md"), "# Shared vault\n").unwrap();
        let root = root.canonicalize().unwrap();
        cx.update(|cx| {
            crate::test_init(cx);
            install(cx);
            reader_open_windows::install(state.clone(), cx);
            open_window(
                Opts {
                    vault: Some(root.clone()),
                    note: Some("note.md".into()),
                    session_directory: Some(state.clone()),
                    cache_base_override: Some(fixture.path().join("cache")),
                    ..Default::default()
                },
                cx,
            )
            .unwrap();
        });
        cx.run_until_parked();
        let source = cx.update(|cx| reader_of(&root, cx).unwrap().upgrade().unwrap());
        let weak_source = source.downgrade();
        cx.update(|cx| duplicate_window(weak_source, Some("note.md".into()), cx).detach());
        for _ in 0..60 {
            cx.run_until_parked();
            if cx.update(|cx| readers(cx).len() == 2) {
                break;
            }
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(100));
        }
        let (other, session, searcher) = cx.update(|cx| {
            let all = readers(cx);
            assert_eq!(all.len(), 2, "positive control: a real duplicate window");
            let other = all.into_iter().find(|reader| *reader != source).unwrap();
            let session = source.read(cx).shared_session.clone().unwrap();
            assert!(std::sync::Arc::ptr_eq(
                other.read(cx).shared_session.as_ref().unwrap(),
                &session
            ));
            let searcher = other.read(cx).searcher.clone().unwrap();
            (other, session, searcher)
        });
        cx.update(|cx| {
            source
                .read(cx)
                .reader_window
                .update(cx, |_, window, cx| {
                    source.update(cx, |reader, cx| reader.switch_window_mode(window, cx));
                })
                .unwrap();
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let source = source.read(cx);
            assert!(source.single_file);
            assert!(source.shared_session.is_none() && source.searcher.is_none());
            let other = other.read(cx);
            assert!(!other.single_file);
            assert!(std::sync::Arc::ptr_eq(
                other.shared_session.as_ref().unwrap(),
                &session
            ));
            assert!(std::sync::Arc::ptr_eq(
                other.searcher.as_ref().unwrap(),
                &searcher
            ));
            assert_eq!(other.pane.current_rel, "note.md");
            let saved = reader_open_windows::load_session_windows(&state);
            assert_eq!(saved.len(), 2);
            assert_eq!(saved.iter().filter(|(_, quick)| *quick).count(), 1);
        });
    }

    /// #3098: a folder opened like a file (picker, Finder, drop, command
    /// line) is a folder view: single-file mode on that folder, no file
    /// selected, nothing indexed and not listed as a vault. «Open folder as
    /// vault» converts it; after that the same folder opens as the vault.
    #[gpui::test]
    fn a_plain_folder_open_is_a_folder_view_until_converted(cx: &mut TestAppContext) {
        use super::super::{reader_history::ReadingHistory, Opts};
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let root = fixture.path().join("Cline");
        std::fs::create_dir_all(root.join("tasks")).unwrap();
        std::fs::write(root.join("notes.md"), "# Notes").unwrap();
        std::fs::write(root.join("tasks/deep.md"), "# Deep").unwrap();
        let root = root.canonicalize().unwrap();
        let plain = |cx: &mut App| {
            open_window(
                Opts {
                    open_path: Some(root.clone()),
                    session_directory: Some(state.clone()),
                    cache_base_override: Some(fixture.path().join("cache")),
                    ..Default::default()
                },
                cx,
            )
            .unwrap();
        };
        cx.update(|cx| {
            crate::test_init(cx);
            install(cx);
            cx.set_global(super::super::reader_history::TestSessionDirectory(
                state.clone(),
            ));
            super::super::reader_ui_state::install(&state, cx);
            super::super::reader_ui_state::set_vault_open("new", cx);
            plain(cx);
        });
        cx.run_until_parked();
        let reader = cx.update(|cx| {
            let all = readers(cx);
            assert_eq!(all.len(), 1, "one window for the folder");
            all[0].clone()
        });
        cx.update(|cx| {
            let r = reader.read(cx);
            assert!(r.single_file, "a plain folder open is not a vault");
            assert_eq!(r.vault_root, root);
            assert_eq!(r.selected_file(), "", "no file is chosen for the user");
            assert!(
                r.searcher.is_none() && r.index_dir.is_none(),
                "nothing indexed"
            );
            let listed = |path: &str| r.vault.entries.iter().any(|entry| entry.path == path);
            assert!(
                listed("notes.md") && listed("tasks"),
                "the folder is listed"
            );
            assert!(
                !listed("tasks/deep.md"),
                "shallow, like a single file's folder"
            );
            assert_eq!(r.window_mode_label(), "Open folder as vault");
        });
        assert!(
            !ReadingHistory::known_vault_roots(&state)
                .unwrap()
                .contains(&root),
            "a folder view is not recorded as a vault"
        );
        // «Open folder as vault» converts the same window.
        cx.update(|cx| {
            reader
                .read(cx)
                .reader_window
                .update(cx, |_, window, cx| {
                    reader.update(cx, |reader, cx| reader.switch_window_mode(window, cx));
                })
                .unwrap();
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let r = reader.read(cx);
            assert!(!r.single_file, "converted to a vault");
            assert_eq!(r.vault_root, root);
            assert!(r.searcher.is_some(), "the vault is indexed");
        });
        assert!(
            ReadingHistory::known_vault_roots(&state)
                .unwrap()
                .contains(&root),
            "the converted folder is a known vault"
        );
        // The converted folder opens as its vault again: the open window is reused.
        cx.update(plain);
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(readers(cx).len(), 1, "the vault window is reused");
            assert!(!reader.read(cx).single_file);
        });
        // A closed known vault also reopens as a vault, not a folder view.
        cx.update(|cx| {
            reader
                .read(cx)
                .reader_window
                .update(cx, |_, window, _| window.remove_window())
                .unwrap();
        });
        cx.run_until_parked();
        // #3123: with no vault window open, a file inside the vault opened on
        // its own (Finder, drop) opens in the quick viewer on the vault folder.
        // That must not demote the folder from the known vaults.
        cx.update(|cx| {
            open_window(
                Opts {
                    open_path: Some(root.join("notes.md")),
                    session_directory: Some(state.clone()),
                    cache_base_override: Some(fixture.path().join("cache")),
                    ..Default::default()
                },
                cx,
            )
            .unwrap();
        });
        cx.run_until_parked();
        let open_readers = |cx: &mut TestAppContext| {
            cx.update(|cx| {
                readers(cx)
                    .into_iter()
                    .filter(|r| cx.windows().contains(&r.read(cx).reader_window))
                    .collect::<Vec<_>>()
            })
        };
        let file = open_readers(cx);
        cx.update(|cx| {
            assert_eq!(file.len(), 1);
            let r = file[0].read(cx);
            assert!(r.single_file, "the file opens in the quick viewer");
            assert_eq!(r.vault_root, root);
            assert_eq!(r.selected_file(), "notes.md");
        });
        assert!(
            ReadingHistory::known_vault_roots(&state)
                .unwrap()
                .contains(&root),
            "a file opened inside a vault keeps the vault known"
        );
        cx.update(|cx| {
            file[0]
                .read(cx)
                .reader_window
                .update(cx, |_, window, _| window.remove_window())
                .unwrap();
        });
        cx.run_until_parked();
        cx.update(plain);
        cx.run_until_parked();
        let open = open_readers(cx);
        cx.update(|cx| {
            assert_eq!(open.len(), 1);
            assert!(!open[0].read(cx).single_file, "history makes it a vault");
        });
    }

    /// #3098 control: the Finder Service «Open in Okilum as Vault» shares the
    /// open queue with ordinary folder opens and still opens a vault; the same
    /// folder URL without its mark is a folder view.
    #[gpui::test]
    fn the_vault_service_url_opens_a_vault_and_a_plain_folder_url_does_not(
        cx: &mut TestAppContext,
    ) {
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let make = |name: &str| {
            let root = fixture.path().join(name);
            std::fs::create_dir(&root).unwrap();
            std::fs::write(root.join("a.md"), "# A").unwrap();
            root.canonicalize().unwrap()
        };
        let (service, plain) = (make("Service"), make("Plain"));
        let url = |root: &Path| String::from(url::Url::from_file_path(root).unwrap());
        cx.update(|cx| {
            crate::test_init(cx);
            install(cx);
            cx.set_global(super::super::reader_history::TestSessionDirectory(
                state.clone(),
            ));
            super::super::reader_ui_state::install(&state, cx);
            super::super::reader_ui_state::set_vault_open("new", cx);
            dispatch_urls(vec![format!("{VAULT_URL_PREFIX}{}", url(&service))], cx);
        });
        cx.run_until_parked();
        cx.update(|cx| dispatch_urls(vec![url(&plain)], cx));
        cx.run_until_parked();
        cx.update(|cx| {
            let all = readers(cx);
            assert_eq!(all.len(), 2);
            let mode = |root: &Path| {
                all.iter()
                    .find(|r| r.read(cx).vault_root == root)
                    .map(|r| r.read(cx).single_file)
                    .unwrap()
            };
            assert!(!mode(&service), "the Service opens a vault");
            assert!(mode(&plain), "an ordinary folder open is a folder view");
        });
    }

    /// #3098: a folder view survives restarts. The update restart captures
    /// it as a single-file window whose path is the folder; the session
    /// restore as a single-file window without a note.
    #[gpui::test]
    async fn a_folder_view_resolves_back_to_a_folder_view(cx: &mut TestAppContext) {
        use super::super::Opts;
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("Folder");
        std::fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        cx.update(|cx| {
            crate::test_init(cx);
            install(cx);
        });
        let restart = cx.update(|cx| {
            resolve(
                Opts {
                    vault: root.parent().map(Path::to_path_buf),
                    note: Some("Folder".into()),
                    single_file: true,
                    ..Default::default()
                },
                cx,
            )
        });
        let session = cx.update(|cx| {
            resolve(
                Opts {
                    vault: Some(root.clone()),
                    single_file: true,
                    ..Default::default()
                },
                cx,
            )
        });
        for opts in [restart.await.unwrap(), session.await.unwrap()] {
            assert_eq!(opts.vault.as_deref(), Some(root.as_path()));
            assert_eq!(opts.note, None);
            assert!(opts.single_file);
        }
        // Control: an explicit vault request for the same folder stays a vault.
        let vault = cx.update(|cx| {
            resolve(
                Opts {
                    vault: Some(root.clone()),
                    ..Default::default()
                },
                cx,
            )
        });
        assert!(!vault.await.unwrap().single_file);
    }

    /// #3264: `--single-file <path>` parses a single-file open intent and
    /// rejects contradictory or missing targets.
    #[test]
    fn single_file_cli_flag_parses_and_validates() {
        let opts = parse(&["--single-file", "/notes/alpha.md"]).unwrap();
        assert!(opts.single_file);
        assert_eq!(
            opts.open_path.as_deref(),
            Some(Path::new("/notes/alpha.md"))
        );
        assert!(opts.vault.is_none());

        let trailing = parse(&["/notes/alpha.md", "--single-file"]).unwrap();
        assert!(trailing.single_file);
        assert_eq!(
            trailing.open_path.as_deref(),
            Some(Path::new("/notes/alpha.md"))
        );

        // Inherited OKILUM_VAULT is cleared so `--single-file` stays standalone.
        let inherited = parse_args(
            ["--single-file", "/notes/alpha.md"].map(std::ffi::OsString::from),
            super::super::Opts {
                vault: Some(PathBuf::from("/notes")),
                ..Default::default()
            },
        )
        .unwrap();
        let Command::Launch(inherited) = inherited else {
            panic!("expected launch");
        };
        assert!(inherited.single_file);
        assert!(inherited.vault.is_none());

        for bad in [
            vec!["--single-file"],
            vec!["--single-file", "/notes/alpha.md", "--vault", "/notes"],
            vec!["--vault", "/notes", "--single-file", "/notes/alpha.md"],
            vec!["--single-file", "/notes/alpha.md", "--note", "alpha.md"],
            vec!["--single-file", "okilum://open?vault=Notes&file=alpha.md"],
        ] {
            assert!(parse(&bad).is_err(), "{bad:?}");
        }
    }

    /// #3264: opening a `.md` inside an already-open unmarked vault with
    /// `single_file: true` opens an isolated single-file window with no index
    /// and leaves the open vault window untouched.
    #[gpui::test]
    fn single_file_inside_open_vault_stays_isolated_without_index(cx: &mut TestAppContext) {
        use super::super::Opts;
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let root = fixture.path().join("Vault");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("Alpha.md"), "# Alpha\n").unwrap();
        std::fs::write(root.join("Beta.md"), "# Beta\n").unwrap();
        let root = root.canonicalize().unwrap();
        let beta = root.join("Beta.md");
        cx.update(|cx| {
            crate::test_init(cx);
            install(cx);
            cx.set_global(super::super::reader_history::TestSessionDirectory(
                state.clone(),
            ));
            super::super::reader_ui_state::install(&state, cx);
            super::super::reader_ui_state::set_vault_open("new", cx);
            open_window(
                Opts {
                    vault: Some(root.clone()),
                    note: Some("Alpha.md".into()),
                    session_directory: Some(state.clone()),
                    cache_base_override: Some(state.join("cache")),
                    ..Default::default()
                },
                cx,
            )
            .unwrap();
        });
        cx.run_until_parked();
        let vault_reader = cx.update(|cx| {
            let all = readers(cx);
            assert_eq!(all.len(), 1);
            let reader = all[0].read(cx);
            assert!(!reader.single_file);
            assert_eq!(reader.pane.current_rel, "Alpha.md");
            all[0].clone()
        });
        cx.update(|cx| {
            open_window(
                Opts {
                    open_path: Some(beta.clone()),
                    single_file: true,
                    session_directory: Some(state.clone()),
                    cache_base_override: Some(state.join("cache")),
                    ..Default::default()
                },
                cx,
            )
            .unwrap();
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let all = readers(cx);
            assert_eq!(
                all.len(),
                2,
                "must open a second window, not hijack the vault"
            );
            let vault_state = vault_reader.read(cx);
            assert!(!vault_state.single_file);
            assert_eq!(
                vault_state.pane.current_rel, "Alpha.md",
                "open vault window must stay on Alpha.md"
            );
            let single = all
                .iter()
                .find(|r| r.entity_id() != vault_reader.entity_id())
                .unwrap()
                .read(cx);
            assert!(single.single_file, "new window must be single-file mode");
            assert!(single.vault.single_file);
            assert!(single.searcher.is_none(), "single-file window has no index");
            assert!(
                single.index_dir.is_none(),
                "single-file window has no index_dir"
            );
            assert_eq!(single.pane.current_rel, "Beta.md");
        });
        // macOS Finder Service route (`SINGLE_FILE_URL_PREFIX`) also opens
        // isolated without hijacking the open vault window.
        let beta_url = String::from(url::Url::from_file_path(&beta).unwrap());
        cx.update(|cx| {
            dispatch_urls(vec![format!("{SINGLE_FILE_URL_PREFIX}{beta_url}")], cx);
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(readers(cx).len(), 3);
            assert_eq!(vault_reader.read(cx).pane.current_rel, "Alpha.md");
        });
    }

    /// #3491: checkout rule files opened through `open_outside_file_read_only`
    /// require folder consent, open in a strictly read-only single-file view,
    /// hide edit/vault-conversion controls, and fail closed on edit, save,
    /// file mutations, and vault conversion. Ordinary `okilum://file/` links
    /// stay editable.
    #[gpui::test]
    fn outside_file_read_only_refuses_edit_save_and_vault_conversion(cx: &mut TestAppContext) {
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let repo = fixture.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        let original = "# Repo rules\nDo not rewrite.\n";
        let agents = repo.join("AGENTS.md");
        std::fs::write(&agents, original).unwrap();
        let repo = repo.canonicalize().unwrap();
        let agents = repo.join("AGENTS.md");
        std::fs::create_dir(repo.join("docs")).unwrap();
        std::fs::write(repo.join("links.md"), "[rules](AGENTS.md)\n").unwrap();

        cx.update(|cx| {
            crate::test_init(cx);
            install(cx);
            cx.set_global(super::super::reader_history::TestSessionDirectory(
                state.clone(),
            ));
            super::super::reader_ui_state::install(&state, cx);
            super::super::reader_open_windows::install(state.clone(), cx);
            // Untrusted folder must prompt for consent first.
            open_outside_file_read_only(&agents, cx);
            assert!(
                readers(cx).is_empty(),
                "untrusted folder must wait for consent"
            );
            assert!(
                cx.global::<LinkPrompts>().0.contains_key(&repo),
                "consent prompt must be registered for the folder"
            );
            // Trust the folder and open directly.
            super::super::reader_ui_state::trust_for_links(&repo, cx);
            open_outside_file_read_only(&agents, cx);
        });
        cx.run_until_parked();

        let (ro_reader, ro_window) = cx.update(|cx| {
            let all = readers(cx);
            assert_eq!(all.len(), 1);
            let reader = all[0].clone();
            let state = reader.read(cx);
            assert!(state.single_file);
            assert!(state.read_only);
            assert_eq!(state.pane.current_rel, "AGENTS.md");
            (reader, state.reader_window)
        });

        std::fs::create_dir(repo.join(".obsidian")).unwrap();
        std::fs::write(
            repo.join(".obsidian/daily-notes.json"),
            r#"{"folder":"Daily"}"#,
        )
        .unwrap();

        ro_window
            .update(cx, |_, window, cx| {
                ro_reader.update(cx, |r, cx| {
                    r.toggle_source(window, cx);
                    assert!(r.pane.editing.is_none(), "toggle_source must refuse");
                    r.open_live_preview(window, cx);
                    assert!(r.pane.editing.is_none(), "open_live_preview must refuse");
                    assert!(
                        !r.save_source_explicit(cx),
                        "explicit save must fail closed in read-only mode"
                    );
                    assert!(
                        r.save_source_for_close(cx),
                        "closing an unedited read-only window must succeed cleanly"
                    );
                    r.switch_window_mode(window, cx);
                    assert!(
                        r.single_file && r.read_only,
                        "switch_window_mode must refuse vault conversion"
                    );
                    r.new_note(None, window, cx);
                    assert!(r.creation.is_none(), "new_note must refuse");
                    r.rename_note(window, cx);
                    assert!(r.renaming.is_none(), "rename_note must refuse");
                    r.new_folder(None, window, cx);
                    assert!(r.creation.is_none(), "new_folder must refuse");
                    r.delete_note(window, cx);
                    assert!(!r.trash_pending);
                    // #3634 rejects read-only moves before checking recovery storage.
                    assert_eq!(
                        r.move_to_folder(&repo, "AGENTS.md", "docs", None, window, cx)
                            .unwrap_err()
                            .to_string(),
                        "This vault is read-only.",
                        "tree drops must stop at write admission"
                    );
                    assert!(!r.note_move_pending);
                    r.source_history(false, window, cx);
                    assert!(r.active_timeline().is_none(), "Note history must refuse");
                    assert!(
                        r.restore_source_version(original, "# Replacement", window, cx)
                            .is_err(),
                        "text history restore must refuse"
                    );
                    assert!(
                        r.restore_source_bytes(original.as_bytes(), b"raw replacement", window, cx)
                            .is_err(),
                        "byte history restore must refuse"
                    );
                    r.open_daily_note(window, cx);
                    assert!(
                        r.session_directory.is_none(),
                        "write storage must be withheld"
                    );
                    assert_eq!(r.selected_file(), "AGENTS.md");
                });
            })
            .unwrap();
        cx.run_until_parked();
        assert!(!repo.join("Daily").exists());
        assert!(!repo.join("docs/AGENTS.md").exists());
        assert_eq!(
            std::fs::read_to_string(repo.join("links.md")).unwrap(),
            "[rules](AGENTS.md)\n"
        );
        cx.update(|cx| {
            super::super::reader_open_windows::quit(cx);
            assert!(super::super::reader_open_windows::load_session_windows(&state).is_empty());
            assert!(super::super::reader_update_restart::capture(cx).is_empty());
        });
        assert_eq!(
            std::fs::read_to_string(&agents).unwrap(),
            original,
            "file on disk must remain untouched"
        );

        // Verify the UI hides the pencil (Edit) button and "Open folder as vault".
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                super::super::Reader::new(
                    super::super::Opts {
                        vault: Some(repo.clone()),
                        note: Some("AGENTS.md".into()),
                        single_file: true,
                        read_only: true,
                        session_directory: Some(state.clone()),
                        cache_base_override: Some(state.join("cache")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            Root::new(reader, window, cx)
        });
        visual.run_until_parked();
        assert!(
            visual.debug_bounds("reader-edit").is_none(),
            "Edit/pencil button must be hidden in read-only mode"
        );
        assert!(
            visual.debug_bounds("open-folder-as-vault").is_none(),
            "Open folder as vault must be hidden in read-only mode"
        );

        // Ordinary `okilum://file/` deep links remain editable (`read_only: false`).
        let link = okilum_core::deep_link::build_file_copy(
            &agents,
            &okilum_core::deep_link::Position::default(),
        )
        .unwrap();
        cx.update(|cx| open_deep_link(&link, cx));
        cx.run_until_parked();
        cx.update(|cx| {
            let editable = readers(cx)
                .into_iter()
                .find(|r| r.entity_id() != ro_reader.entity_id() && !r.read(cx).read_only);
            assert!(
                editable.is_some(),
                "ordinary okilum://file/ link must stay editable"
            );
        });
    }

    /// #1357: «Create a new vault…» names a folder in the save dialog,
    /// creates it and opens it as a vault.
    #[gpui::test]
    fn a_new_vault_is_created_and_opened(cx: &mut TestAppContext) {
        let fixture = tempfile::tempdir().unwrap();
        let path = fixture.path().join("My Notes");
        cx.update(|cx| {
            crate::test_init(cx);
            install(cx);
            cx.dispatch_action(&NewVault);
        });
        cx.run_until_parked();
        assert!(cx.did_prompt_for_new_path(), "the save dialog is shown");
        cx.simulate_new_path_selection(|_| Some(path.clone()));
        cx.run_until_parked();
        assert!(path.is_dir(), "the folder is created");
        cx.update(|cx| {
            let readers = readers(cx);
            assert_eq!(readers.len(), 1, "and opened as a vault");
            let reader = readers[0].read(cx);
            assert_eq!(reader.vault_root, path.canonicalize().unwrap());
            assert!(!reader.single_file);
        });
    }

    #[test]
    fn a_new_vault_folder_is_new_or_empty() {
        let fixture = tempfile::tempdir().unwrap();
        let fresh = fixture.path().join("Fresh");
        create_vault_folder(&fresh).unwrap();
        assert!(fresh.is_dir());
        // An empty folder that is already there is fine.
        create_vault_folder(&fresh).unwrap();
        // A folder with files in it is an existing vault: refused.
        std::fs::write(fresh.join("Note.md"), "# Note").unwrap();
        let error = create_vault_folder(&fresh).unwrap_err().to_string();
        assert!(error.contains("“Fresh” already exists"), "{error}");
        // A file, or a place that cannot be created, is refused too.
        let file = fixture.path().join("file.md");
        std::fs::write(&file, "x").unwrap();
        assert!(create_vault_folder(&file).is_err());
        assert!(create_vault_folder(&fixture.path().join("missing/Child")).is_err());
    }

    /// #1375: two windows of one vault on different notes come back each on
    /// its own note, not both on the note used last.
    #[gpui::test]
    fn two_windows_of_one_vault_come_back_on_their_own_notes(cx: &mut TestAppContext) {
        use super::super::{reader_open_windows, reader_startup, Opts};
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let amber = fixture.path().join("Amber");
        let bravo = fixture.path().join("Bravo");
        std::fs::create_dir_all(amber.join("Folder")).unwrap();
        std::fs::create_dir_all(&bravo).unwrap();
        std::fs::write(amber.join("Alpha.md"), "# Alpha").unwrap();
        std::fs::write(amber.join("Folder/Beta.md"), "# Beta").unwrap();
        std::fs::write(bravo.join("Bravo.md"), "# Bravo").unwrap();
        let amber = amber.canonicalize().unwrap();
        let bravo = bravo.canonicalize().unwrap();
        let base = Opts {
            session_directory: Some(state.clone()),
            index_dir: Some(fixture.path().join("index")),
            ..Default::default()
        };
        cx.update(|cx| {
            crate::test_init(cx);
            install(cx);
            cx.set_global(super::super::reader_history::TestSessionDirectory(
                state.clone(),
            ));
            reader_open_windows::install(state.clone(), cx);
            // As in the app: a vault opened without a note takes the one its
            // UI state names (the muninn run of #1375 failed on this).
            super::super::reader_ui_state::install(&fixture.path().join("ui-state"), cx);
            super::super::reader_ui_state::set_vault_open("new", cx);
            cx.set_global(reader_startup::ReopenBase(base.clone()));
            cx.set_quit_mode(gpui::QuitMode::Explicit);
        });
        let settle = |cx: &mut TestAppContext| {
            for _ in 0..60 {
                cx.executor()
                    .advance_clock(std::time::Duration::from_millis(100));
                cx.run_until_parked();
            }
        };
        let shown = |cx: &mut TestAppContext| {
            cx.update(|cx| {
                let mut shown: Vec<(PathBuf, String)> = readers(cx)
                    .into_iter()
                    .filter(|r| cx.windows().contains(&r.read(cx).reader_window))
                    .map(|r| {
                        (
                            r.read(cx).vault_root.clone(),
                            r.read(cx).pane.current_rel.clone(),
                        )
                    })
                    .collect();
                shown.sort();
                shown
            })
        };
        // Amber on Alpha; New Window, which then goes to Beta; then Bravo.
        cx.update(|cx| {
            open_window(
                Opts {
                    vault: Some(amber.clone()),
                    note: Some("Alpha.md".into()),
                    ..base.clone()
                },
                cx,
            )
            .unwrap()
        });
        settle(cx);
        let first = cx.update(|cx| cx.windows()[0]);
        cx.update(|cx| {
            let _ = first.update(cx, |_, window, _| window.activate_window());
            new_window(cx);
        });
        settle(cx);
        let second = cx.update(|cx| {
            readers(cx)
                .into_iter()
                .find(|r| r.read(cx).reader_window != first)
                .unwrap()
        });
        let second_window = cx.update(|cx| second.read(cx).reader_window);
        cx.update(|cx| {
            let _ = second_window.update(cx, |_, window, cx| {
                second.update(cx, |reader, cx| {
                    reader.open_note("Folder/Beta.md", None, window, cx)
                })
            });
        });
        settle(cx);
        cx.update(|cx| {
            open_window(
                Opts {
                    vault: Some(bravo.clone()),
                    ..base.clone()
                },
                cx,
            )
            .unwrap()
        });
        settle(cx);
        let expected = vec![
            (amber.clone(), "Alpha.md".to_string()),
            (amber.clone(), "Folder/Beta.md".to_string()),
            (bravo.clone(), "Bravo.md".to_string()),
        ];
        assert_eq!(shown(cx), expected, "Alpha and Beta in Amber, and Bravo");

        cx.update(reader_open_windows::quit);
        let mut recorded = reader_open_windows::load_windows(&state);
        recorded.sort();
        assert_eq!(
            recorded,
            expected
                .iter()
                .map(|(root, note)| (root.clone(), Some(note.clone())))
                .collect::<Vec<_>>(),
            "each window is recorded with its note"
        );
        cx.update(|cx| {
            for window in cx.windows() {
                let _ = window.update(cx, |_, window, _| window.remove_window());
            }
        });
        cx.run_until_parked();
        cx.update(|cx| {
            cx.set_global(reader_startup::Startup::default());
            reader_startup::launch(base.clone(), cx);
        });
        settle(cx);
        assert_eq!(shown(cx), expected, "each window is back on its own note");
        assert_eq!(cx.windows().len(), 3, "no start screen next to them");

        // A recorded note that is gone: that window opens like its vault.
        cx.update(reader_open_windows::quit);
        cx.update(|cx| {
            for window in cx.windows() {
                let _ = window.update(cx, |_, window, _| window.remove_window());
            }
        });
        cx.run_until_parked();
        std::fs::remove_file(amber.join("Alpha.md")).unwrap();
        cx.update(|cx| {
            cx.set_global(reader_startup::Startup::default());
            reader_startup::launch(base.clone(), cx);
        });
        settle(cx);
        let back = shown(cx);
        assert_eq!(back.len(), 3, "all three windows come back");
        assert!(
            back.iter().all(|(_, note)| note != "Alpha.md"),
            "the deleted note is not shown: {back:?}"
        );
        assert!(back.contains(&(amber.clone(), "Folder/Beta.md".to_string())));
    }

    /// #1335: a second window of a vault that is still loading does not hold
    /// back the vaults after it; it opens once the vault is ready.
    #[gpui::test]
    fn a_loading_vault_does_not_hold_back_the_restore(cx: &mut TestAppContext) {
        use super::super::{reader_startup, Opts};
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let roots: Vec<PathBuf> = ["Amber", "Bravo"]
            .iter()
            .map(|name| {
                let root = fixture.path().join(name);
                std::fs::create_dir_all(&root).unwrap();
                std::fs::write(root.join(format!("{name}.md")), "# Note").unwrap();
                root.canonicalize().unwrap()
            })
            .collect();
        let base = Opts {
            session_directory: Some(state.clone()),
            index_dir: Some(fixture.path().join("index")),
            ..Default::default()
        };
        cx.update(|cx| {
            crate::test_init(cx);
            install(cx);
            cx.set_global(super::super::reader_history::TestSessionDirectory(
                state.clone(),
            ));
            cx.set_quit_mode(gpui::QuitMode::Explicit);
        });
        let settle = |cx: &mut TestAppContext| {
            for _ in 0..60 {
                cx.executor()
                    .advance_clock(std::time::Duration::from_millis(100));
                cx.run_until_parked();
            }
        };
        let per_vault = |cx: &mut TestAppContext| {
            cx.update(|cx| {
                let mut roots: Vec<PathBuf> = readers(cx)
                    .into_iter()
                    .filter(|r| cx.windows().contains(&r.read(cx).reader_window))
                    .map(|r| r.read(cx).vault_root.clone())
                    .collect();
                roots.sort();
                roots
            })
        };
        cx.update(|cx| dispatch_vault(&roots[0], cx));
        settle(cx);
        let amber = cx.update(|cx| reader_of(&roots[0], cx)).unwrap();
        // Amber cannot share its session yet.
        cx.update(|cx| amber.update(cx, |reader, _| reader.incremental_initializing = true))
            .unwrap();
        let windows = roots.iter().map(|root| (root.clone(), None)).collect();
        let restoring = cx.update(|cx| reader_startup::restore_windows(windows, base.clone(), cx));
        settle(cx);
        settle(cx);
        assert_eq!(
            per_vault(cx),
            vec![roots[0].clone(), roots[1].clone()],
            "Bravo opens while Amber's second window waits"
        );
        cx.update(|cx| amber.update(cx, |reader, _| reader.incremental_initializing = false))
            .unwrap();
        settle(cx);
        assert_eq!(
            per_vault(cx),
            vec![roots[0].clone(), roots[0].clone(), roots[1].clone()],
            "Amber's second window opens once Amber is ready"
        );
        drop(restoring);
    }

    /// The window that was in front opens first and stays in front: on the
    /// M4 a second window of the open vault came up ~6 s into the launch, once
    /// the vault could share its session, and took the front from the window
    /// shown until then. Here Front.md (recorded last) is that second window.
    /// It must open first and keep the keyboard; the others open behind it
    /// after its note is painted, and Older.md, which has to share Front's
    /// session (#1335), does not hold back the single-file window.
    #[gpui::test]
    fn restore_opens_the_front_window_first_and_keeps_it_in_front(cx: &mut TestAppContext) {
        use super::super::{reader_history::TestSessionDirectory, reader_startup, Opts};
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let root = fixture.path().join("Amber");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&state).unwrap();
        for note in ["Older", "Loose", "Front"] {
            std::fs::write(root.join(format!("{note}.md")), format!("# {note}\n")).unwrap();
        }
        let root = root.canonicalize().unwrap();
        std::fs::write(
            state.join("open-windows.json"),
            serde_json::to_vec(&serde_json::json!({"version": 1,
                "roots": [&root, &root, &root],
                "notes": ["Older.md", "Loose.md", "Front.md"],
                "single_file": [false, true, false]}))
            .unwrap(),
        )
        .unwrap();
        let base = Opts {
            session_directory: Some(state.clone()),
            index_dir: Some(fixture.path().join("index")),
            ..Default::default()
        };
        cx.update(|cx| {
            crate::test_init(cx);
            install(cx);
            cx.set_global(TestSessionDirectory(state.clone()));
            super::super::reader_open_windows::install(state.clone(), cx);
            cx.set_quit_mode(gpui::QuitMode::Explicit);
            reader_startup::launch(base.clone(), cx);
        });
        let shown = |cx: &mut TestAppContext| {
            cx.update(|cx| {
                cx.windows()
                    .into_iter()
                    .filter_map(|handle| {
                        let reader = readers(cx)
                            .into_iter()
                            .find(|reader| reader.read(cx).reader_window == handle)?;
                        let reader = reader.read(cx);
                        Some((reader.pane.current_rel.clone(), reader.single_file))
                    })
                    .collect::<Vec<_>>()
            })
        };
        // The front window alone, its note painted, before any other opens.
        cx.run_until_parked();
        assert_eq!(cx.update(|cx| cx.windows().len()), 1, "{:?}", shown(cx));
        assert_eq!(shown(cx), vec![("Front.md".to_string(), false)]);
        let front = cx.update(|cx| reader_of(&root, cx)).unwrap();
        let front_window = cx.update(|cx| front.upgrade().unwrap().read(cx).reader_window);
        cx.update(|cx| {
            let front = front.upgrade().unwrap();
            let reader = front.read(cx);
            assert!(reader.document_painted, "Front.md is painted first");
            assert!(reader.shared_session.is_none());
        });
        // Its vault is not ready to share a session yet (on the M4: seconds).
        front
            .update(cx, |reader, _| reader.incremental_initializing = true)
            .unwrap();
        for _ in 0..30 {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(100));
            cx.run_until_parked();
        }
        assert_eq!(
            shown(cx),
            vec![
                ("Front.md".to_string(), false),
                ("Loose.md".to_string(), true)
            ],
            "the single-file window opens while Older.md waits for the session"
        );
        assert_eq!(cx.update(|cx| cx.active_window()), Some(front_window));
        front
            .update(cx, |reader, _| reader.incremental_initializing = false)
            .unwrap();
        for _ in 0..30 {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(100));
            cx.run_until_parked();
        }
        assert_eq!(
            shown(cx),
            vec![
                ("Front.md".to_string(), false),
                ("Loose.md".to_string(), true),
                ("Older.md".to_string(), false),
            ],
            "every window is back on its note (#1375)"
        );
        assert_eq!(
            cx.update(|cx| cx.active_window()),
            Some(front_window),
            "the late window did not take the front (#1325)"
        );
        cx.update(|cx| {
            let vault_windows: Vec<_> = readers(cx)
                .into_iter()
                .filter(|reader| !reader.read(cx).single_file)
                .collect();
            assert_eq!(vault_windows.len(), 2);
            let sessions: Vec<_> = vault_windows
                .iter()
                .map(|reader| reader.read(cx).shared_session.clone().unwrap())
                .collect();
            assert!(
                std::sync::Arc::ptr_eq(&sessions[0], &sessions[1]),
                "one vault preparation, shared by both windows (#1335)"
            );
        });
        cx.update(super::super::reader_open_windows::quit);
        assert_eq!(
            super::super::reader_open_windows::load_windows(&state).last(),
            Some(&(root.clone(), Some("Front.md".to_string()))),
            "Front.md is still recorded as the front window"
        );
    }

    /// #1049: a link to a vault name that two known vaults share opens a
    /// chooser listing both (the one without the note cannot be chosen); a
    /// newer link replaces it; choosing opens that vault on the note.
    #[gpui::test]
    fn same_name_vaults_ask_which_one_and_open_the_choice(cx: &mut TestAppContext) {
        let fixture = tempfile::tempdir().unwrap();
        let home = fixture.path().join("home/Notes");
        let work = fixture.path().join("work/Notes");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(home.join("Plan.md"), "# Plan").unwrap();
        let home = home.canonicalize().unwrap();
        let work = work.canonicalize().unwrap();
        cx.update(|cx| {
            crate::test_init(cx);
            install(cx);
            super::super::reader_ui_state::install(&fixture.path().join("ui-state"), cx);
            open_deep_link_among(
                "okilum://v/Notes/Plan.md",
                &[home.clone(), work.clone()],
                cx,
            );
        });
        cx.run_until_parked();
        let chooser = cx.update(|cx| {
            assert_eq!(cx.windows().len(), 1, "the chooser, nothing opened yet");
            assert!(cx.global::<Readers>().0.is_empty());
            cx.global::<LinkChooser>().0.expect("a chooser is shown")
        });
        let choices = cx.update(|cx| {
            chooser
                .downcast::<Root>()
                .unwrap()
                .update(cx, |root, _, cx| {
                    root.view()
                        .clone()
                        .downcast::<LinkVaultChoice>()
                        .ok()
                        .unwrap()
                        .read(cx)
                        .choices
                        .iter()
                        .map(|(root, opts)| (root.clone(), opts.is_some()))
                        .collect::<Vec<_>>()
                })
                .unwrap()
        });
        assert_eq!(choices, vec![(home.clone(), true), (work.clone(), false)]);
        // A newer link replaces the chooser: still one window.
        cx.update(|cx| {
            open_deep_link_among(
                "okilum://v/Notes/Plan.md",
                &[home.clone(), work.clone()],
                cx,
            )
        });
        cx.run_until_parked();
        let chooser = cx.update(|cx| {
            assert_eq!(cx.windows().len(), 1, "one chooser at a time");
            cx.global::<LinkChooser>().0.unwrap()
        });
        // Choosing the home vault opens it on the note and trusts it.
        let _ = cx.update(|cx| {
            chooser.update(cx, |_, window, cx| {
                cx.default_global::<LinkChooser>().0 = None;
                open_from_prompt(
                    &home,
                    super::super::Opts {
                        vault: Some(home.clone()),
                        note: Some("Plan.md".into()),
                        index_dir: Some(fixture.path().join("index")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            })
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let readers = &cx.global::<Readers>().0;
            assert_eq!(readers.len(), 1);
            assert_eq!(readers[0].1, home);
            assert!(super::super::reader_ui_state::link_trusted(&home, cx));
        });
    }

    /// #1269: a link's line lands through the entry path an OS link takes,
    /// from a cold start (a trusted vault, no window) and into the window
    /// already showing that vault. Roots are canonical, as `known_roots`
    /// makes them (verbatim `\\?\` paths on Windows).
    #[gpui::test]
    fn line_links_land_on_the_line_cold_and_in_a_running_window(cx: &mut TestAppContext) {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("Notes");
        std::fs::create_dir_all(&root).unwrap();
        // Paragraph i is block i-1 on file line 2i-1 (line 81: paragraph 41, block 40).
        let body: String = (1..=60).map(|i| format!("Paragraph {i}.\n\n")).collect();
        std::fs::write(root.join("target.md"), &body).unwrap();
        std::fs::write(root.join("other.md"), &body).unwrap();
        let root = root.canonicalize().unwrap();
        cx.update(|cx| {
            crate::test_init(cx);
            super::super::bind_keys(cx);
            install(cx);
            super::super::reader_ui_state::install(&fixture.path().join("ui-state"), cx);
            super::super::reader_ui_state::trust_for_links(&root, cx);
        });
        let settle = |cx: &mut TestAppContext| {
            for _ in 0..5 {
                cx.run_until_parked();
                cx.executor()
                    .advance_clock(std::time::Duration::from_millis(300));
            }
            cx.run_until_parked();
        };
        let landed = |cx: &mut TestAppContext| {
            cx.update(|cx| {
                let readers = &cx.global::<Readers>().0;
                assert_eq!(readers.len(), 1, "one Reader for the vault");
                let reader = readers[0].0.upgrade().unwrap();
                let reader = reader.read(cx);
                let top = reader
                    .pane
                    .content
                    .read(cx)
                    .list_state()
                    .logical_scroll_top();
                (
                    reader.pane.current_rel.clone(),
                    top.item_ix,
                    reader.link_notice.clone(),
                )
            })
        };
        let open = |link: &str, cx: &mut TestAppContext| {
            let root = root.clone();
            cx.update(|cx| open_deep_link_among(link, &[root], cx));
        };

        open("okilum://v/Notes/target.md?line=81", cx);
        settle(cx);
        assert_eq!(landed(cx), ("target.md".into(), 40, None), "cold start");

        // Positive control: without a line the running window opens a note at the top.
        open("okilum://v/Notes/other.md", cx);
        settle(cx);
        assert_eq!(landed(cx), ("other.md".into(), 0, None));

        open("okilum://v/Notes/target.md?line=81", cx);
        settle(cx);
        assert_eq!(landed(cx), ("target.md".into(), 40, None), "running window");
    }

    /// #1271: the link confirmation answers the keyboard like any dialog:
    /// Enter is Open (the vault opens and is trusted), Esc is Cancel
    /// (nothing opens). Another key leaves it waiting.
    #[gpui::test]
    fn link_confirmation_answers_enter_and_escape(cx: &mut TestAppContext) {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("Notes");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("Plan.md"), "# Plan\n").unwrap();
        let root = root.canonicalize().unwrap();
        cx.update(|cx| {
            crate::test_init(cx);
            super::super::bind_keys(cx);
            install(cx);
            super::super::reader_ui_state::install(&fixture.path().join("ui-state"), cx);
        });
        let prompt = |cx: &mut TestAppContext| {
            let known = [root.clone()];
            cx.update(|cx| open_deep_link_among("okilum://v/Notes/Plan.md", &known, cx));
            cx.run_until_parked();
            cx.update(|cx| {
                cx.global::<LinkPrompts>()
                    .0
                    .get(&root)
                    .map(|(handle, _)| *handle)
                    .expect("the link asks first")
            })
        };
        let state = |cx: &mut TestAppContext, window: AnyWindowHandle| {
            cx.update(|cx| {
                (
                    cx.windows().contains(&window),
                    cx.global::<Readers>().0.len(),
                    super::super::reader_ui_state::link_trusted(&root, cx),
                )
            })
        };

        let window = prompt(cx);
        let mut visual = gpui::VisualTestContext::from_window(window, cx);
        visual.simulate_keystrokes("a");
        cx.run_until_parked();
        assert_eq!(
            state(cx, window),
            (true, 0, false),
            "another key: still asking"
        );
        visual.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert_eq!(state(cx, window), (false, 0, false), "Esc cancels");

        let window = prompt(cx);
        let mut visual = gpui::VisualTestContext::from_window(window, cx);
        visual.simulate_keystrokes("enter");
        cx.run_until_parked();
        // The prompt closes once the vault's window exists (a 50 ms poll).
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(500));
        cx.run_until_parked();
        assert_eq!(
            state(cx, window),
            (false, 1, true),
            "Enter opens and trusts"
        );
    }

    /// #1414 native gate (link-identity-native, hosted macOS and Windows):
    /// a failed first Copy leaves everything as it was, the next Copy creates
    /// the vault's identity once without touching other metadata, the synced
    /// identity reopens the vault under another folder name (and a reopened
    /// vault copies the same id without rewriting it), a different identity is
    /// refused without opening or writing anything, and the legacy
    /// folder-name link still opens.
    #[gpui::test]
    fn issue1414_identity_first_copy_write_failure_reopen_and_mismatch(cx: &mut TestAppContext) {
        use super::super::reader_files::{copy_link, LinkScope};
        use okilum_core::vault_link_identity::{read, FILE};
        let fixture = tempfile::tempdir().unwrap();
        let make = |path: std::path::PathBuf| {
            std::fs::create_dir_all(&path).unwrap();
            std::fs::write(path.join("Plan.md"), "# Plan\n\nBody.\n").unwrap();
            path.canonicalize().unwrap()
        };
        // The same synced vault under two folder names, and an unrelated namesake.
        let first = make(fixture.path().join("machine-a").join("Obsidian Vault"));
        let second = make(fixture.path().join("machine-b").join("Brain"));
        // Named like the copying machine's folder, with its own identity.
        let namesake = make(fixture.path().join("machine-c").join("Obsidian Vault"));
        let identity = |root: &Path| root.join(FILE);
        let entries = |root: &Path| {
            let mut names: Vec<_> = std::fs::read_dir(root.join(".okilum"))
                .map(|dir| dir.map(|e| e.unwrap().file_name()).collect())
                .unwrap_or_default();
            names.sort();
            names
        };

        // Forced write failure: a file where the metadata folder belongs.
        std::fs::write(first.join(".okilum"), "not a folder").unwrap();
        let failed = copy_link(&first, "Plan.md", LinkScope::Vault, &Default::default());
        assert!(failed.is_err(), "{failed:?}");
        assert_eq!(
            std::fs::read(first.join(".okilum")).unwrap(),
            b"not a folder",
            "the obstruction is left as it was"
        );
        std::fs::remove_file(first.join(".okilum")).unwrap();

        // Other metadata with fields from a newer Okilum is never touched.
        std::fs::create_dir(first.join(".okilum")).unwrap();
        let display = br#"{"name":"Work","future":{"keep":[1,2]}}"#;
        std::fs::write(first.join(".okilum/vault.json"), display).unwrap();
        // A failure inside the folder: a directory where the identity belongs.
        std::fs::create_dir(identity(&first)).unwrap();
        assert!(copy_link(&first, "Plan.md", LinkScope::Vault, &Default::default()).is_err());
        assert!(identity(&first).is_dir(), "nothing replaced it");
        std::fs::remove_dir(identity(&first)).unwrap();
        assert_eq!(read(&first).unwrap(), None, "the failures created nothing");

        // First Copy: one identity file, the display name byte-identical.
        let link = copy_link(&first, "Plan.md", LinkScope::Vault, &Default::default()).unwrap();
        let id = read(&first).unwrap().expect("the first Copy created it");
        assert!(link.contains(&format!("vault_id={id}")), "{link}");
        assert_eq!(
            entries(&first),
            vec![
                std::ffi::OsString::from("link-identity.json"),
                std::ffi::OsString::from("vault.json")
            ],
            "no temporary leftovers"
        );
        assert_eq!(
            std::fs::read(first.join(".okilum/vault.json")).unwrap(),
            display
        );
        // A newer Okilum adds a field; every later Copy keeps the bytes.
        let synced = format!(r#"{{"version":1,"id":"{id}","future":"keep"}}"#);
        std::fs::write(identity(&first), &synced).unwrap();
        assert_eq!(
            copy_link(&first, "Plan.md", LinkScope::Vault, &Default::default()).unwrap(),
            link,
            "the same id again"
        );
        assert_eq!(std::fs::read_to_string(identity(&first)).unwrap(), synced);

        // Sync: the other machine's folder is named differently.
        std::fs::create_dir(second.join(".okilum")).unwrap();
        std::fs::write(identity(&second), &synced).unwrap();
        // A namesake with its own, different identity (the losing first Copy).
        let losing =
            copy_link(&namesake, "Plan.md", LinkScope::Vault, &Default::default()).unwrap();
        assert!(!losing.contains(&id));
        let namesake_bytes = std::fs::read(identity(&namesake)).unwrap();

        cx.update(|cx| {
            crate::test_init(cx);
            super::super::bind_keys(cx);
            install(cx);
            super::super::reader_ui_state::install(&fixture.path().join("ui-state"), cx);
            super::super::reader_ui_state::trust_for_links(&second, cx);
            super::super::reader_ui_state::trust_for_links(&namesake, cx);
        });
        let settle = |cx: &mut TestAppContext| {
            for _ in 0..5 {
                cx.run_until_parked();
                cx.executor()
                    .advance_clock(std::time::Duration::from_millis(300));
            }
            cx.run_until_parked();
        };
        let open = |cx: &mut TestAppContext| {
            cx.update(|cx| {
                readers(cx)
                    .iter()
                    .map(|r| {
                        (
                            r.read(cx).vault_root.clone(),
                            r.read(cx).pane.current_rel.clone(),
                        )
                    })
                    .collect::<Vec<_>>()
            })
        };
        let error_text = |cx: &mut TestAppContext| {
            cx.update(|cx| {
                cx.windows().iter().find_map(|handle| {
                    Some(
                        handle
                            .downcast::<Root>()?
                            .read(cx)
                            .ok()?
                            .view()
                            .clone()
                            .downcast::<OpenError>()
                            .ok()?
                            .read(cx)
                            .0
                            .clone(),
                    )
                })
            })
        };

        // Mismatch: only the namesake with another identity is known.
        cx.update(|cx| open_deep_link_among(&link, std::slice::from_ref(&namesake), cx));
        settle(cx);
        assert!(open(cx).is_empty(), "no vault is selected");
        let refusal = error_text(cx).expect("a clear refusal is shown");
        assert!(refusal.contains("different identity"), "{refusal}");
        assert_eq!(std::fs::read(identity(&namesake)).unwrap(), namesake_bytes);

        // Reopen: the synced identity finds the vault under its other name.
        cx.update(|cx| open_deep_link_among(&link, &[namesake.clone(), second.clone()], cx));
        settle(cx);
        assert_eq!(open(cx), vec![(second.clone(), "Plan.md".to_string())]);
        assert_eq!(std::fs::read_to_string(identity(&second)).unwrap(), synced);
        // Copy on the reopened vault: the same id, nothing rewritten.
        let again = copy_link(&second, "Plan.md", LinkScope::Vault, &Default::default()).unwrap();
        assert!(again.contains(&format!("vault_id={id}")), "{again}");
        assert!(again.starts_with("okilum://v/Brain/"), "{again}");
        assert_eq!(std::fs::read_to_string(identity(&second)).unwrap(), synced);
        // The legacy folder-name link still opens, in the same window.
        cx.update(|cx| {
            open_deep_link_among(
                "okilum://v/Brain/Plan.md",
                std::slice::from_ref(&second),
                cx,
            )
        });
        settle(cx);
        assert_eq!(open(cx), vec![(second.clone(), "Plan.md".to_string())]);
        assert_eq!(std::fs::read_to_string(identity(&second)).unwrap(), synced);
        assert_eq!(std::fs::read(identity(&namesake)).unwrap(), namesake_bytes);
        assert_eq!(
            std::fs::read(first.join(".okilum/vault.json")).unwrap(),
            display
        );
    }

    /// #1439: a folder seen only through a single-file view is not a known
    /// vault, so a link to its file can never open the folder as one.
    #[gpui::test]
    fn single_file_folders_are_not_known_vaults(cx: &mut TestAppContext) {
        use super::super::reader_history::ReadingHistory;
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let vault = fixture.path().join("Journey");
        let outside = fixture.path().join("Outside");
        for (root, note) in [(&vault, "Start.md"), (&outside, "Landing.md")] {
            std::fs::create_dir_all(root).unwrap();
            std::fs::write(root.join(note), "# Note\n").unwrap();
        }
        let vault = vault.canonicalize().unwrap();
        let outside = outside.canonicalize().unwrap();
        ReadingHistory::record_document_mode(&state, &vault, "Start.md", false).unwrap();
        ReadingHistory::record_document_mode(&state, &outside, "Landing.md", true).unwrap();
        cx.update(|cx| {
            crate::test_init(cx);
            install(cx);
            let known = known_roots_from(Some(&state), cx);
            assert!(known.contains(&vault), "positive control: {known:?}");
            assert!(!known.contains(&outside), "{known:?}");
            // The copied file link of the quick file opens it on its own.
            let link = okilum_core::deep_link::build_file_copy(
                &outside.join("Landing.md"),
                &Default::default(),
            )
            .unwrap();
            assert!(matches!(
                okilum_core::deep_link::resolve(
                    &okilum_core::deep_link::parse(&link).unwrap(),
                    &known,
                    &|p| p.is_file()
                ),
                okilum_core::deep_link::Resolution::SingleFile { .. }
            ));
        });
    }

    /// #1414, #1439: in a single-file view, «Copy Okilum link» and «Copy
    /// link to heading» copy links that reopen this file on its own and land
    /// on the heading; its folder never becomes a vault and nothing is
    /// written next to the file. The file link asks once for its folder.
    #[gpui::test]
    fn single_file_copied_links_reopen_the_file_and_land(cx: &mut TestAppContext) {
        use okilum_core::deep_link::{parse, resolve, Address, Position, Resolution};
        let fixture = tempfile::tempdir().unwrap();
        let journey = fixture.path().join("Journey");
        let outside = fixture.path().join("Outside");
        std::fs::create_dir_all(&journey).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(journey.join("Start.md"), "# Start\n").unwrap();
        let body: String = (1..=60).map(|i| format!("Paragraph {i}.\n\n")).collect();
        std::fs::write(
            outside.join("Landing.md"),
            // Text after the heading too, so landing can put it at the top.
            format!("# Landing\n\n{body}## Distant checkpoint\n\nQA1414_HEADING_LANDING_MARKER\n\n{body}"),
        )
        .unwrap();
        let journey = journey.canonicalize().unwrap();
        let outside = outside.canonicalize().unwrap();
        let file = outside.join("Landing.md");
        let known = [journey.clone()];
        cx.update(|cx| {
            crate::test_init(cx);
            super::super::bind_keys(cx);
            install(cx);
            super::super::reader_ui_state::install(&fixture.path().join("ui-state"), cx);
        });
        let settle = |cx: &mut TestAppContext| {
            for _ in 0..5 {
                cx.run_until_parked();
                cx.executor()
                    .advance_clock(std::time::Duration::from_millis(300));
            }
            cx.run_until_parked();
        };
        let views = |cx: &mut TestAppContext| {
            cx.update(|cx| {
                readers(cx)
                    .iter()
                    .map(|r| {
                        let r = r.read(cx);
                        (
                            r.single_file,
                            r.vault_root.clone(),
                            r.pane.current_rel.clone(),
                        )
                    })
                    .collect::<Vec<_>>()
            })
        };
        let quick = (true, outside.clone(), "Landing.md".to_string());

        // The absolute file link asks once for the folder, then opens the file.
        let first = okilum_core::deep_link::build_file_copy(&file, &Position::default()).unwrap();
        cx.update(|cx| open_deep_link_among(&first, &known, cx));
        settle(cx);
        assert!(views(cx).is_empty(), "nothing opens before consent");
        let prompt = cx.update(|cx| {
            let (handle, opts) = cx.global::<LinkPrompts>().0.get(&outside).unwrap();
            assert!(opts.single_file, "the folder is asked about, not a vault");
            *handle
        });
        gpui::VisualTestContext::from_window(prompt, cx).simulate_keystrokes("enter");
        settle(cx);
        assert_eq!(views(cx), vec![quick.clone()]);
        cx.update(|cx| assert!(!cx.windows().contains(&prompt), "the prompt closes"));

        // Copy from the quick view, as the menus do.
        let reader = cx.update(|cx| readers(cx)[0].clone());
        let window = cx.update(|cx| reader.read(cx).reader_window);
        let mut visual = gpui::VisualTestContext::from_window(window, cx);
        let (note, heading) = reader.update_in(&mut visual, |r, window, cx| {
            r.copy_document_link(window, cx);
            let note = cx.read_from_clipboard().unwrap().text().unwrap();
            r.copy_heading_link("Distant checkpoint".into(), window, cx);
            let heading = cx.read_from_clipboard().unwrap().text().unwrap();
            (note, heading)
        });
        for (link, position) in [
            (&note, Position::default()),
            (
                &heading,
                Position {
                    heading: Some("Distant checkpoint".into()),
                    ..Default::default()
                },
            ),
        ] {
            let parsed = parse(link).unwrap();
            assert!(matches!(parsed.address, Address::File(_)), "{link}");
            assert_eq!(
                resolve(&parsed, &known, &|p| p.is_file()),
                Resolution::SingleFile {
                    file: file.clone(),
                    position,
                },
                "{link}"
            );
        }

        // Redelivered exactly as copied: the file opens on its own again,
        // without asking twice, and the heading link lands on the heading.
        for (count, link) in [(2, &note), (3, &heading)] {
            cx.update(|cx| open_deep_link_among(link, &known, cx));
            settle(cx);
            let opened = views(cx);
            assert_eq!(opened.len(), count, "{link}");
            assert!(opened.iter().all(|view| *view == quick), "{opened:?}");
        }
        let landed = cx.update(|cx| {
            let reader = readers(cx).last().unwrap().clone();
            let reader = reader.read(cx);
            let block = reader
                .pane
                .outline
                .iter()
                .find(|h| h.text == "Distant checkpoint")
                .map(|h| h.target.block);
            let top = reader
                .pane
                .content
                .read(cx)
                .list_state()
                .logical_scroll_top();
            (block, top.item_ix)
        });
        assert!(landed.0.is_some_and(|block| block > 30), "{landed:?}");
        assert_eq!(Some(landed.1), landed.0, "the heading link lands on it");
        assert!(
            cx.update(|cx| !reusable_roots(cx).contains(&outside)),
            "the folder never opens as a vault"
        );
        assert!(
            !outside.join(".okilum").exists(),
            "nothing is written next to the file"
        );
        assert!(!journey.join(".okilum").exists(), "nor in the other vault");
    }

    /// #1441: an `okilum://logs` link opens the Kibana window of the one
    /// vault that saved its source, behind the same first-link consent as
    /// notes; a trusted vault opens at once; an unknown vault is refused.
    #[gpui::test]
    fn kibana_log_links_open_the_linked_vault_kibana_window(cx: &mut TestAppContext) {
        use okilum_core::remote_log::{self, discover::TimeRange, link::RemoteLink, Source};
        // The Kibana session worker wakes the test from an OS thread.
        cx.executor().allow_parking();
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("Work");
        let other = fixture.path().join("elsewhere/Work");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let root = root.canonicalize().unwrap();
        let other = other.canonicalize().unwrap();
        let state = fixture.path().join("ui-state");
        cx.update(|cx| {
            crate::test_init(cx);
            super::super::bind_keys(cx);
            install(cx);
            super::super::reader_ui_state::install(&state, cx);
        });
        let state = cx
            .update(|cx| super::super::reader_ui_state::state_directory(cx))
            .unwrap();
        let source = Source::import("Work", "https://logs.example/app/discover#/?_a=(index:events,query:(language:kuery,query:'service:checkout'),columns:!(description),sort:!(!('@timestamp',desc)))&_g=(time:(from:now-15m,to:now),refreshInterval:(pause:!f,value:5000))").unwrap();
        remote_log::save_source(&state, &root, &source).unwrap();
        let range = TimeRange {
            from: "2026-11-13T10:00:00Z".into(),
            to: "2026-11-13T10:15:00Z".into(),
        };
        let id = okilum_core::vault_link_identity::for_copy(&root).unwrap();
        let link = RemoteLink::for_view(id.parse().unwrap(), &source, &range).unwrap();
        let encoded = link.encode().unwrap();
        let known = [other.clone(), root.clone()];
        let kibana = |cx: &mut TestAppContext, vault: &Path| {
            cx.update(|cx| {
                super::super::reader_log::remote::test_window_state(vault, source.id, cx)
            })
        };

        // Control: a vault this computer never opened is refused.
        let before = cx.update(|cx| cx.windows().len());
        cx.update(|cx| open_deep_link_among(&encoded, std::slice::from_ref(&other), cx));
        cx.run_until_parked();
        assert!(kibana(cx, &root).is_none() && kibana(cx, &other).is_none());
        assert_eq!(
            cx.update(|cx| cx.windows().len()),
            before + 1,
            "only the error window opens"
        );

        // First link to an untrusted vault asks, opening nothing yet.
        cx.update(|cx| open_deep_link_among(&encoded, &known, cx));
        cx.run_until_parked();
        let prompt = cx.update(|cx| {
            cx.global::<LinkPrompts>()
                .0
                .get(&root)
                .map(|(handle, _)| *handle)
                .expect("the logs link asks first")
        });
        assert!(kibana(cx, &root).is_none(), "nothing opens before consent");
        let mut visual = gpui::VisualTestContext::from_window(prompt, cx);
        visual.simulate_keystrokes("enter");
        cx.run_until_parked();
        let (pending, message) = kibana(cx, &root).expect("Enter opens the vault's Kibana window");
        // The window consumed this link, and the Stop acknowledgement of
        // switching to it did not replace the link notice.
        assert!(
            pending.is_none() && message.contains("Linked query and fixed time range"),
            "the window applied the link: {pending:?} / {message}"
        );
        assert!(
            kibana(cx, &other).is_none(),
            "a same-named vault never wins"
        );
        cx.update(|cx| {
            assert!(!cx.windows().contains(&prompt), "the prompt closed");
            assert!(super::super::reader_ui_state::link_trusted(&root, cx));
            assert_eq!(
                cx.global::<Readers>().0.len(),
                0,
                "no Reader window for a logs link"
            );
        });

        // Trusted now: the next link reuses the Kibana window without asking.
        let windows = cx.update(|cx| cx.windows().len());
        cx.update(|cx| open_deep_link_among(&encoded, &known, cx));
        cx.run_until_parked();
        cx.update(|cx| {
            assert!(
                !cx.global::<LinkPrompts>().0.contains_key(&root),
                "no second prompt"
            );
            assert_eq!(
                cx.windows().len(),
                windows,
                "the open Kibana window is reused"
            );
        });
        cx.quit();
    }

    /// #3599: with Logs off, opening an `okilum://logs` link (saved source or
    /// Discover link) shows an inline "Logs is off" offer in the open Reader
    /// window without opening Logs silently or failing. "Not now" leaves the
    /// current note as it was; "Turn on Logs" saves Logs on and opens the
    /// linked source.
    #[gpui::test]
    fn issue3599_logs_link_with_logs_off_offers_turn_on_logs_inline(cx: &mut TestAppContext) {
        use super::super::reader_features::{self, Feature};
        use okilum_core::{
            remote_log::{self, discover::TimeRange, link::RemoteLink, Source},
            Vault,
        };
        use std::sync::Arc;

        cx.executor().allow_parking();
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("Work");
        std::fs::create_dir_all(&root).unwrap();
        let note_bytes = b"# Harbour schedule\n\nFerries leave at nine.\n";
        std::fs::write(root.join("schedule.md"), note_bytes).unwrap();
        let root = root.canonicalize().unwrap();
        let state = fixture.path().join("ui-state");
        cx.update(|cx| {
            crate::test_init(cx);
            super::super::bind_keys(cx);
            install(cx);
            super::super::reader_ui_state::install(&state, cx);
            reader_features::install(&state, cx);
        });
        assert!(!cx.update(|cx| reader_features::enabled(Feature::Logs, cx)));
        let state_dir = cx
            .update(|cx| super::super::reader_ui_state::state_directory(cx))
            .unwrap();
        let discover_url = "https://logs.example/app/discover#/?_a=(index:events,query:(language:kuery,query:'service:checkout'),columns:!(description),sort:!(!('@timestamp',desc)))&_g=(time:(from:now-15m,to:now),refreshInterval:(pause:!f,value:5000))";
        let source = Source::import("Work", discover_url).unwrap();
        remote_log::save_source(&state_dir, &root, &source).unwrap();
        let range = TimeRange {
            from: "2026-11-13T10:00:00Z".into(),
            to: "2026-11-13T10:15:00Z".into(),
        };
        let id = okilum_core::vault_link_identity::for_copy(&root).unwrap();
        let saved_link = RemoteLink::for_view(id.parse().unwrap(), &source, &range)
            .unwrap()
            .encode()
            .unwrap();
        let mut discover_link = url::Url::parse("okilum://logs?v=1").unwrap();
        discover_link
            .query_pairs_mut()
            .append_pair("vault", &id)
            .append_pair("discover", discover_url);
        let discover_link = discover_link.to_string();

        let mut reader_entity = None;
        let handle = cx.add_window(|window, cx| {
            let view = cx.new(|cx| {
                super::super::Reader::new(
                    super::super::Opts {
                        defer_loading: true,
                        vault: Some(root.clone()),
                        session_directory: Some(state.clone()),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            view.update(cx, |view, cx| {
                view.loading = None;
                view.vault_root = root.clone();
                view.vault = Arc::new(Vault::scan(&root).unwrap());
                view.open_note("schedule.md", None, window, cx);
                cx.notify();
            });
            register(view.downgrade(), root.clone(), cx);
            reader_entity = Some(view.clone());
            Root::new(view, window, cx)
        });
        cx.run_until_parked();
        let reader = reader_entity.unwrap();
        let known = [root.clone()];

        // 1. Saved-source link with Logs off: inline offer shown, no Kibana window.
        cx.update(|cx| open_deep_link_among(&saved_link, &known, cx));
        cx.run_until_parked();
        {
            let mut visual = gpui::VisualTestContext::from_window(handle.into(), cx);
            visual.run_until_parked();
            assert!(visual.debug_bounds("logs-link-offer").is_some());
            assert!(visual.update(|_, cx| {
                super::super::reader_log::remote::test_window_state(&root, source.id, cx).is_none()
            }));
            assert!(!visual.update(|_, cx| reader_features::enabled(Feature::Logs, cx)));

            // 2. "Not now" hides the offer, leaves Logs off and the current note intact.
            let dismiss = visual.debug_bounds("logs-link-offer-dismiss").unwrap();
            visual.simulate_click(dismiss.center(), Modifiers::default());
            visual.run_until_parked();
            assert!(visual.debug_bounds("logs-link-offer").is_none());
            assert!(!visual.update(|_, cx| reader_features::enabled(Feature::Logs, cx)));
            assert_eq!(
                reader.read_with(&visual, |r, _| r.pane.current_rel.clone()),
                "schedule.md"
            );
            assert_eq!(std::fs::read(root.join("schedule.md")).unwrap(), note_bytes);
            assert!(visual.update(|_, cx| {
                super::super::reader_log::remote::test_window_state(&root, source.id, cx).is_none()
            }));
        }

        // 3. Discover link also shows the inline offer while Logs is off.
        cx.update(|cx| open_deep_link_among(&discover_link, &known, cx));
        cx.run_until_parked();
        {
            let mut visual = gpui::VisualTestContext::from_window(handle.into(), cx);
            visual.run_until_parked();
            assert!(visual.debug_bounds("logs-link-offer").is_some());
            assert!(!visual.update(|_, cx| reader_features::enabled(Feature::Logs, cx)));
        }

        // 4. Replace with the saved-source link and click "Turn on Logs".
        cx.update(|cx| open_deep_link_among(&saved_link, &known, cx));
        cx.run_until_parked();
        {
            let mut visual = gpui::VisualTestContext::from_window(handle.into(), cx);
            visual.run_until_parked();
            let enable = visual.debug_bounds("logs-link-offer-enable").unwrap();
            visual.simulate_click(enable.center(), Modifiers::default());
            visual.run_until_parked();
            assert!(visual.debug_bounds("logs-link-offer").is_none());
            assert!(visual.update(|_, cx| reader_features::enabled(Feature::Logs, cx)));
            let (pending, message) = visual
                .update(|_, cx| {
                    super::super::reader_log::remote::test_window_state(&root, source.id, cx)
                })
                .expect("Turn on Logs opens the linked Kibana window");
            assert!(
                pending.is_none() && message.contains("Linked query and fixed time range"),
                "unexpected Kibana state: {pending:?} / {message}"
            );
            // Persisted to features.json.
            visual.update(|_, cx| {
                reader_features::install(&state, cx);
                assert!(reader_features::enabled(Feature::Logs, cx));
            });
        }
        cx.quit();
    }

    /// #1110: on a clean first run, opening a vault from the start screen
    /// (New Vault's `dispatch_vault`) never leaves the app without a window,
    /// and the vault opens. A plain folder pick is a folder view (#3098).
    #[gpui::test]
    fn first_run_choosing_a_vault_folder_keeps_a_window_until_it_opens(cx: &mut TestAppContext) {
        use super::super::{reader_startup, Opts};
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let root = fixture.path().join("Brain");
        std::fs::create_dir_all(root.join("Inbox")).unwrap();
        std::fs::write(root.join("Inbox/First.md"), "# First").unwrap();
        let root = root.canonicalize().unwrap();
        cx.update(|cx| {
            crate::test_init(cx);
            install(cx);
            cx.set_global(super::super::reader_history::TestSessionDirectory(
                state.clone(),
            ));
            reader_startup::launch(
                Opts {
                    session_directory: Some(state.clone()),
                    index_dir: Some(fixture.path().join("index")),
                    ..Default::default()
                },
                cx,
            );
        });
        cx.run_until_parked();
        assert_eq!(
            cx.windows().len(),
            1,
            "positive control: the start screen is shown"
        );
        let entry = cx.update(|cx| cx.windows()[0]);
        cx.update(|cx| {
            dispatch_vault(&root, cx);
            assert_eq!(
                cx.windows(),
                vec![entry],
                "the start window stays while the vault window is prepared"
            );
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(
                cx.windows().len(),
                1,
                "the vault window replaced the start window"
            );
            assert!(!cx.windows().contains(&entry));
            let readers = &cx.global::<Readers>().0;
            assert_eq!(readers.len(), 1);
            assert_eq!(readers[0].1, root, "the chosen vault is open");
        });
    }

    #[cfg(all(unix, feature = "brain"))]
    #[test]
    fn managed_startup_requires_explicit_argument() {
        assert!(!parse(&[]).unwrap().managed_workspace);
        assert!(parse(&["--managed-workspace"]).unwrap().managed_workspace);
        assert!(parse(&["--managed-workspace", "notes.md"]).is_err());
        assert!(parse(&["--managed-workspace", "--vault", "/notes"]).is_err());
        assert!(parse(&["--brain-endpoint", "127.0.0.1:44171"])
            .unwrap()
            .brain_endpoint
            .is_some());
    }

    #[cfg(not(all(unix, feature = "brain")))]
    #[test]
    fn reader_build_rejects_managed_launch_with_positive_reader_control() {
        assert!(parse(&[]).is_ok());
        assert!(parse(&["--managed-workspace"]).is_err());
        assert!(parse(&["--brain-endpoint", "127.0.0.1:99"]).is_err());
    }

    #[test]
    fn folder_picker_never_promises_read_only() {
        assert_eq!(picker_prompt(true), "Open folder");
        // Positive control: the file picker keeps its own wording.
        assert!(picker_prompt(false).starts_with("Open Markdown"));
        assert!(!picker_prompt(true).to_lowercase().contains("read-only"));
    }

    #[test]
    fn cli_picker_and_url_adapters_share_exact_intent() {
        let root =
            std::env::temp_dir().join(format!("okilum-327-adapters-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let parent =
            root.join("Library/Mobile Documents/iCloud~md~obsidian/Documents/Example Vault");
        std::fs::create_dir_all(&parent).unwrap();
        let file = parent.join("space # Ю%.md");
        std::fs::write(&file, "# Test\n").unwrap();
        let opts = parse(&[file.to_str().unwrap()]).unwrap();
        assert_eq!(opts.open_path.as_deref(), Some(file.as_path()));
        assert!(opts.vault.is_none());
        assert!(opts.index_dir.is_none());
        let intent = OpenIntent::validate(opts.open_path.as_deref().unwrap(), None, None).unwrap();
        assert_eq!(intent.note.as_deref(), Some("space # Ю%.md"));
        assert_eq!(intent.root, parent);
        let url = url::Url::from_file_path(&file).unwrap();
        assert_eq!(file_url_path(url.as_str()).unwrap(), file);
        let selected = picker_path(Ok(Some(vec![file.clone()])), false)
            .unwrap()
            .unwrap();
        assert_eq!(
            OpenIntent::validate(&selected, None, None).unwrap().note,
            intent.note
        );
        assert!(picker_path(Ok(None), false).unwrap().is_none());
        assert!(picker_path(Ok(Some(vec![])), false).is_err());
        assert!(picker_path(Ok(Some(vec![file.clone()])), true).is_err());
        assert!(picker_path(Err(anyhow::anyhow!("picker unavailable")), false).is_err());
        assert!(format!(
            "{:#}",
            picker_path(Ok(Some(vec![root.join("missing")])), true).unwrap_err()
        )
        .contains("missing or inaccessible"));
        for input in [
            "https://example.org/test.md",
            "file://remote-host/test.md",
            "file:///tmp/a.md#heading",
        ] {
            assert!(file_url_path(input).is_err(), "{input}");
        }
        for args in [
            vec!["--vault"],
            vec!["--note", "a.md"],
            vec![file.to_str().unwrap(), "--note", "different.md"],
            vec![file.to_str().unwrap(), "--brain-endpoint", "127.0.0.1:99"],
            vec![file.to_str().unwrap(), "--jump"],
            vec![file.to_str().unwrap(), file.to_str().unwrap()],
        ] {
            assert!(parse(&args).is_err(), "{args:?}");
        }
        #[cfg(all(unix, feature = "brain"))]
        {
            let managed = parse_args(
                ["--brain-endpoint", "127.0.0.1:99"].map(std::ffi::OsString::from),
                super::super::Opts {
                    vault: Some(root.clone()),
                    ..Default::default()
                },
            )
            .unwrap();
            let Command::Launch(managed) = managed else {
                panic!("expected launch")
            };
            assert_eq!(managed.brain_endpoint.unwrap().port(), 99);
            assert!(managed.vault.is_none());
        }
        let old = parse(&[
            "--vault",
            parent.to_str().unwrap(),
            "--note",
            file.file_name().unwrap().to_str().unwrap(),
            "--query",
            "Test",
            "--copy-source",
            "--index-dir",
            "/explicit/cache",
        ])
        .unwrap();
        assert_eq!(old.note, intent.note);
        assert!(old.copy_source);
        assert_eq!(old.query.as_deref(), Some("Test"));
        assert_eq!(old.index_dir, Some(PathBuf::from("/explicit/cache")));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "# Test\n");
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[gpui::test]
    fn vault_opens_coalesce_while_preparing_and_explicit_windows_share_resources(
        cx: &mut TestAppContext,
    ) {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("vault");
        let other = fixture.path().join("other");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(root.join("a.md"), "# Alpha\n").unwrap();
        std::fs::write(root.join("b.md"), "# Bravo\n").unwrap();
        std::fs::write(other.join("a.md"), "# Other\n").unwrap();
        let root = root.canonicalize().unwrap();
        cx.update(|cx| {
            crate::test_init(cx);
            install(cx);
            super::super::reader_ui_state::install(&fixture.path().join("ui-state"), cx);
            let opts = super::super::Opts {
                vault: Some(root.clone()),
                note: Some("a.md".into()),
                index_dir: Some(fixture.path().join("index")),
                ..Default::default()
            };
            // Both requests arrive before the first background preparation.
            open_window(opts.clone(), cx).unwrap();
            open_window(opts, cx).unwrap();
        });
        cx.run_until_parked();
        let first = cx.update(|cx| {
            assert_eq!(cx.windows().len(), 1);
            let first = cx.global::<Readers>().0[0].0.upgrade().unwrap();
            assert!(
                first.read(cx).searcher.is_some(),
                "full-vault positive control"
            );
            first
        });
        #[cfg(unix)]
        {
            let alias = fixture.path().join("alias");
            std::os::unix::fs::symlink(&root, &alias).unwrap();
            cx.update(|cx| dispatch_path(&alias, cx));
            cx.run_until_parked();
            assert_eq!(cx.windows().len(), 1, "symlink is the same vault");
        }
        cx.update(|cx| {
            let handle = first.read(cx).reader_window;
            handle
                .update(cx, |_, window, _| window.activate_window())
                .unwrap();
            first.update(cx, |reader, _| {
                reader.pane.properties_open = true;
                reader.recent_expanded = true;
            });
            new_window(cx);
        });
        cx.run_until_parked();
        let second = cx.update(|cx| {
            assert_eq!(cx.windows().len(), 2, "explicit New Window bypasses reuse");
            let second = cx
                .global::<Readers>()
                .0
                .last()
                .unwrap()
                .0
                .upgrade()
                .unwrap();
            assert_ne!(first.entity_id(), second.entity_id());
            assert_eq!(second.read(cx).pane.current_rel, "a.md");
            assert!(
                second.read(cx).pane.properties_open,
                "snapshot reaches duplicate restore"
            );
            assert!(second.read(cx).recent_expanded);
            assert_eq!(
                second.read(cx).pane.navigation.history,
                first.read(cx).pane.navigation.history
            );

            assert!(std::sync::Arc::ptr_eq(
                first.read(cx).shared_session.as_ref().unwrap(),
                second.read(cx).shared_session.as_ref().unwrap()
            ));
            assert!(std::sync::Arc::ptr_eq(
                first.read(cx).searcher.as_ref().unwrap(),
                second.read(cx).searcher.as_ref().unwrap()
            ));
            let handle = second.read(cx).reader_window;
            handle
                .update(cx, |_, window, cx| {
                    second.update(cx, |reader, cx| reader.open_note("b.md", None, window, cx))
                })
                .unwrap();
            second
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(first.read(cx).pane.current_rel, "a.md");
            assert_eq!(second.read(cx).pane.current_rel, "b.md");
            assert_eq!(
                first.read(cx).pane.navigation.history,
                vec!["a.md".to_string()]
            );
            assert_eq!(
                second.read(cx).pane.navigation.history,
                vec!["a.md".to_string(), "b.md".to_string()]
            );
            second.update(cx, |reader, cx| reader.record_ui_state(true, cx));
            first.update(cx, |reader, cx| reader.record_ui_state(false, cx));
            let (saved, _) = super::super::reader_ui_state::layout(&root, cx).unwrap();
            assert_eq!(
                saved.note, "b.md",
                "background sibling cannot overwrite active state"
            );
            super::super::reader_ui_state::set_reading(20., 960., cx);
            assert_eq!(super::super::reader_ui_state::font_size(cx), 20.);
            assert_eq!(super::super::reader_ui_state::reading_width(cx), 960.);
        });
        let (release, hold) = async_channel::bounded(1);
        std::fs::write(root.join("b.md"), "# Changed after first window closed\n").unwrap();
        cx.update(|cx| {
            let shared = first.read(cx).shared_session.clone().unwrap();
            shared.lock().unwrap().hold = Some(hold);
            let handle = first.read(cx).reader_window;
            handle
                .update(cx, |_, window, cx| {
                    first.update(cx, |reader, cx| {
                        reader.apply_vault_changes(
                            okilum_core::Changes {
                                changed: ["b.md".to_string()].into(),
                                ..Default::default()
                            },
                            window,
                            cx,
                        );
                    })
                })
                .unwrap();
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let handle = second.read(cx).reader_window;
            handle
                .update(cx, |_, window, _| window.activate_window())
                .unwrap();
            new_window(cx);
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(cx.windows().len(), 3);
            let third = cx
                .global::<Readers>()
                .0
                .last()
                .unwrap()
                .0
                .upgrade()
                .unwrap();
            assert_eq!(
                third.read(cx).pane.current_rel,
                "b.md",
                "attachment during a held worker uses the last published snapshot"
            );
            assert!(third.read(cx).searcher.is_some());
            let handle = third.read(cx).reader_window;
            handle
                .update(cx, |_, window, _| window.remove_window())
                .unwrap();
        });
        cx.update(|cx| {
            let handle = first.read(cx).reader_window;
            handle
                .update(cx, |_, window, _| window.remove_window())
                .unwrap();
        });
        release.try_send(()).unwrap();
        cx.run_until_parked();
        // Another sibling's poll can own the baseline while this window consumes
        // the completed publication. A refresh must survive that exact ordering.
        let shared = cx.update(|cx| second.read(cx).shared_session.clone().unwrap());
        super::super::reader_session::with_worker_baseline_detached(&shared, || {
            cx.update(|cx| {
                let handle = second.read(cx).reader_window;
                handle
                    .update(cx, |_, window, cx| {
                        second.update(cx, |reader, cx| reader.poll_shared_session(window, cx));
                    })
                    .unwrap();
            });
            cx.run_until_parked();
            cx.update(|cx| {
                assert!(
                    second
                        .read(cx)
                        .pane
                        .note_source
                        .contains("Changed after first window closed"),
                    "published document refresh cannot depend on worker-owned baseline"
                );
            });
        });
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(300));
        cx.run_until_parked();
        cx.update(|cx| {
            assert!(second
                .read(cx)
                .pane
                .note_source
                .contains("Changed after first window closed"));
            dispatch_path(&root, cx);
            open_window(
                super::super::Opts {
                    vault: Some(other),
                    index_dir: Some(fixture.path().join("other-index")),
                    ..Default::default()
                },
                cx,
            )
            .unwrap();
        });
        cx.run_until_parked();
        assert_eq!(
            cx.windows().len(),
            2,
            "existing vault focuses survivor; another vault opens independently"
        );
    }

    #[gpui::test]
    fn cold_and_warm_delivery_preserve_existing_reader(cx: &mut TestAppContext) {
        let root = std::env::temp_dir().join(format!("okilum-327-events-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("start.md"), "# Start\n\n[Go](sub/Ю.md#Landing)\n").unwrap();
        std::fs::write(root.join("sub/Ю.md"), "# Target\n\n## Landing\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for path in [root.join("start.md"), root.join("sub/Ю.md")] {
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o444)).unwrap();
            }
            for path in [&root, &root.join("sub")] {
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o555)).unwrap();
            }
        }
        // A folder's first discovered note follows filesystem enumeration order.
        // Seed the initial selection explicitly so the later file event proves
        // navigation to a different note on every filesystem.
        let state = root.with_extension("state");
        super::super::reader_history::ReadingHistory::record_usable_document(
            &state, &root, "start.md",
        )
        .unwrap();
        let before_tree = tree(&root);
        let (sender, receiver) = async_channel::unbounded();
        // Delivery before app initialization must not be lost.
        sender
            .try_send(vec![url::Url::from_file_path(&root).unwrap().into()])
            .unwrap();
        cx.update(|cx| {
            crate::test_init(cx);
            super::super::bind_keys(cx);
            install(cx);
            cx.set_global(super::super::reader_history::TestSessionDirectory(
                state.clone(),
            ));
            receive_events(receiver, cx);
        });
        cx.run_until_parked();
        let first = cx.update(|cx| {
            assert_eq!(cx.global::<Readers>().0.len(), 1);
            let first = cx.global::<Readers>().0[0].0.upgrade().unwrap();
            let reader = first.read(cx);
            assert_eq!(reader.pane.current_rel, "start.md");
            assert_eq!(reader.vault_root, root);
            first.clone()
        });
        // Finder Service / Linux directory open: delivering the folder again
        // to a warm app reuses the same vault Reader, without a picker.
        sender
            .try_send(vec![url::Url::from_file_path(&root).unwrap().into()])
            .unwrap();
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(cx.global::<Readers>().0.len(), 1);
            assert_eq!(cx.global::<Readers>().0[0].0.upgrade().unwrap(), first);
            assert!(!first.read(cx).single_file);
        });
        sender
            .try_send(vec![url::Url::from_file_path(root.join("sub/Ю.md"))
                .unwrap()
                .into()])
            .unwrap();
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(cx.global::<Readers>().0.len(), 1);
            assert_eq!(first.read(cx).pane.current_rel, "sub/Ю.md");
            assert_eq!(first.read(cx).vault_root, root);
            assert!(!first.read(cx).single_file);
        });
        // Exercise the actual watcher batch handler with enough entries for a bulk rebuild.
        let window = cx.windows()[0];
        cx.update_window(window, |_, window, cx| {
            first.update(cx, |reader, cx| {
                assert!(reader.searcher.is_some(), "index positive control");
                let index = reader.index_dir.clone();
                assert!(!index.as_ref().unwrap().starts_with(&root));
                let changes = okilum_core::Changes {
                    changed: (0..okilum_core::watch::BULK_THRESHOLD)
                        .map(|i| format!("synthetic-{i}.md"))
                        .collect(),
                    ..Default::default()
                };
                assert!(changes.is_bulk());
                reader.apply_vault_changes(changes, window, cx);
                assert_eq!(reader.index_dir, index);
                assert!(reader.searcher.is_some());
                reader.apply_vault_changes(okilum_core::Changes::default(), window, cx);
            })
        })
        .unwrap();
        let selected = picker_path(Ok(Some(vec![root.clone()])), true)
            .unwrap()
            .unwrap();
        cx.update(|cx| dispatch_path(&selected, cx));
        cx.run_until_parked();
        assert_eq!(
            tree(&root),
            before_tree,
            "file/folder opens and bulk/refresh cannot create canonical entries"
        );
        // The preceding opens must work without write access. The explicit
        // missing-note request below intentionally creates a file (#1835), so
        // restore its parent's write permission for every runner identity.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let before = cx.windows().len();
        sender
            .try_send(vec![url::Url::from_file_path(root.join("missing.md"))
                .unwrap()
                .into()])
            .unwrap();
        cx.run_until_parked();
        assert_eq!(
            cx.windows().len(),
            before,
            "creation reuses the existing Reader"
        );
        cx.update(|cx| {
            assert_eq!(
                cx.global::<Readers>().0.len(),
                1,
                "no namesake or second Reader"
            );
            let reused = cx.global::<Readers>().0[0].0.upgrade().unwrap();
            assert_eq!(reused.entity_id(), first.entity_id());
            let reader = first.read(cx);
            assert_eq!(reader.vault_root, root);
            assert_eq!(reader.pane.current_rel, "missing.md");
            assert!(
                reader.pane.editing.is_some(),
                "the newly created file opens its editor"
            );
        });
        assert_eq!(std::fs::read(root.join("missing.md")).unwrap(), b"");
        let mut after_creation = before_tree.clone();
        assert!(after_creation
            .insert(PathBuf::from("missing.md"), Some(Vec::new()))
            .is_none());
        assert_eq!(
            tree(&root),
            after_creation,
            "only the requested empty file is added"
        );

        // Keep the visible-refusal coverage on the same real OS delivery path.
        // A missing parent is never implicitly created, regardless of uid.
        sender
            .try_send(vec![url::Url::from_file_path(
                root.join("missing-parent/new.md"),
            )
            .unwrap()
            .into()])
            .unwrap();
        cx.run_until_parked();
        assert_eq!(cx.windows().len(), before + 1, "visible refusal window");
        cx.update(|cx| {
            assert_eq!(
                cx.global::<Readers>().0.len(),
                1,
                "refusal must not open a namesake"
            );
            assert_eq!(first.read(cx).pane.current_rel, "missing.md");
            let error = cx
                .windows()
                .iter()
                .find_map(|handle| {
                    handle
                        .downcast::<Root>()?
                        .read(cx)
                        .ok()?
                        .view()
                        .clone()
                        .downcast::<OpenError>()
                        .ok()
                })
                .expect("a real refusal view was shown");
            assert!(
                error.read(cx).0.contains("missing-parent"),
                "the error names the missing folder"
            );
        });
        assert!(!root.join("missing-parent").exists());
        assert_eq!(
            tree(&root),
            after_creation,
            "refusal adds no canonical entries"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("start.md")).unwrap(),
            "# Start\n\n[Go](sub/Ю.md#Landing)\n"
        );
        assert_eq!(
            std::fs::read_dir(&root).unwrap().count(),
            3,
            "no derived files in canonical folder"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for path in [&root, &root.join("sub")] {
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        std::fs::remove_dir_all(root).unwrap();
        std::fs::remove_dir_all(state).unwrap();
    }
}

#[cfg(all(test, unix, feature = "brain"))]
pub(crate) fn reader_locations(cx: &App) -> Vec<(PathBuf, String)> {
    cx.global::<Readers>()
        .0
        .iter()
        .filter_map(|(reader, root)| {
            reader
                .upgrade()
                .map(|reader| (root.clone(), reader.read(cx).pane.current_rel.clone()))
        })
        .collect()
}

/// Reopen every live window, including quick viewers, from its current target.
#[cfg(any(windows, target_os = "linux", test))]
pub(crate) fn update_restart_args(cx: &App) -> anyhow::Result<Vec<std::ffi::OsString>> {
    Ok(super::reader_update_restart::arguments(cx))
}

#[cfg(test)]
mod destination_tests {
    use super::*;
    use ::core::prelude::v1::test;

    /// #3144: Windows lists Cancel last; macOS and GNOME list it first.
    #[test]
    fn cancel_is_last_only_where_the_platform_puts_it_last() {
        use Destination::*;
        assert_eq!(destination_order(true), [Current, New, Cancel]);
        assert_eq!(destination_order(false), [Cancel, Current, New]);
    }

    /// #3144 review: under Linux client-side decorations gpui-kit's frame
    /// keeps a 20 px shadow and a 1 px border inside the viewport and clips
    /// below them. The fitted height must leave the padding inside that
    /// frame. The test window reports server decorations only, so the
    /// client cases are checked on the height function itself.
    #[test]
    fn the_fitted_height_keeps_the_padding_inside_a_client_side_frame() {
        use gpui::{Decorations, Tiling};
        let bottom = px(140.);
        let shadow = px(20.);
        // Server decorations (Windows, macOS, X11 SSD): no frame inside.
        assert_eq!(fitted_height(bottom, px(0.), Decorations::Server), px(156.));
        // Floating CSD window: the visible frame ends shadow + border above
        // the viewport's bottom, and the last control's padding is inside it.
        let floating = Decorations::Client {
            tiling: Tiling::default(),
        };
        let height = fitted_height(bottom, shadow, floating);
        let visible_bottom = height - shadow - FRAME_BORDER;
        assert!(visible_bottom >= bottom + DESTINATION_PADDING, "{height:?}");
        assert_eq!(height, px(177.));
        // Control: the server formula would clip the buttons' bottom 5 px.
        assert!(
            fitted_height(bottom, px(0.), Decorations::Server) - shadow - FRAME_BORDER < bottom
        );
        // Bottom edge tiled: gpui-kit draws neither shadow nor border there.
        let tiled = Decorations::Client {
            tiling: Tiling {
                bottom: true,
                ..Tiling::default()
            },
        };
        assert_eq!(fitted_height(bottom, px(0.), tiled), px(156.));
    }

    /// #3144 (Windows 11, tester screenshot): the prompt was 600×400 around
    /// four controls, Cancel came first and the checkbox sat on its own row.
    /// The test text system gives every glyph 0.6 em, wider than Segoe UI.
    #[gpui::test]
    fn the_destination_prompt_is_as_tall_as_its_controls_with_the_checkbox_on_the_button_row(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            crate::test_init(cx);
            // The app's 14 px chrome font, not gpui-component's 16 px default.
            super::super::brand::apply_theme(cx);
        });
        let opts = super::super::Opts {
            vault: Some(PathBuf::from("/vaults/Obsidian Vaults")),
            ..Default::default()
        };
        let (_, visual) = cx.add_window_view(|window, cx| {
            // A dropped source: the prompt shows its extra «window was closed» line.
            let view = cx.new(|cx| VaultDestination::new(WeakEntity::new_invalid(), opts, cx));
            Root::new(view, window, cx)
        });
        // The opening width and the narrowest the window allows, each from
        // the old 400 px height the prompt inherited.
        for width in [DESTINATION_WIDTH, DESTINATION_MIN_WIDTH] {
            visual.simulate_resize(size(width, px(400.)));
            visual.update(|window, _| window.refresh());
            visual.run_until_parked();
            let mut bounds = |id: &'static str| {
                visual
                    .debug_bounds(id)
                    .unwrap_or_else(|| panic!("{id} at {width:?}"))
            };
            let question = bounds("vault-destination-question");
            let remember = bounds("vault-destination-remember");
            let [cancel, current, new] = [
                "vault-destination-cancel",
                "vault-destination-current",
                "vault-destination-new",
            ]
            .map(&mut bounds);

            // Every control, label included, stays inside the padding.
            for control in [question, remember, cancel, current, new] {
                assert!(
                    control.left() >= DESTINATION_PADDING
                        && control.right() <= width - DESTINATION_PADDING,
                    "{control:?} outside a {width:?} window"
                );
            }

            // Order follows the platform: on Windows Cancel is the rightmost.
            let mut by_x = [
                (cancel.left(), Destination::Cancel),
                (current.left(), Destination::Current),
                (new.left(), Destination::New),
            ];
            by_x.sort_by_key(|(x, _)| *x);
            assert_eq!(
                by_x.map(|(_, choice)| choice),
                destination_order(cfg!(windows))
            );
            // The buttons stay one row, right-aligned.
            for button in [cancel, current] {
                assert_eq!(button.center().y, new.center().y);
            }
            let rightmost = cancel.right().max(current.right()).max(new.right());
            assert!(
                rightmost >= width - DESTINATION_PADDING - px(1.),
                "{rightmost:?}"
            );

            // The checkbox lines up with the text on the left.
            assert_eq!(remember.left(), question.left());
            if width == DESTINATION_WIDTH {
                // At the opening width it shares the buttons' row.
                for button in [cancel, current, new] {
                    assert!(remember.right() < button.left(), "{remember:?} {button:?}");
                    assert!(
                        (remember.center().y - button.center().y).abs() <= px(1.),
                        "checkbox {remember:?} off the button row {button:?}"
                    );
                }
            }

            // The window ends one padding below the last control.
            let size_now = visual.update(|window, _| window.bounds().size);
            let bottom = cancel.bottom().max(current.bottom()).max(new.bottom());
            let expected = visual.update(|window, _| {
                fitted_height(
                    bottom,
                    gpui_component::window_paddings(window).bottom,
                    window.window_decorations(),
                )
            });
            assert_eq!(size_now.height, expected);
            assert!(size_now.height >= bottom + DESTINATION_PADDING);
            assert!(size_now.height < px(300.), "{size_now:?}");
        }
    }

    #[gpui::test]
    fn replace_vault_awaits_durable_flush_and_aborts_on_failure(cx: &mut TestAppContext) {
        use super::super::{reader_ui_state, Opts};
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let roots: Vec<_> = ["first", "second", "third"]
            .into_iter()
            .map(|name| {
                let root = fixture.path().join(name);
                std::fs::create_dir(&root).unwrap();
                std::fs::write(root.join("note.md"), format!("# {name}")).unwrap();
                std::fs::write(root.join("other.md"), "# Other").unwrap();
                root.canonicalize().unwrap()
            })
            .collect();
        cx.update(|cx| {
            crate::test_init(cx);
            install(cx);
            reader_ui_state::install(&state, cx);
            reader_ui_state::set_vault_open("current", cx);
            finish_open(
                Ok(Opts {
                    vault: Some(roots[0].clone()),
                    note: Some("other.md".into()),
                    ..Default::default()
                }),
                cx,
            );
        });
        cx.run_until_parked();
        let (source, original) = cx.update(|cx| {
            let r = readers(cx).pop().unwrap();
            (r.downgrade(), r.read(cx).reader_window)
        });
        let blocked = cx.update(|cx| reader_ui_state::block_flush_async_for_test(cx).unwrap());
        cx.update(|cx| {
            replace_vault(
                source.clone(),
                Opts {
                    vault: Some(roots[1].clone()),
                    ..Default::default()
                },
                cx,
            );
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let reader = source.upgrade().unwrap();
            assert_eq!(
                reader.read(cx).vault_root,
                roots[0],
                "switch must not complete while outgoing UI state flush is blocked"
            );
            original
                .update(cx, |_, window, cx| {
                    reader.update(cx, |reader, cx| {
                        reader.open_note("note.md", None, window, cx)
                    });
                })
                .unwrap();
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(
                source.upgrade().unwrap().read(cx).selected_file(),
                "note.md"
            )
        });
        drop(blocked);
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(
                source.upgrade().unwrap().read(cx).vault_root,
                roots[1],
                "switch completes once outgoing flush commits"
            );
            assert_eq!(source.upgrade().unwrap().read(cx).reader_window, original);
        });
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(state.join("reader-ui.json")).unwrap()).unwrap();
        assert_eq!(
            saved["vaults"][roots[0].to_string_lossy().as_ref()]["note"],
            "note.md",
            "the note opened during the blocked flush reached disk before the debounce fired"
        );
        // Failed flush must show an error window and refuse to replace the outgoing vault.
        let lock = state.join("reader-ui.lock");
        let _ = std::fs::remove_file(&lock);
        std::fs::create_dir(&lock).unwrap();
        let before_windows = cx.update(|cx| cx.windows().len());
        cx.update(|cx| {
            reader_ui_state::set_vault_open("window", cx);
            replace_vault(
                source.clone(),
                Opts {
                    vault: Some(roots[2].clone()),
                    ..Default::default()
                },
                cx,
            );
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(
                source.upgrade().unwrap().read(cx).vault_root,
                roots[1],
                "failed durable flush must not replace the outgoing vault"
            );
            assert!(
                cx.windows().len() > before_windows,
                "failed flush must display an error window"
            );
            for handle in cx.windows() {
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            }
        });
    }

    #[gpui::test]
    fn replace_vault_reports_uninitialized_ui_state_store(cx: &mut TestAppContext) {
        use super::super::{reader_ui_state, Opts};
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        std::fs::create_dir(&state).unwrap();
        std::fs::write(state.join("reader-ui.json"), "invalid JSON").unwrap();
        let first = fixture.path().join("first");
        let second = fixture.path().join("second");
        for root in [&first, &second] {
            std::fs::create_dir(root).unwrap();
            std::fs::write(root.join("note.md"), "# Note").unwrap();
        }
        let first = first.canonicalize().unwrap();
        cx.update(|cx| {
            crate::test_init(cx);
            install(cx);
            reader_ui_state::install(&state, cx);
            assert!(reader_ui_state::block_flush_async_for_test(cx).is_none());
            finish_open(
                Ok(Opts {
                    vault: Some(first.clone()),
                    ..Default::default()
                }),
                cx,
            );
        });
        cx.run_until_parked();
        let (source, before_windows) = cx.update(|cx| {
            let reader = readers(cx).pop().unwrap();
            assert_eq!(reader.read(cx).vault_root, first);
            let before_windows = cx.windows().len();
            replace_vault(
                reader.downgrade(),
                Opts {
                    vault: Some(second.canonicalize().unwrap()),
                    ..Default::default()
                },
                cx,
            );
            (reader, before_windows)
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert!(
                cx.windows().len() > before_windows,
                "uninitialized UI state must display a switch error"
            );
            assert_eq!(source.read(cx).vault_root, first);
            for handle in cx.windows() {
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            }
        });
    }
}
