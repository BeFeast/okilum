//! Explicit context-scoped relocation UI; opening/previewing never migrates.
use super::*;
use gpui_component::WindowExt as _;
#[cfg(test)]
use okilum_shell_kit::reader_service_storage::State;
pub(crate) use okilum_shell_kit::reader_service_storage::{
    command_line, OpenServiceStorage, Storage,
};
use std::rc::Rc;

fn new_storage(
    root: PathBuf,
    relative: String,
    state: Option<PathBuf>,
    owner: WeakEntity<Reader>,
    window: &mut Window,
    cx: &mut Context<Storage>,
) -> Storage {
    Storage::new(
        root,
        relative,
        state,
        Rc::new(move |window, cx| {
            let _ = owner.update(cx, |reader, cx| reader.refresh_service_metadata(window, cx));
        }),
        window,
        cx,
    )
}

impl Reader {
    pub(super) fn open_service_storage(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.read_only {
            return;
        }
        self.file_menu = None;
        let root = self.vault_root.clone();
        let relative = self
            .project_navigation
            .active
            .as_ref()
            .and_then(|p| p.folder.strip_prefix(&root).ok())
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.default_new_project_folder());
        let state = self.session_directory.clone();
        let owner = cx.entity().downgrade();
        let view = cx.new(|cx| new_storage(root, relative, state, owner, window, cx));
        window.open_dialog(cx, move |dialog, _, _| {
            dialog
                .title("Project service storage")
                .width(px(700.))
                .on_ok(|_, _, _| false)
                .child(view.clone())
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;
    use gpui::{TestAppContext, VisualTestContext};
    fn click(visual: &mut VisualTestContext, selector: &'static str) {
        let bounds = visual
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("mounted control {selector}"));
        visual.simulate_click(bounds.center(), Modifiers::default());
        visual.run_until_parked();
    }

    #[gpui::test]
    fn service2772_review_apply_refuses_stale_preview_and_requires_explicit_confirmation(
        cx: &mut TestAppContext,
    ) {
        cx.update(crate::test_init);
        let temp = tempfile::tempdir().unwrap();
        let vault = temp.path().join("vault");
        let context = vault.join("Areas/App");
        std::fs::create_dir_all(context.join("ops/daily")).unwrap();
        std::fs::write(vault.join("Start.md"), "# Synthetic\n").unwrap();
        std::fs::write(
            context.join("ops/project.yaml"),
            "# preserve YAML\nname: Synthetic\nkind: knowledge\n",
        )
        .unwrap();
        std::fs::write(
            context.join("ops/daily/keep.md"),
            "# keep ordinary ops notes\r\n",
        )
        .unwrap();
        let mut owner = None;
        let mut storage = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(vault.clone()),
                        note: Some("Start.md".into()),
                        index_dir: Some(temp.path().join("index")),
                        session_directory: Some(temp.path().join("state")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            owner = Some(reader.clone());
            let view = cx.new(|cx| {
                new_storage(
                    vault.clone(),
                    "Areas/App".into(),
                    Some(temp.path().join("state")),
                    reader.downgrade(),
                    window,
                    cx,
                )
            });
            storage = Some(view.clone());
            Root::new(view, window, cx)
        });
        visual.simulate_resize(size(px(900.), px(900.)));
        visual.run_until_parked();
        let storage = storage.unwrap();
        click(visual, "service-storage-review");
        storage.read_with(visual, |view, _| {
            assert!(matches!(view.state, State::Plan(_)), "{:?}", view.error)
        });
        click(visual, "service-storage-apply");
        assert!(context.join("ops/project.yaml").is_file());
        assert!(
            !context.join(".okilum/project.yaml").exists(),
            "disabled Apply cannot mutate"
        );
        let newer = "# intervening edit\nname: Newer\nkind: knowledge\n";
        std::fs::write(context.join("ops/project.yaml"), newer).unwrap();
        click(visual, "service-storage-compatible");
        click(visual, "service-storage-apply");
        storage.read_with(visual, |view, _| {
            assert!(view.error.is_some(), "stale plan must be refused")
        });
        assert_eq!(
            std::fs::read_to_string(context.join("ops/project.yaml")).unwrap(),
            newer
        );
        click(visual, "service-storage-review");
        click(visual, "service-storage-compatible");
        click(visual, "service-storage-apply");
        storage.read_with(visual, |view, _| {
            assert!(matches!(view.state, State::Done(_)), "{:?}", view.error)
        });
        assert_eq!(
            std::fs::read_to_string(context.join(".okilum/project.yaml")).unwrap(),
            newer
        );
        assert!(!context.join("ops/project.yaml").exists());
        assert!(!vault.join("ops").exists());
        assert_eq!(
            std::fs::read(context.join("ops/daily/keep.md")).unwrap(),
            b"# keep ordinary ops notes\r\n"
        );
        click(visual, "service-storage-rollback");
        click(visual, "service-storage-compatible");
        click(visual, "service-storage-apply");
        assert_eq!(
            std::fs::read_to_string(context.join("ops/project.yaml")).unwrap(),
            newer
        );
        assert!(!context.join(".okilum/project.yaml").exists());
        let _ = owner;
    }
}
