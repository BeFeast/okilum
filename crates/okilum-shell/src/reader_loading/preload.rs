//! Shell options and diagnostics for the startup vault worker.
use super::*;
use okilum_shell_platform::startup_vault;
pub(super) use startup_vault::take;

pub(crate) fn start(root: &Path, opts: &Opts) {
    startup_vault::start(root, opts, load);
}

fn load(root: &Path, opts: &Opts) -> Option<startup_vault::Warm> {
    let _phase = opts
        .diagnostics
        .as_ref()
        .map(|trace| trace.phase("startup_vault_preload"));
    startup_vault::Warm::load(
        root,
        |root| reader_open::cache_path_for(root, opts),
        |root| {
            opts.index_dir
                .is_none()
                .then(|| acquire_cache_lease(root, opts))
                .flatten()
        },
    )
}

pub(super) fn ready(opts: &Opts) -> bool {
    opts.vault
        .as_deref()
        .filter(|_| !opts.single_file)
        .is_some_and(startup_vault::ready)
}
