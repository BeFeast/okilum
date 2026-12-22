//! The first window's document, prepared while the platform starts (#4107).
//!
//! A large vault's startup snapshot takes tens of milliseconds to load. The
//! platform starts for longer than that before any window can exist, so the
//! work runs then instead of after the window opened. The Reader takes the
//! result only when it would have prepared exactly the same thing.
use super::*;
use std::collections::BTreeMap;
use std::sync::Mutex;

/// Shared by every copy of the launch options; the first Reader consumes it.
#[derive(Clone, Default)]
pub(crate) struct FirstPreload(Arc<Mutex<Option<Preloading>>>);

pub(super) struct Preloading {
    opts: Opts,
    notes: BTreeMap<PathBuf, String>,
    navigation: BTreeMap<PathBuf, Vec<String>>,
    worker: std::thread::JoinHandle<Result<Event>>,
}

impl FirstPreload {
    /// Prepare `opts` on its own thread. Its state directory must be set.
    pub(crate) fn start(&self, opts: Opts) {
        let Some(directory) = opts.session_directory.clone() else {
            return;
        };
        let (notes, navigation) = reader_ui_state::persisted_session(&directory);
        let work = (opts.clone(), notes.clone(), navigation.clone());
        let worker = std::thread::Builder::new()
            .name("startup-document".into())
            .spawn(move || {
                let (opts, notes, navigation) = work;
                // The Reader's own worker shows a download's progress.
                #[cfg(target_os = "macos")]
                reader_icloud::prepare_explicit_open(
                    &mut opts.open_path.clone(),
                    opts.vault.as_deref(),
                    opts.note.as_deref(),
                    |path| reader_icloud::materialize(path, || bail!("The document is in iCloud")),
                )?;
                prepare_first_with_ui_notes(&opts, &Cancellation::default(), &notes, &navigation)
            });
        if let (Ok(worker), Ok(mut slot)) = (worker, self.0.lock()) {
            *slot = Some(Preloading {
                opts,
                notes,
                navigation,
                worker,
            });
        }
    }

    /// The preparation for `opts`; one for anything else is dropped.
    pub(super) fn take(
        &self,
        opts: &Opts,
        notes: &BTreeMap<PathBuf, String>,
        navigation: &BTreeMap<PathBuf, Vec<String>>,
    ) -> Option<Preloading> {
        self.0.lock().ok()?.take().filter(|preload| {
            inputs(&preload.opts) == inputs(opts)
                && preload.notes == *notes
                && preload.navigation == *navigation
        })
    }
}

impl Preloading {
    pub(super) fn finished(&self) -> bool {
        self.worker.is_finished()
    }

    /// The prepared event, or `None` when it failed: the caller then prepares
    /// again and reports its own error.
    pub(super) fn join(self) -> Option<Event> {
        self.worker.join().ok()?.ok()
    }
}

/// Every option that decides the first document.
fn inputs(opts: &Opts) -> impl PartialEq + '_ {
    (
        (&opts.vault, &opts.note, &opts.open_path, opts.single_file),
        (&opts.session_directory, &opts.index_dir),
        (&opts.reusable_roots, opts.created_note, opts.use_html),
        (opts.exact_restore, opts.restore_workspace),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn a_preload_is_taken_only_for_the_document_it_prepared() {
        let fixture = tempfile::tempdir().unwrap();
        let vault = fixture.path().canonicalize().unwrap().join("vault");
        std::fs::create_dir(&vault).unwrap();
        std::fs::write(vault.join("a.md"), "# A").unwrap();
        std::fs::write(vault.join("b.md"), "# B").unwrap();
        let state = fixture.path().join("state");
        std::fs::create_dir(&state).unwrap();
        let opts = |note: &str| Opts {
            vault: Some(vault.clone()),
            note: Some(note.into()),
            session_directory: Some(state.clone()),
            cache_base_override: Some(fixture.path().join("cache")),
            ..Default::default()
        };
        let none = (BTreeMap::new(), BTreeMap::new());

        let preload = FirstPreload::default();
        preload.start(opts("a.md"));
        let taken = preload.take(&opts("a.md"), &none.0, &none.1).unwrap();
        let Some(Event::First { document, .. }) = taken.join() else {
            panic!("the document was not prepared");
        };
        assert_eq!(document.unwrap().0, "a.md");
        assert!(preload.take(&opts("a.md"), &none.0, &none.1).is_none());

        preload.start(opts("a.md"));
        assert!(preload.take(&opts("b.md"), &none.0, &none.1).is_none());

        preload.start(opts("a.md"));
        let notes = BTreeMap::from([(vault.clone(), "b.md".to_owned())]);
        assert!(preload.take(&opts("a.md"), &notes, &none.1).is_none());
    }
}
