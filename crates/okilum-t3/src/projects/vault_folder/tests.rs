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
    reads: AtomicUsize,
    read_unavailable: bool,
    before_untrack: Option<Box<dyn Fn() + Send + Sync>>,
    lose_track_reply: bool,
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
    fn read_project(&self, id: &str) -> GatewayResult<Project> {
        assert_eq!(id, project().id);
        self.reads.fetch_add(1, Ordering::Relaxed);
        if self.read_unavailable {
            return Err(GatewayError::Unreachable(
                "project snapshot unavailable".into(),
            ));
        }
        Ok(self.project())
    }
    fn track_folder(&self, id: &str, path: &str, name: &str) -> GatewayResult<Project> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("track {id} {path} {name}"));
        if self.refuse {
            return Err(GatewayError::Protocol("refused".into()));
        }
        if self.lose_track_reply {
            self.tracked.lock().unwrap().push(path.replace('/', "\\"));
            return Err(GatewayError::Unreachable("reply lost after commit".into()));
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
        if let Some(hook) = &self.before_untrack {
            hook();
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
fn review_r3_undo_and_refusal_leave_late_edits_at_the_live_path() {
    let (_dir, root) = vault();
    let dev = offer(&root, "Harbor Tools", Kind::Code, None).unwrap();
    let folder = root.join(&dev.relative);
    let index = folder.join("@index.md");
    let target = folder.clone();
    let t3 = FakeT3 {
        before_untrack: Some(Box::new(move || {
            // The old Undo allowed this edit during the network request,
            // after the first check and before a second check affecting Trash.
            std::fs::write(target.join("edit.tmp"), b"late edit").unwrap();
            std::fs::rename(target.join("edit.tmp"), target.join("@index.md")).unwrap();
        })),
        ..Default::default()
    };
    let done = apply(&t3, &root, &project(), &dev, &[], "2026-12-01").unwrap();
    let original = std::fs::read(&index).unwrap();
    let error = undo(&t3, &done).unwrap_err();
    assert!(format!("{error:#}").contains("Folder and T3 tracking kept"));
    assert_eq!(std::fs::read(index).unwrap(), original);
    assert!(crate::session::tracks(&t3.project(), &done.tracked));
    assert_eq!(t3.calls.lock().unwrap().len(), 1, "Undo must never untrack");

    let refusing = FakeT3 {
        refuse: true,
        ..Default::default()
    };
    let music = offer(&root, "Harbor Tools", Kind::Code, Some("music")).unwrap();
    let error = apply(&refusing, &root, &project(), &music, &[], "2026-12-01").unwrap_err();
    assert!(format!("{error:#}").contains("Folder kept"));
    assert!(root.join(&music.relative).join("@index.md").is_file());
}

#[test]
fn review_r3_lost_reply_reconciles_the_windows_path_after_commit() {
    for read_unavailable in [false, true] {
        let (_dir, root) = vault();
        std::fs::create_dir_all(root.join("state/ai/brain")).unwrap();
        let listing = [Project {
            workspace_root: r"C:\Vault\state\ai\brain".into(),
            ..project()
        }];
        let t3 = FakeT3 {
            lose_track_reply: true,
            read_unavailable,
            ..Default::default()
        };
        let offer = offer(&root, "Harbor Tools", Kind::Code, None).unwrap();
        let result = apply(&t3, &root, &project(), &offer, &listing, "2026-12-01");
        assert!(
            root.join(&offer.relative).join("@index.md").is_file(),
            "lost reply removed a registered folder"
        );
        assert_eq!(t3.reads.load(Ordering::Relaxed), 1, "one fresh read");
        assert_eq!(t3.calls.lock().unwrap().len(), 1, "one mutation");
        if read_unavailable {
            let error = result.unwrap_err();
            assert!(format!("{error:#}").contains("Could not reread the project"));
        } else {
            let done = result.expect("reread should confirm the committed update");
            assert_eq!(done.tracked, "C:/Vault/state/dev/harbor-tools");
            assert!(crate::session::tracks(&done.project, &done.tracked));
        }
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
    assert!(done.created);
    assert_eq!(done.relative, "state/dev/harbor-tools");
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
    assert!(!done.created);
    assert_eq!(
        std::fs::read_to_string(folder.join("@index.md")).unwrap(),
        "mine"
    );
    let undone = undo(&t3, &done).unwrap();
    assert!(!crate::session::tracks(&undone, &done.tracked));
    assert!(
        folder.join("@index.md").exists(),
        "Undo of a link moves nothing"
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
        "2026-12-01",
    )
    .is_err());
    assert_eq!(
        std::fs::read_to_string(root.join("state/dev/harbor-tools")).unwrap(),
        "file"
    );
}

// The r1/r2 Undo cases now exercise the production action at the T3
// boundary. File contents and the current tracking state must both survive.
#[test]
fn a_save_through_a_handle_open_before_undo_is_kept() {
    use std::io::Write as _;

    let (_dir, root) = vault();
    let t3 = FakeT3::default();
    let offer = offer(&root, "Harbor Tools", Kind::Code, None).unwrap();
    let done = apply(&t3, &root, &project(), &offer, &[], "2026-12-01").unwrap();
    let index = root.join(&offer.relative).join("@index.md");
    let mut editor = std::fs::OpenOptions::new()
        .append(true)
        .open(&index)
        .unwrap();
    assert!(undo(&t3, &done).is_err());
    editor.write_all(b"Written after Undo\n").unwrap();
    drop(editor);
    assert!(std::fs::read(&index)
        .unwrap()
        .ends_with(b"Written after Undo\n"));
    assert!(crate::session::tracks(&t3.project(), &done.tracked));
}

#[test]
fn an_interrupted_undo_leaves_nothing_under_a_hidden_name() {
    let (_dir, root) = vault();
    let t3 = FakeT3 {
        before_untrack: Some(Box::new(|| panic!("interrupt at the start of Undo"))),
        ..Default::default()
    };
    let offer = offer(&root, "Harbor Tools", Kind::Code, None).unwrap();
    let done = apply(&t3, &root, &project(), &offer, &[], "2026-12-01").unwrap();
    let folder = root.join(&offer.relative);
    let index = folder.join("@index.md");
    std::fs::write(folder.join("edit.tmp"), b"editor copy").unwrap();
    std::fs::rename(folder.join("edit.tmp"), &index).unwrap();

    // Undo of a creation must never start a transition that can be interrupted.
    assert!(undo(&t3, &done).is_err());
    assert_eq!(std::fs::read(index).unwrap(), b"editor copy");
    assert_eq!(std::fs::read_dir(folder).unwrap().count(), 1);
    assert_eq!(
        std::fs::read_dir(root.join("state/dev")).unwrap().count(),
        1
    );
}

#[test]
fn undo_never_puts_a_folder_back_over_another_writer() {
    let (_dir, root) = vault();
    let t3 = FakeT3::default();
    let offer = offer(&root, "Harbor Tools", Kind::Code, None).unwrap();
    let done = apply(&t3, &root, &project(), &offer, &[], "2026-12-01").unwrap();
    let folder = root.join(&offer.relative);
    let moved = folder.with_file_name("moved-aside");
    std::fs::rename(&folder, &moved).unwrap();
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("Plan.md"), b"other writer").unwrap();

    assert!(undo(&t3, &done).is_err());
    assert_eq!(
        std::fs::read(folder.join("Plan.md")).unwrap(),
        b"other writer"
    );
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
    assert!(moved.join("@index.md").is_file());
    assert!(crate::session::tracks(&t3.project(), &done.tracked));
}

#[test]
fn t3_refusing_the_folder_keeps_it_available_to_link() {
    let (_dir, root) = vault();
    let refusing = FakeT3 {
        refuse: true,
        ..Default::default()
    };
    let destination = offer(&root, "Harbor Tools", Kind::Code, None).unwrap();
    let error = apply(
        &refusing,
        &root,
        &project(),
        &destination,
        &[],
        "2026-12-01",
    )
    .unwrap_err();
    assert!(
        format!("{error:#}").contains("T3 could not confirm tracking"),
        "{error:#}"
    );
    let index = root.join(&destination.relative).join("@index.md");
    let source = std::fs::read(&index).unwrap();
    let existing = offer(&root, "Harbor Tools", Kind::Code, None).unwrap();
    assert_eq!(existing.target, Target::Existing);
    let t3 = FakeT3::default();
    let done = apply(&t3, &root, &project(), &existing, &[], "2026-12-01").unwrap();
    assert!(!done.created);
    assert_eq!(std::fs::read(index).unwrap(), source);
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
    std::fs::create_dir(root.join("state")).unwrap();
    let offer = offer(&root, "Harbor Tools", Kind::Code, None).unwrap();
    assert_eq!(offer.target, Target::New);
    // Sync makes `state/dev` after the offer was shown.
    std::fs::create_dir(root.join("state/dev")).unwrap();
    let t3 = FakeT3::default();
    let done = apply(&t3, &root, &project(), &offer, &[], "2026-12-01").unwrap();
    assert!(undo(&t3, &done).is_err());
    assert!(root.join("state/dev/harbor-tools/@index.md").exists());
    assert!(root.join("state/dev").is_dir(), "Sync's folder stays");

    let music = super::offer(&root, "Harbor Tools", Kind::Code, Some("music")).unwrap();
    let refusing = FakeT3 {
        refuse: true,
        ..Default::default()
    };
    assert!(apply(&refusing, &root, &project(), &music, &[], "2026-12-01").is_err());
    assert!(root.join("state/music/harbor-tools/@index.md").exists());
    assert!(root.join("state/music").is_dir(), "an empty parent stays");
}
