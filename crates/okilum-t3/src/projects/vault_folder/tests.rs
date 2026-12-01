use super::*;
use crate::gateway::{GatewayError, GatewayResult, GatewayStatus};
use crate::types::{
    Capabilities, ModelSelection, OutgoingMessage, SendReceipt, ThreadConfiguration, ThreadPage,
    ThreadQuery, ThreadSummary, TrackedFolder,
};
use std::path::PathBuf;
use std::sync::Mutex;

const GROVE: &str = "version: 1\nlayers:\n  state: \"state/{domain}/{context}/{rest}\"\n\
domains:\n  - { area: AI, dir: ai }\n  - { area: Dev, dir: dev }\n  - { area: Music, dir: music }\n";

fn vault() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("@Schema")).unwrap();
    std::fs::write(root.join(LAYOUT), GROVE).unwrap();
    (dir, root)
}

fn project() -> Project {
    Project {
        id: "harbor".into(),
        title: "Harbor Tools".into(),
        workspace_root: "/srv/harbor".into(),
        ..Default::default()
    }
}

/// T3's `project.update` for tracked folders; records every call.
#[derive(Default)]
struct FakeT3 {
    tracked: Mutex<Vec<String>>,
    calls: Mutex<Vec<String>>,
    refuse: bool,
}

impl FakeT3 {
    fn project(&self) -> Project {
        Project {
            tracked_folders: Some(
                self.tracked
                    .lock()
                    .unwrap()
                    .iter()
                    .map(|path| TrackedFolder { path: path.clone() })
                    .collect(),
            ),
            ..project()
        }
    }
}

impl ManagerGateway for FakeT3 {
    fn status(&self) -> GatewayStatus {
        GatewayStatus::Connected { expires_at: 0 }
    }
    fn server_identity(&self) -> GatewayResult<crate::ServerIdentity> {
        unimplemented!()
    }
    fn list_projects(&self) -> GatewayResult<Vec<Project>> {
        Ok(vec![self.project()])
    }
    fn track_folder(&self, id: &str, path: &str, name: &str) -> GatewayResult<Project> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("track {id} {path} {name}"));
        if self.refuse {
            return Err(GatewayError::Protocol("refused".into()));
        }
        self.tracked.lock().unwrap().push(path.into());
        Ok(self.project())
    }
    fn untrack_folder(&self, id: &str, path: &str) -> GatewayResult<Project> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("untrack {id} {path}"));
        if self.refuse {
            return Err(GatewayError::Protocol("refused".into()));
        }
        self.tracked.lock().unwrap().retain(|known| known != path);
        Ok(self.project())
    }
    fn list_threads(&self, _: &str) -> GatewayResult<Vec<ThreadSummary>> {
        unimplemented!()
    }
    fn read_thread(&self, _: &ThreadQuery) -> GatewayResult<ThreadPage> {
        unimplemented!()
    }
    fn send_message(&self, _: &OutgoingMessage) -> GatewayResult<SendReceipt> {
        unimplemented!()
    }
    fn pending_requests(&self, _: &str) -> GatewayResult<Vec<String>> {
        unimplemented!()
    }
    fn capabilities(&self) -> GatewayResult<Capabilities> {
        unimplemented!()
    }
    fn thread_configuration(&self, _: &str) -> GatewayResult<ThreadConfiguration> {
        unimplemented!()
    }
    fn configure_model(&self, _: &str, _: &ModelSelection) -> GatewayResult<ThreadConfiguration> {
        unimplemented!()
    }
}

#[test]
fn layout_places_code_projects_in_dev_and_a_chosen_domain_elsewhere() {
    let (_dir, root) = vault();
    let offer = offer(&root, "Harbor Tools", Kind::Code, None).unwrap();
    assert_eq!(offer.relative, "state/dev/harbor-tools");
    assert_eq!(offer.area(), "Dev");
    assert_eq!(offer.target, Target::New);
    let music = super::offer(&root, "Harbor Tools", Kind::Code, Some("music")).unwrap();
    assert_eq!(music.relative, "state/music/harbor-tools");
    // An unknown choice falls back to the default, never to a guessed path.
    let unknown = super::offer(&root, "Harbor Tools", Kind::Code, Some("../x")).unwrap();
    assert_eq!(unknown.relative, "state/dev/harbor-tools");
}

#[test]
fn a_vault_without_a_usable_layout_gets_no_offer() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(offer(dir.path(), "Harbor", Kind::Code, None), None);
    assert_eq!(Layout::parse("domains: []\n"), None);
    assert_eq!(
        Layout::parse("domains: [{area: Dev, dir: ../dev}]\n"),
        None,
        "a domain dir is one plain segment"
    );
    assert_eq!(
        Layout::parse(
            "layers: {state: \"/abs/{domain}/{context}\"}\ndomains: [{area: Dev, dir: dev}]\n"
        ),
        None
    );
    assert!(Layout::parse("domains: [{area: Dev, dir: dev}]\n").is_some());
}

#[test]
fn create_writes_a_schema_index_and_t3_tracks_only_that_folder() {
    let (_dir, root) = vault();
    let t3 = FakeT3::default();
    let offer = offer(&root, "Harbor Tools", Kind::Code, None).unwrap();
    let done = apply(&t3, &root, &project(), &offer, &[], "2026-12-01").unwrap();
    let folder = root.join("state/dev/harbor-tools");
    let index = std::fs::read_to_string(folder.join("@index.md")).unwrap();
    assert!(index.starts_with("---\ntype: area-inventory\ncreated: 2026-12-01\nupdated: 2026-12-01\ntags: [dev, harbor-tools]\narea: Dev\nstatus: active\nlayer: state\ncontext: harbor-tools\n---\n\n# Harbor Tools\n"), "{index}");
    assert!(
        !folder.join("AGENTS.md").exists(),
        "Dev has no template here"
    );
    let path = okilum_core::vault::note_path(&folder);
    assert_eq!(done.tracked, path);
    assert_eq!(
        *t3.calls.lock().unwrap(),
        [format!("track harbor {path} vault")]
    );
    assert!(crate::session::tracks(&done.project, &path));
    // The dashboard now finds the project's vault folder.
    assert_eq!(
        crate::projects::catalog::vault_folder(&root, &done.project),
        Some(folder)
    );
    // `state/` and `state/dev/` were new too: folders + the index.
    assert_eq!(done.created.as_ref().unwrap().items.len(), 4);
}

#[test]
fn a_domain_template_adds_agents_md() {
    let (_dir, root) = vault();
    std::fs::create_dir_all(root.join("@Schema/Templates/project/dev")).unwrap();
    std::fs::write(
        root.join("@Schema/Templates/project/dev/AGENTS.md"),
        "# {{title}} — {{area}}/{{context}} ({{date}})\n",
    )
    .unwrap();
    let offer = offer(&root, "Harbor Tools", Kind::Code, None).unwrap();
    apply(
        &FakeT3::default(),
        &root,
        &project(),
        &offer,
        &[],
        "2026-12-01",
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("state/dev/harbor-tools/AGENTS.md")).unwrap(),
        "# Harbor Tools — Dev/harbor-tools (2026-12-01)\n"
    );
}

#[test]
fn an_existing_folder_is_linked_and_never_written() {
    let (_dir, root) = vault();
    let folder = root.join("state/dev/harbor-tools");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("@index.md"), "mine").unwrap();
    let offer = offer(&root, "Harbor Tools", Kind::Code, None).unwrap();
    assert_eq!(offer.target, Target::Existing);
    // A stale «create» plan for a folder that appeared meanwhile writes nothing.
    let stale = Offer {
        target: Target::New,
        ..offer.clone()
    };
    let t3 = FakeT3::default();
    let error = apply(&t3, &root, &project(), &stale, &[], "2026-12-01").unwrap_err();
    assert!(error.to_string().contains("already exists"), "{error:#}");
    assert!(t3.calls.lock().unwrap().is_empty());
    assert_eq!(
        std::fs::read_to_string(folder.join("@index.md")).unwrap(),
        "mine"
    );
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);

    let done = apply(&t3, &root, &project(), &offer, &[], "2026-12-01").unwrap();
    assert_eq!(done.created, None);
    assert_eq!(
        std::fs::read_to_string(folder.join("@index.md")).unwrap(),
        "mine"
    );
    let undone = undo(&t3, &root, &done).unwrap();
    assert!(undone.kept.is_empty());
    assert!(
        folder.join("@index.md").exists(),
        "Undo of a link deletes nothing"
    );
    assert!(t3.tracked.lock().unwrap().is_empty());
}

#[test]
fn a_file_at_the_place_blocks_the_offer() {
    let (_dir, root) = vault();
    std::fs::create_dir_all(root.join("state/dev")).unwrap();
    std::fs::write(root.join("state/dev/harbor-tools"), "file").unwrap();
    let offer = offer(&root, "Harbor Tools", Kind::Code, None).unwrap();
    assert_eq!(offer.target, Target::Blocked);
    assert!(apply(
        &FakeT3::default(),
        &root,
        &project(),
        &offer,
        &[],
        "2026-12-01"
    )
    .is_err());
    assert_eq!(
        std::fs::read_to_string(root.join("state/dev/harbor-tools")).unwrap(),
        "file"
    );
}

#[test]
fn undo_removes_only_unchanged_created_files() {
    let (_dir, root) = vault();
    std::fs::create_dir_all(root.join("state/dev")).unwrap();
    std::fs::write(root.join("state/dev/keep.md"), "keep").unwrap();
    let t3 = FakeT3::default();
    let offer = offer(&root, "Harbor Tools", Kind::Code, None).unwrap();
    let done = apply(&t3, &root, &project(), &offer, &[], "2026-12-01").unwrap();
    let folder = root.join("state/dev/harbor-tools");
    std::fs::write(folder.join("@index.md"), "# Harbor Tools\nEdited by hand\n").unwrap();
    let undone = undo(&t3, &root, &done).unwrap();
    assert_eq!(undone.kept.len(), 2, "{:?}", undone.kept); // the edited index, its folder
    assert!(undone.kept[0].contains("changed"), "{:?}", undone.kept);
    assert_eq!(
        std::fs::read_to_string(folder.join("@index.md")).unwrap(),
        "# Harbor Tools\nEdited by hand\n"
    );
    assert!(
        t3.tracked.lock().unwrap().is_empty(),
        "T3 no longer tracks it"
    );
    assert!(root.join("state/dev/keep.md").exists());

    // Unchanged: everything this click created goes, nothing else.
    std::fs::remove_dir_all(&folder).unwrap();
    let offer = super::offer(&root, "Harbor Tools", Kind::Code, None).unwrap();
    let done = apply(&t3, &root, &project(), &offer, &[], "2026-12-01").unwrap();
    assert_eq!(
        done.created.as_ref().unwrap().items.len(),
        2,
        "state/dev existed"
    );
    let undone = undo(&t3, &root, &done).unwrap();
    assert!(undone.kept.is_empty(), "{:?}", undone.kept);
    assert!(!folder.exists());
    assert!(root.join("state/dev/keep.md").exists());
}

#[test]
fn t3_refusing_the_folder_leaves_the_vault_as_it_was() {
    let (_dir, root) = vault();
    let t3 = FakeT3 {
        refuse: true,
        ..Default::default()
    };
    let offer = offer(&root, "Harbor Tools", Kind::Code, None).unwrap();
    let error = apply(&t3, &root, &project(), &offer, &[], "2026-12-01").unwrap_err();
    assert!(error.to_string().contains("T3 did not track"), "{error:#}");
    assert!(
        !root.join("state").exists(),
        "created folders are taken back"
    );
    // Undo that T3 refuses touches nothing in the vault.
    let ok = FakeT3::default();
    let done = apply(&ok, &root, &project(), &offer, &[], "2026-12-01").unwrap();
    assert!(undo(&t3, &root, &done).is_err());
    assert!(root.join("state/dev/harbor-tools/@index.md").exists());
}

#[test]
fn t3_on_another_host_tracks_its_own_copy_of_the_vault() {
    let (_dir, root) = vault();
    std::fs::create_dir_all(root.join("state/ai/brain")).unwrap();
    let listing = [Project {
        workspace_root: "/home/t3/vaults/grove/state/ai/brain".into(),
        ..project()
    }];
    assert_eq!(
        tracked_path(&root, "state/dev/harbor-tools", &listing),
        "/home/t3/vaults/grove/state/dev/harbor-tools"
    );
}

/// Finding 1 of the #3402 review: a folder Sync makes on the way while the
/// project folder is created belongs to Sync. Neither a T3 refusal nor Undo
/// removes it.
#[test]
fn a_parent_another_writer_made_meanwhile_is_not_taken_back() {
    let (_dir, root) = vault();
    std::fs::create_dir(root.join("state")).unwrap();
    let offer = offer(&root, "Harbor Tools", Kind::Code, None).unwrap();
    assert_eq!(offer.target, Target::New);

    let sync = root.join("state/dev");
    hooks::set(&hooks::BEFORE_FOLDERS, move || {
        std::fs::create_dir(sync).unwrap()
    });
    let t3 = FakeT3::default();
    let done = apply(&t3, &root, &project(), &offer, &[], "2026-12-01").unwrap();
    let undone = undo(&t3, &root, &done).unwrap();
    assert!(undone.kept.is_empty(), "{:?}", undone.kept);
    assert!(!root.join("state/dev/harbor-tools").exists());
    assert!(root.join("state/dev").is_dir(), "Sync's folder stays");
    let made: Vec<_> = done
        .created
        .as_ref()
        .unwrap()
        .items
        .iter()
        .map(|item| item.relative.clone())
        .collect();
    assert_eq!(
        made,
        ["state/dev/harbor-tools", "state/dev/harbor-tools/@index.md"]
    );

    // The same on a T3 refusal.
    let sync = root.join("state/music");
    hooks::set(&hooks::BEFORE_FOLDERS, move || {
        std::fs::create_dir(sync).unwrap()
    });
    let music = super::offer(&root, "Harbor Tools", Kind::Code, Some("music")).unwrap();
    let refusing = FakeT3 {
        refuse: true,
        ..Default::default()
    };
    assert!(apply(&refusing, &root, &project(), &music, &[], "2026-12-01").is_err());
    assert!(!root.join("state/music/harbor-tools").exists());
    assert!(root.join("state/music").is_dir(), "Sync's folder stays");
}

/// Finding 1, second half: a folder swapped in for the new project folder
/// after its exclusive create receives no notes and is not removed.
#[test]
fn a_folder_swapped_in_after_the_create_gets_no_notes() {
    let (_dir, root) = vault();
    let offer = offer(&root, "Harbor Tools", Kind::Code, None).unwrap();
    let dev = root.join("state/dev");
    hooks::set(&hooks::AFTER_FOLDERS, move || {
        std::fs::rename(dev.join("harbor-tools"), dev.join("ours")).unwrap();
        std::fs::create_dir(dev.join("harbor-tools")).unwrap();
    });
    let t3 = FakeT3::default();
    let error = apply(&t3, &root, &project(), &offer, &[], "2026-12-01").unwrap_err();
    assert!(t3.calls.lock().unwrap().is_empty(), "T3 was not asked");
    let swapped = root.join("state/dev/harbor-tools");
    assert!(swapped.is_dir(), "{error:#}");
    assert_eq!(
        std::fs::read_dir(&swapped).unwrap().count(),
        0,
        "nothing was written into the other writer's folder: {error:#}"
    );
}
