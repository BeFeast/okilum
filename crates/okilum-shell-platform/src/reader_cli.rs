//! Reader CLI and native relaunch arguments, independent of live windows.
use crate::open_request::{file_url_path, has_scheme};
use crate::reader_instance::{parse_reopen, restart_landings, Request};
use anyhow::{bail, Context as _, Result};
use okilum_core::deep_link::Position;
use okilum_shell_kit::reader_open_windows::RestartWindow;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

#[derive(Default)]
pub struct Options {
    pub restart_windows: Vec<RestartWindow>,
    pub restart_landings: Vec<Option<Position>>,
    pub reopen: Vec<Request>,
    pub update_restart_attempt: Option<String>,
    pub vault: Option<PathBuf>,
    pub new_draft: bool,
    pub single_file: bool,
    pub index_dir: Option<PathBuf>,
    pub note: Option<String>,
    pub query: Option<String>,
    pub managed_workspace: bool,
    pub brain_endpoint: Option<SocketAddr>,
    pub use_html: bool,
    pub jump: bool,
    pub copy_source: bool,
    pub no_history: bool,
    pub link: Option<String>,
    pub extra_logs: Vec<PathBuf>,
    pub open_path: Option<PathBuf>,
}

pub enum Command<T> {
    Help,
    Launch(Box<T>),
    /// Remove this user's Okilum data, keeping vaults (#974).
    UninstallData {
        assume_yes: bool,
    },
    /// Print what the binary was built with, for QA tooling (#1043).
    BuildInfo,
}

pub fn parse_args(
    args: impl IntoIterator<Item = std::ffi::OsString>,
    mut opts: Options,
    managed_launch_available: bool,
) -> Result<Command<Options>> {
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
                    opts.restart_windows.push(RestartWindow::Vault {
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
                    opts.restart_windows.push(RestartWindow::Quick {
                        root,
                        note: Some(note).filter(|note| !note.is_empty()),
                    });
                    continue;
                }
                Some("--restore-file-window") => {
                    opts.restart_windows.push(RestartWindow::File {
                        path: PathBuf::from(value()?),
                    });
                    continue;
                }
                Some("--reopen") => {
                    let requests = parse_reopen(&value()?)?;
                    if let Some(landings) = restart_landings(&requests) {
                        opts.restart_landings = landings;
                    } else {
                        opts.reopen = requests;
                    }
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
    if !managed_launch_available && (opts.brain_endpoint.is_some() || opts.managed_workspace) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_single_file_clears_inherited_vault_and_accepts_literal_path() {
        let defaults = Options {
            vault: Some("inherited".into()),
            no_history: true,
            ..Default::default()
        };
        let args = ["--single-file", "--", "--note"].map(Into::into);
        let Command::Launch(opts) = parse_args(args, defaults, false).unwrap() else {
            panic!("expected a Reader launch");
        };
        assert_eq!(opts.open_path, Some("--note".into()));
        assert_eq!(opts.vault, None);
        assert!(opts.single_file);
        assert!(opts.no_history);
    }

    #[test]
    fn updater_restores_exact_modes_and_empty_note() {
        let args = [
            "--restore-vault-window",
            "vault",
            "note.md",
            "--restore-quick-window",
            "folder",
            "",
            "--restore-file-window",
            "document.md",
        ]
        .map(Into::into);
        let defaults = Options {
            vault: Some("inherited".into()),
            ..Default::default()
        };
        let Command::Launch(opts) = parse_args(args, defaults, false).unwrap() else {
            panic!("expected a Reader launch");
        };
        assert_eq!(opts.vault, None);
        assert_eq!(
            opts.restart_windows,
            [
                RestartWindow::Vault {
                    root: "vault".into(),
                    note: Some("note.md".into())
                },
                RestartWindow::Quick {
                    root: "folder".into(),
                    note: None
                },
                RestartWindow::File {
                    path: "document.md".into()
                },
            ]
        );
    }

    #[test]
    fn managed_launch_depends_on_shell_capability() {
        let args = ["--managed-workspace"].map(Into::into);
        assert!(parse_args(args.clone(), Options::default(), false).is_err());
        let Command::Launch(opts) = parse_args(args, Options::default(), true).unwrap() else {
            panic!("expected a managed launch");
        };
        assert!(opts.managed_workspace);
    }
}
