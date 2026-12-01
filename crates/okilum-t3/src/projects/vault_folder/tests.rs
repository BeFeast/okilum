use super::*;
use crate::gateway::{GatewayError, GatewayResult, GatewayStatus};
use crate::types::{
    Capabilities, ModelSelection, OutgoingMessage, SendReceipt, ThreadConfiguration, ThreadPage,
    ThreadQuery, ThreadSummary, TrackedFolder,
};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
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

/// A Trash for the tests: one rename into `bin`, like the system Trash.
fn trash_in(bin: &Path) -> impl Fn(&Path, &Path) -> Result<()> + Sync + '_ {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    move |root, relative| {
        let name = format!(
            "{}-{}",
            NEXT.fetch_add(1, Ordering::Relaxed),
            relative.to_string_lossy().replace('/', "_")
        );
        std::fs::rename(root.join(relative), bin.join(name))?;
        Ok(())
    }
}

/// What is in the test Trash, by name.
fn in_bin(bin: &Path) -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir(bin)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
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
    let bin = tempfile::tempdir().unwrap();
    let t3 = FakeT3::default();
    let offer = offer(&root, "Harbor Tools", Kind::Code, None).unwrap();
    let done = apply(
        &t3,
        &root,
        &project(),
        &offer,
        &[],
        "2026-12-01",
        &trash_in(bin.path()),
    )
    .unwrap();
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
    assert_eq!(
        done.created.as_ref().unwrap().relative(),
        "state/dev/harbor-tools"
    );
}

#[test]
fn a_domain_template_adds_agents_md() {
    let (_dir, root) = vault();
    let bin = tempfile::tempdir().unwrap();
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
        &trash_in(bin.path()),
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
    let bin = tempfile::tempdir().unwrap();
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
    let error = apply(
        &t3,
        &root,
        &project(),
        &stale,
        &[],
        "2026-12-01",
        &trash_in(bin.path()),
    )
    .unwrap_err();
    assert!(error.to_string().contains("already exists"), "{error:#}");
    assert!(t3.calls.lock().unwrap().is_empty());
    assert_eq!(
        std::fs::read_to_string(folder.join("@index.md")).unwrap(),
        "mine"
    );
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);

    let done = apply(
        &t3,
        &root,
        &project(),
        &offer,
        &[],
        "2026-12-01",
        &trash_in(bin.path()),
    )
    .unwrap();
    assert_eq!(done.created, None);
    assert_eq!(
        std::fs::read_to_string(folder.join("@index.md")).unwrap(),
        "mine"
    );
    let undone = undo(&t3, &root, &done, &trash_in(bin.path())).unwrap();
    assert!(undone.kept.is_none());
    assert!(
        folder.join("@index.md").exists(),
        "Undo of a link moves nothing"
    );
    assert!(in_bin(bin.path()).is_empty());
    assert!(t3.tracked.lock().unwrap().is_empty());
}

#[test]
fn a_file_at_the_place_blocks_the_offer() {
    let (_dir, root) = vault();
    let bin = tempfile::tempdir().unwrap();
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
        "2026-12-01",
        &trash_in(bin.path()),
    )
    .is_err());
    assert_eq!(
        std::fs::read_to_string(root.join("state/dev/harbor-tools")).unwrap(),
        "file"
    );
}

#[test]
fn undo_takes_back_only_an_unchanged_folder_and_never_deletes() {
    let (_dir, root) = vault();
    let bin = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.join("state/dev")).unwrap();
    std::fs::write(root.join("state/dev/keep.md"), "keep").unwrap();
    let t3 = FakeT3::default();
    let offer = offer(&root, "Harbor Tools", Kind::Code, None).unwrap();
    let done = apply(
        &t3,
        &root,
        &project(),
        &offer,
        &[],
        "2026-12-01",
        &trash_in(bin.path()),
    )
    .unwrap();
    let folder = root.join("state/dev/harbor-tools");
    let path = okilum_core::vault::note_path(&folder);

    // Edited since: Undo does nothing at all, and T3 keeps tracking it.
    std::fs::write(folder.join("@index.md"), "# Harbor Tools\nEdited by hand\n").unwrap();
    let error = undo(&t3, &root, &done, &trash_in(bin.path())).unwrap_err();
    assert!(format!("{error:#}").contains("changed"), "{error:#}");
    assert_eq!(
        std::fs::read_to_string(folder.join("@index.md")).unwrap(),
        "# Harbor Tools\nEdited by hand\n"
    );
    assert_eq!(*t3.tracked.lock().unwrap(), std::slice::from_ref(&path));
    assert!(in_bin(bin.path()).is_empty());

    // Unchanged: T3 stops tracking it and the folder goes to Trash whole.
    std::fs::remove_dir_all(&folder).unwrap();
    t3.tracked.lock().unwrap().clear();
    let offer = super::offer(&root, "Harbor Tools", Kind::Code, None).unwrap();
    let done = apply(
        &t3,
        &root,
        &project(),
        &offer,
        &[],
        "2026-12-01",
        &trash_in(bin.path()),
    )
    .unwrap();
    let undone = undo(&t3, &root, &done, &trash_in(bin.path())).unwrap();
    assert!(undone.kept.is_none(), "{:?}", undone.kept);
    assert!(!folder.exists());
    assert!(
        t3.tracked.lock().unwrap().is_empty(),
        "T3 no longer tracks it"
    );
    let moved = in_bin(bin.path());
    assert_eq!(moved.len(), 1, "{moved:?}");
    assert!(bin.path().join(&moved[0]).join("@index.md").is_file());
    assert!(root.join("state/dev/keep.md").exists());
}

#[test]
fn t3_refusing_the_folder_leaves_the_vault_as_it_was() {
    let (_dir, root) = vault();
    let bin = tempfile::tempdir().unwrap();
    let t3 = FakeT3 {
        refuse: true,
        ..Default::default()
    };
    let offer = offer(&root, "Harbor Tools", Kind::Code, None).unwrap();
    let error = apply(
        &t3,
        &root,
        &project(),
        &offer,
        &[],
        "2026-12-01",
        &trash_in(bin.path()),
    )
    .unwrap_err();
    assert!(error.to_string().contains("T3 did not track"), "{error:#}");
    assert!(
        !root.join("state/dev/harbor-tools").exists(),
        "the created folder went to Trash"
    );
    assert_eq!(in_bin(bin.path()).len(), 1);
    // Undo that T3 refuses touches nothing in the vault.
    let ok = FakeT3::default();
    let done = apply(
        &ok,
        &root,
        &project(),
        &offer,
        &[],
        "2026-12-01",
        &trash_in(bin.path()),
    )
    .unwrap();
    assert!(undo(&t3, &root, &done, &trash_in(bin.path())).is_err());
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

/// Finding 1 of the first #3402 review: a folder on the way that Sync made
/// belongs to Sync. Neither a T3 refusal nor Undo takes any parent back.
#[test]
fn parents_stay_after_undo_and_after_a_t3_refusal() {
    let (_dir, root) = vault();
    let bin = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.join("state")).unwrap();
    let offer = offer(&root, "Harbor Tools", Kind::Code, None).unwrap();
    assert_eq!(offer.target, Target::New);
    // Sync makes `state/dev` after the offer was shown.
    std::fs::create_dir(root.join("state/dev")).unwrap();
    let t3 = FakeT3::default();
    let done = apply(
        &t3,
        &root,
        &project(),
        &offer,
        &[],
        "2026-12-01",
        &trash_in(bin.path()),
    )
    .unwrap();
    let undone = undo(&t3, &root, &done, &trash_in(bin.path())).unwrap();
    assert!(undone.kept.is_none(), "{:?}", undone.kept);
    assert!(!root.join("state/dev/harbor-tools").exists());
    assert!(root.join("state/dev").is_dir(), "Sync's folder stays");

    let music = super::offer(&root, "Harbor Tools", Kind::Code, Some("music")).unwrap();
    let refusing = FakeT3 {
        refuse: true,
        ..Default::default()
    };
    assert!(apply(
        &refusing,
        &root,
        &project(),
        &music,
        &[],
        "2026-12-01",
        &trash_in(bin.path())
    )
    .is_err());
    assert!(!root.join("state/music/harbor-tools").exists());
    assert!(root.join("state/music").is_dir(), "an empty parent stays");
}
