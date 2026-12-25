//! Validated, local-only Reader entry points. Validation never creates files.
use std::path::{Path, PathBuf};

use anyhow::{bail, Context as _, Result};

mod missing_note;
#[cfg(all(feature = "reader-test-support", not(test)))]
pub use missing_note::fixture as missing_note_fixture;
/// Entry points for the open/launch integration harness (epic #3241).
#[cfg(all(feature = "reader-test-support", not(test)))]
pub mod fixture;
pub(crate) use missing_note::resolve_explicit_path;

pub(crate) use okilum_shell_viewers::reader_open_intent::OpenIntent;
pub(super) use okilum_shell_viewers::reader_open_intent::{
    enclosing_link_vault, resolve_requested_path,
};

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
    okilum_shell_platform::reader_cache::cache_base()
}

#[cfg(all(feature = "reader-test-support", not(test)))]
fn cache_base_with(isolated_state: Option<PathBuf>) -> Result<PathBuf> {
    okilum_shell_platform::reader_cache::cache_base_with(isolated_state)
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
    #[cfg(any(test, feature = "reader-test-support"))]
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

use gpui::*;
use gpui_component::{Root, TitleBar};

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
        gpui::key_binding(file_key, OpenFile, None),
        gpui::key_binding(folder_key, OpenFolder, None),
        // Secondary fallback from #3436; bound first so NEW_SCRATCH_KEY
        // has highest precedence in menus, tooltips and hints (#3458).
        gpui::key_binding("secondary-f7", super::NewUntitled, None),
        gpui::key_binding(NEW_SCRATCH_KEY, super::NewUntitled, None),
    ]);
    #[cfg(target_os = "macos")]
    cx.bind_keys([gpui::key_binding("cmd-shift-n", NewWindow, None)]);
    #[cfg(not(target_os = "macos"))]
    cx.bind_keys([gpui::key_binding("ctrl-shift-n", NewWindow, None)]);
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

pub(crate) use okilum_shell_kit::open_prompts::{
    create_vault_folder, picker_path, ControlsPresentation,
};
use okilum_shell_kit::open_prompts::{picker_prompt, LinkConfirm, LogsLinkOfferView, OpenError};

pub(crate) fn controls(presentation: ControlsPresentation) -> impl IntoElement {
    okilum_shell_kit::open_prompts::controls(presentation, pick)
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
    // `okilum://dashboard` opens the vault's Пульт (#3582). It supersedes
    // startup only once a vault window can take it: at a cold start the
    // launch's own vault window is where it opens (#4148).
    if okilum_core::control_plane::view::is_dashboard_link(link) {
        open_vault_dashboard_link(cx);
        return;
    }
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
            anyhow::anyhow!(
                "Open your vault in Okilum first; the topic link opens in its Dashboard."
            ),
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

/// The most recent vault window whose vault has a Пульт, otherwise the most
/// recent vault window (which then says the vault has none).
fn open_vault_dashboard_link(cx: &mut App) {
    let windows: Vec<_> = readers(cx)
        .into_iter()
        .filter(|reader| {
            let reader = reader.read(cx);
            !reader.single_file && cx.windows().contains(&reader.reader_window)
        })
        .collect();
    let reader = windows
        .iter()
        .rev()
        .find(|reader| {
            reader
                .read(cx)
                .project_navigation
                .t3
                .start_dashboard
                .is_some()
        })
        .or(windows.last())
        .cloned();
    let Some(reader) = reader else {
        return defer_dashboard_link(cx);
    };
    super::reader_startup::supersede(cx);
    let handle = reader.read(cx).reader_window;
    let _ = handle.update(cx, |_, window, cx| {
        window.activate_window();
        reader.update(cx, |reader, cx| reader.open_vault_dashboard(window, cx));
    });
}

/// An `okilum://dashboard` link that arrived before any vault window was up
/// (#4148). It lives only while a launch or a loading vault window will take
/// it: the first vault window to restore its state, an explicit open, or the
/// end of a launch without a vault window clears it.
#[derive(Default)]
pub(crate) struct PendingDashboardLink(pub(crate) bool);
impl Global for PendingDashboardLink {}

/// Whether a dashboard link is waiting for this vault window; clears it.
pub(crate) fn take_pending_dashboard_link(cx: &mut App) -> bool {
    cx.try_global::<PendingDashboardLink>()
        .is_some_and(|pending| pending.0)
        && std::mem::take(&mut cx.global_mut::<PendingDashboardLink>().0)
}

pub(crate) fn clear_pending_dashboard_link(cx: &mut App) {
    if cx.has_global::<PendingDashboardLink>() {
        cx.global_mut::<PendingDashboardLink>().0 = false;
    }
}

/// Clears a pending dashboard link that no vault window is coming for.
pub(crate) fn drop_unclaimed_dashboard_link(cx: &mut App) {
    if !vault_window_opening(cx) {
        clear_pending_dashboard_link(cx);
    }
}

/// A full-vault Reader window exists, published or still loading.
fn vault_window_opening(cx: &App) -> bool {
    cx.windows().into_iter().any(|handle| {
        handle
            .downcast::<Root>()
            .and_then(|root| root.read(cx).ok())
            .and_then(|root| root.view().clone().downcast::<super::Reader>().ok())
            .is_some_and(|reader| !reader.read(cx).single_file)
    })
}

/// What a dashboard link does when no published vault window can take it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ColdDashboard {
    /// Startup is still choosing the vault; its window takes the link.
    AwaitStartup,
    /// A vault window is loading; it takes the link once it restores.
    AwaitWindow,
    /// The start screen is up: bring it forward, nothing waits.
    ShowStart,
    /// Only other windows (a single file, logs, an error) are up: say so.
    Refuse,
    /// Nothing is running: start like a plain launch (the last vault).
    Launch,
}

impl ColdDashboard {
    /// Whether a vault window will take the link later.
    pub(crate) fn waits(&self) -> bool {
        matches!(self, Self::AwaitStartup | Self::AwaitWindow | Self::Launch)
    }
}

pub(crate) fn cold_dashboard(
    launching: bool,
    vault_opening: bool,
    start_window: bool,
    windows: usize,
) -> ColdDashboard {
    if launching {
        ColdDashboard::AwaitStartup
    } else if vault_opening {
        ColdDashboard::AwaitWindow
    } else if start_window {
        ColdDashboard::ShowStart
    } else if windows > 0 {
        ColdDashboard::Refuse
    } else {
        ColdDashboard::Launch
    }
}

/// A cold start through `okilum://dashboard` (macOS open-URL event or the
/// Linux `%u` argument) opens the last vault and its Пульт, never an error
/// window (#4148).
fn defer_dashboard_link(cx: &mut App) {
    let startup = cx.try_global::<super::reader_startup::Startup>();
    let launching = startup.is_some_and(|startup| startup.launching());
    let entry = startup.and_then(|startup| startup.entry_window());
    let base = cx
        .try_global::<super::reader_startup::ReopenBase>()
        .map(|base| base.0.clone());
    let mut action = cold_dashboard(
        launching,
        vault_window_opening(cx),
        entry.is_some(),
        cx.windows().len(),
    );
    if action == ColdDashboard::Launch && base.is_none() {
        action = ColdDashboard::Refuse;
    }
    if let Some(trace) = super::reader_diagnostics::trace(cx) {
        trace.event(
            "dashboard_link_deferred",
            serde_json::json!({ "action": format!("{action:?}") }),
        );
    }
    cx.set_global(PendingDashboardLink(action.waits()));
    match action {
        ColdDashboard::AwaitStartup | ColdDashboard::AwaitWindow => {}
        ColdDashboard::ShowStart => {
            if let Some(entry) = entry {
                let _ = entry.update(cx, |_, window, _| window.activate_window());
            }
        }
        ColdDashboard::Refuse => show_error(
            anyhow::anyhow!("Open your vault in Okilum first; the link opens its Dashboard."),
            cx,
        ),
        ColdDashboard::Launch => {
            cx.set_global(super::reader_startup::Startup::default());
            if let Some(base) = base {
                super::reader_startup::launch(base, cx);
            }
        }
    }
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
    #[cfg(any(test, feature = "reader-test-support"))]
    let state = state.or_else(|| super::reader_window_state::test_session_directory(cx));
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
    #[cfg(any(test, feature = "reader-test-support"))]
    let state = state.or_else(|| super::reader_window_state::test_session_directory(cx));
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
            #[cfg(any(test, feature = "reader-test-support"))]
            cache_base_override: super::reader_window_state::unit_test_defaults(cx)
                .then(|| directory.join("cache")),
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

use okilum_shell_kit::open_prompts::{
    DESTINATION_HEIGHT, DESTINATION_MIN_WIDTH, DESTINATION_WIDTH,
};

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
    cx.spawn(async move |cx| {
        if let Err(error) = result.await {
            cx.update(|cx| show_error(error, cx));
        }
    })
    .detach();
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
        okilum_shell_kit::open_prompts::vault_destination(
            &self.focus,
            self.opts.vault.as_deref(),
            source_is_open,
            self.remember,
            |this, current, window, cx| this.answer(current, window, cx),
            |this, value| this.remember = value,
            cx,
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
    let task = open_reader_window(opts, shared, duplicate_options, None, cx);
    cx.spawn(async move |cx| {
        if let Err(error) = task.await {
            cx.update(|cx| show_error(error, cx));
        }
    })
    .detach();
    Ok(())
}

/// `create_window`, returning a task that yields the new window handle. With `behind`,
/// the window is a restored one opened after the front window: it is shown behind
/// that window and does not take the keyboard from it.
pub(crate) fn open_reader_window(
    opts: super::Opts,
    shared: Option<super::reader_session::Shared>,
    duplicate_options: Option<WindowOptions>,
    behind: Option<AnyWindowHandle>,
    cx: &mut App,
) -> Task<Result<AnyWindowHandle>> {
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
    // GPUI 0.3 opens the window from a task, so the whole open is timed from
    // here and the first draw ends when that task returns, after its draw.
    let native = super::reader_diagnostics::phase(cx, "native_window_open");
    let platform = super::reader_diagnostics::phase(cx, "window_platform_create");
    let first_draw = std::rc::Rc::new(std::cell::RefCell::new(None));
    let first_draw_slot = first_draw.clone();
    let opened = cx.open_window(options, move |window, cx| {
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
        *first_draw_slot.borrow_mut() = super::reader_diagnostics::phase(cx, "window_first_draw");
        root
    });
    cx.spawn(async move |cx| {
        let opened = opened.await;
        drop(first_draw.borrow_mut().take());
        drop(native);
        let window = opened?;
        let handle: AnyWindowHandle = window.into();
        cx.update(|cx| {
            if let Some(reader) = super::reader_startup::reader_in(handle, cx) {
                let _ = handle.update(cx, |_, window, cx| {
                    reader.update(cx, |reader, cx| reader.stage_first_after_draw(window, cx));
                });
            }
            super::reader_startup::retire(cx);
            match behind {
                Some(front) => super::window_state::reveal_behind(handle, front, cx),
                None => {
                    super::window_state::reveal(handle, cx);
                    cx.activate(true);
                }
            }
        });
        Ok(handle)
    })
}

fn new_window(cx: &mut App) {
    let active = cx.active_window();
    let open = cx.windows();
    // The front vault window. With a single-file window in front, New Window
    // opens another window of the vault that holds its file, else of the
    // most recent vault window, else of the folder or file itself (#4302).
    let readers = readers(cx);
    // Not read through the window: a shortcut runs while it is borrowed.
    let last = cx
        .try_global::<LastReader>()
        .and_then(|last| last.0.clone());
    let folder = readers
        .iter()
        .filter(|reader| open.contains(&reader.read(cx).reader_window))
        .filter(|reader| reader.read(cx).single_file)
        .max_by_key(|reader| {
            let front = Some(reader.read(cx).reader_window) == active;
            (front, last.as_ref() == Some(&reader.downgrade()))
        })
        .cloned();
    let front_folder = folder
        .as_ref()
        .map(|reader| reader.read(cx))
        .filter(|reader| Some(reader.reader_window) == active)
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
    if let Some(source) = front.or(holding).or(recent) {
        duplicate_window(source, None, cx).detach();
    } else if let Some(source) = folder {
        cx.defer(move |cx| duplicate_folder_window(&source, cx));
    }
}

/// Another window of a folder view or a single file (#4302). It has no session
/// to share: the new window reads the same folder and shows the same file.
fn duplicate_folder_window(source: &Entity<super::Reader>, cx: &mut App) {
    let reader = source.read(cx);
    if reader.scratch_storage {
        let message = "Save this draft as a file before opening it in another window.";
        return show_error(anyhow::anyhow!(message), cx);
    }
    let opts = super::Opts {
        vault: Some(reader.vault_root.clone()),
        note: Some(reader.selected_file().to_owned()).filter(|note| !note.is_empty()),
        single_file: true,
        read_only: reader.read_only,
        prefer_quick_viewer: true,
        session_directory: reader.session_directory.clone(),
        use_html: reader.pane.use_html,
        ..Default::default()
    };
    let options = reader.reader_window.update(cx, |_, window, cx| {
        super::window_state::duplicate_options(window_options(cx), window, cx)
    });
    if let Err(error) = create_window(opts, None, options.ok(), cx) {
        show_error(error, cx);
    }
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
                    let task = open_reader_window(opts, Some(session), Some(options), behind, cx);
                    cx.spawn(async move |cx| {
                        if let Err(error) = task.await {
                            cx.update(|cx| show_error(error, cx));
                        }
                    })
                    .detach();
                    true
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
    let result = cx.open_window(options, move |window, cx| {
        window.set_window_title("Okilum — Open link");
        let view = cx.new(|cx| LinkConfirm {
            root: view_root,
            name,
            single_file,
            focus: cx.focus_handle(),
            answer: answer_link_vault,
        });
        // Focused from the start, so Enter and Esc answer it (#1271).
        view.read(cx).focus.clone().focus(window, cx);
        cx.new(|cx| Root::new(view, window, cx))
    });
    cx.spawn(async move |cx| match result.await {
        Ok(handle) => {
            cx.update(|cx| {
                cx.global_mut::<LinkPrompts>()
                    .0
                    .insert(root, (handle.into(), opts));
            });
        }
        Err(error) => {
            cx.update(|cx| show_error(error, cx));
        }
    })
    .detach();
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
    let result = cx.open_window(options, move |window, cx| {
        window.set_window_title("Okilum — Open link");
        let view = cx.new(|_| LinkVaultChoice {
            vault,
            choices,
            open: open_link_choice,
            cancel: cancel_link_choice,
        });
        cx.new(|cx| Root::new(view, window, cx))
    });
    cx.spawn(async move |cx| match result.await {
        Ok(handle) => {
            cx.update(|cx| {
                cx.global_mut::<LinkChooser>().0 = Some(handle.into());
            });
        }
        Err(error) => {
            cx.update(|cx| show_error(error, cx));
        }
    })
    .detach();
}

type LinkVaultChoice = okilum_shell_kit::open_prompts::LinkVaultChoice<super::Opts>;

fn open_link_choice(root: &Path, opts: super::Opts, window: &mut Window, cx: &mut App) {
    cx.default_global::<LinkChooser>().0 = None;
    let mut opts = opts;
    opts.reusable_roots = reusable_roots(cx);
    open_from_prompt(root, opts, window, cx)
}

fn cancel_link_choice(window: &mut Window, cx: &mut App) {
    cx.default_global::<LinkChooser>().0 = None;
    window.remove_window()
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
    let result = cx.open_window(options, move |window, cx| {
        window.set_window_title("Okilum \u{2014} Logs is off");
        let view = cx.new(|cx| LogsLinkOfferView {
            focus: cx.focus_handle(),
            answer: answer_logs_link_offer,
        });
        view.read(cx).focus.clone().focus(window, cx);
        cx.new(|cx| Root::new(view, window, cx))
    });
    cx.spawn(async move |cx| match result.await {
        Ok(handle) => {
            cx.update(|cx| {
                cx.global_mut::<LogsLinkOfferPrompt>().0 = Some((handle.into(), root, link));
            });
        }
        Err(error) => {
            cx.update(|cx| show_error(error, cx));
        }
    })
    .detach();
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
            super::reader_features::enable_failed(super::reader_features::Feature::Logs),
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
    show_error_window(error, cx).detach();
}

/// `show_error`, returning the task that opens the error window. GPUI 0.3 opens
/// windows from a task, so a caller that counts windows awaits it first.
pub(crate) fn show_error_window(error: anyhow::Error, cx: &mut App) -> Task<()> {
    diagnostic_error!("Cannot open document: {error:#}");
    let message = open_error_text(&error);
    let (options, frame_key) = super::window_state::prepare(window_options(cx), "open-error", cx);
    let result = cx.open_window(options, move |window, cx| {
        window.set_window_title("Okilum — Cannot open document");
        let view = cx.new(|_| OpenError(message, pick));
        let root = cx.new(|cx| Root::new(view, window, cx));
        super::window_state::track(&root, frame_key, window, cx);
        root
    });
    cx.spawn(async move |cx| match result.await {
        Ok(handle) => {
            cx.update(|cx| super::window_state::reveal(handle.into(), cx));
        }
        Err(error) => diagnostic_error!("Cannot show open failure: {error:#}"),
    })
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

#[cfg(all(any(test, feature = "reader-test-support"), unix, feature = "brain"))]
#[cfg_attr(test, allow(dead_code))]
pub fn reader_locations(cx: &App) -> Vec<(PathBuf, String)> {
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
