//! Project icon cache and Save Reader tests (#1627, #1948), moved from
//! `okilum-shell/src/reader_project_navigation.rs` with unchanged names and
//! assertions (#4008, epic #3241).
use gpui::{TestAppContext, VisualTestContext};
use okilum_shell::reader_project_navigation_fixture::{
    self as harness, Launch, WorkspaceMut, WorkspaceReader,
};
use okilum_shell_project::reader_project_navigation::{
    cached_project_icons, refresh_project_icons, store_project_icons, Gateways,
};
use okilum_t3::projects::icon::{Avatar, Counterpart, IconColor, ProjectIcon};
use okilum_t3::projects::Project;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

type GatewayResult<T> = std::result::Result<T, okilum_t3::GatewayError>;

/// Reader normalizes vault roots; macOS's /var alias must not change fixture identity.
fn canonical_tempdir() -> tempfile::TempDir {
    tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap()
}

/// T3 with one project, `okilum`. `refuse` answers the icon update as
/// T3 does for a client without full access.
#[derive(Default)]
struct IconT3 {
    refuse: bool,
    fail_list: bool,
    reads: std::sync::atomic::AtomicUsize,
    icon: Mutex<Option<ProjectIcon>>,
    writes: Mutex<Vec<Option<ProjectIcon>>>,
}
impl IconT3 {
    fn project(&self) -> okilum_t3::Project {
        okilum_t3::Project {
            id: "okilum".into(),
            title: "Okilum".into(),
            workspace_root: "/srv/t3-host/okilum".into(),
            project_icon: self.icon.lock().unwrap().clone(),
            ..Default::default()
        }
    }
}
impl okilum_t3::ManagerGateway for IconT3 {
    fn status(&self) -> okilum_t3::GatewayStatus {
        okilum_t3::GatewayStatus::Connected {
            expires_at: u64::MAX,
        }
    }
    fn server_identity(&self) -> GatewayResult<okilum_t3::ServerIdentity> {
        panic!("unused identity")
    }
    fn list_projects(&self) -> GatewayResult<Vec<okilum_t3::Project>> {
        self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if self.fail_list {
            return Err(okilum_t3::GatewayError::Unreachable("offline".into()));
        }
        Ok(vec![self.project()])
    }
    fn set_project_icon(
        &self,
        project_id: &str,
        icon: Option<&ProjectIcon>,
    ) -> GatewayResult<okilum_t3::Project> {
        assert_eq!(project_id, "okilum");
        self.writes.lock().unwrap().push(icon.cloned());
        if self.refuse {
            return Err(okilum_t3::GatewayError::Tool {
                code: "capability_denied".into(),
                message: "Changing projects needs a full-access client.".into(),
            });
        }
        *self.icon.lock().unwrap() = icon.cloned();
        Ok(self.project())
    }
    fn list_threads(&self, _: &str) -> GatewayResult<Vec<okilum_t3::ThreadSummary>> {
        panic!("unused threads")
    }
    fn read_thread(&self, _: &okilum_t3::ThreadQuery) -> GatewayResult<okilum_t3::ThreadPage> {
        panic!("unused read")
    }
    fn send_message(
        &self,
        _: &okilum_t3::OutgoingMessage,
    ) -> GatewayResult<okilum_t3::SendReceipt> {
        panic!("unused send")
    }
    fn pending_requests(&self, _: &str) -> GatewayResult<Vec<String>> {
        panic!("unused questions")
    }
    fn capabilities(&self) -> GatewayResult<okilum_t3::Capabilities> {
        panic!("unused catalog")
    }
    fn thread_configuration(&self, _: &str) -> GatewayResult<okilum_t3::ThreadConfiguration> {
        panic!("unused configuration")
    }
    fn configure_model(
        &self,
        _: &str,
        _: &okilum_t3::ModelSelection,
    ) -> GatewayResult<okilum_t3::ThreadConfiguration> {
        panic!("unused configure")
    }
}

fn connect(reader: &mut WorkspaceMut<'_, '_>, t3: &Arc<IconT3>) {
    let gateway: Arc<dyn okilum_t3::ManagerGateway> = t3.clone();
    reader.set_t3_gateways(Gateways::from([("test".to_owned(), gateway)]));
}

fn init(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.set_reduce_motion(true);
        harness::test_init(cx);
        harness::bind_keys(cx);
    });
}

/// The Reader of `root`, opened on `start.md`.
fn open_reader<'a>(
    cx: &'a mut TestAppContext,
    root: &Path,
    index: PathBuf,
    state: PathBuf,
) -> (WorkspaceReader, &'a mut VisualTestContext) {
    WorkspaceReader::open(
        cx,
        Launch {
            vault: Some(root.to_owned()),
            open_path: Some(root.join("start.md")),
            index_dir: Some(index),
            session_directory: Some(state),
            ..Default::default()
        },
    )
}

/// #1948: a vault's discovery drops cached metadata of its deleted
/// projects, keeps the live one, and never touches another vault's.
#[gpui::test]
fn discovery_collects_metadata_of_deleted_projects_only(cx: &mut TestAppContext) {
    init(cx);
    let temp = canonical_tempdir();
    let root = temp.path().join("vault");
    let state = temp.path().join("state");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("start.md"), "# Start\n").unwrap();
    let project_at = |folder: &Path, id: &str| {
        std::fs::create_dir_all(folder.join("ops")).unwrap();
        std::fs::write(
            folder.join("ops/project.yaml"),
            format!("name: {id}\nt3:\n  environment: test\n  origin: https://t3.example\n  executor: {{project_id: {id}}}\n"),
        )
        .unwrap();
        let project = Project::read(folder).unwrap();
        let refresh = okilum_t3::projects::icon::CounterpartRefresh {
            confirmed: [project.folder.clone()].into_iter().collect(),
            links: [(
                project.folder.clone(),
                Counterpart {
                    environment: "test".into(),
                    project_id: id.into(),
                    icon: Some(ProjectIcon::Emoji {
                        emoji: "🚀".into()
                    }),
                    logo: None,
                },
            )]
            .into_iter()
            .collect(),
        };
        store_project_icons(Some(&state), std::slice::from_ref(&project), &refresh);
        project
    };
    let live = project_at(&root.join("Live"), "live");
    let deleted = project_at(&root.join("Deleted"), "deleted");
    let other_vault = project_at(&temp.path().join("other/Elsewhere"), "elsewhere");
    let entries = || {
        std::fs::read_dir(state.join("project-logos/counterparts-v1"))
            .unwrap()
            .count()
    };
    assert_eq!(entries(), 3, "positive control: every entry was written");
    std::fs::remove_dir_all(&deleted.folder).unwrap();

    let (reader, visual) = open_reader(cx, &root, temp.path().join("index"), state.clone());
    visual.run_until_parked();
    reader.update(visual, |r| r.refresh_service_metadata());
    visual.run_until_parked();

    assert_eq!(entries(), 2, "only the deleted project's entry is gone");
    assert!(
        cached_project_icons(Some(&state), std::slice::from_ref(&live)).contains_key(&live.folder)
    );
    assert!(
        cached_project_icons(Some(&state), std::slice::from_ref(&other_vault))
            .contains_key(&other_vault.folder),
        "another vault sharing the cache keeps its binding"
    );
}

#[gpui::test]
fn cached_project_icon_is_shown_before_network_and_survives_an_offline_refresh(
    cx: &mut TestAppContext,
) {
    init(cx);
    let temp = canonical_tempdir();
    let root = temp.path().join("vault");
    let state = temp.path().join("state");
    let folder = root.join("Dev/Areas/okilum");
    std::fs::create_dir_all(folder.join("ops")).unwrap();
    std::fs::write(root.join("start.md"), "# Start\n").unwrap();
    std::fs::write(folder.join("ops/project.yaml"), "name: Okilum\nt3:\n  environment: test\n  origin: https://t3.example\n  executor: {project_id: okilum}\n").unwrap();
    let project = Project::read(&folder).unwrap();
    let old_icon = ProjectIcon::Emoji {
        emoji: "🚀".into()
    };
    let initial = okilum_t3::projects::icon::CounterpartRefresh {
        confirmed: [folder.clone()].into_iter().collect(),
        links: [(
            folder.clone(),
            Counterpart {
                environment: "test".into(),
                project_id: "okilum".into(),
                icon: Some(old_icon.clone()),
                logo: None,
            },
        )]
        .into_iter()
        .collect(),
    };
    store_project_icons(Some(&state), std::slice::from_ref(&project), &initial);
    let t3 = Arc::new(IconT3 {
        icon: Mutex::new(Some(ProjectIcon::Lucide {
            name: "calculator".into(),
            color: IconColor::Green,
        })),
        ..Default::default()
    });
    let (reader, visual) = open_reader(cx, &root, temp.path().join("index"), state.clone());
    visual.run_until_parked();
    reader.update(visual, |r| r.refresh_service_metadata());
    visual.run_until_parked();
    visual.read(|cx| {
        assert_eq!(
            okilum_shell_kit::project_avatar::avatar(&project, cx),
            Avatar::Icon(old_icon.clone())
        )
    });
    assert_eq!(
        t3.reads.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "cache displayed before any T3 request"
    );
    let gateway: Arc<dyn okilum_t3::ManagerGateway> = t3.clone();
    let gateways = Gateways::from([("test".into(), gateway)]);
    let fresh = refresh_project_icons(
        &root,
        std::slice::from_ref(&project),
        &gateways,
        Some(&state),
    );
    assert_eq!(
        t3.reads.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "positive control: refresh really contacts T3"
    );
    reader.update(visual, |r| {
        r.merge_icon_links(fresh.confirmed.into_iter().collect(), fresh.links)
    });
    let refreshed = Avatar::Icon(t3.icon.lock().unwrap().clone().unwrap());
    visual.read(|cx| {
        assert_eq!(
            okilum_shell_kit::project_avatar::avatar(&project, cx),
            refreshed
        )
    });
    let offline: Arc<dyn okilum_t3::ManagerGateway> = Arc::new(IconT3 {
        fail_list: true,
        ..Default::default()
    });
    let fresh = refresh_project_icons(
        &root,
        std::slice::from_ref(&project),
        &Gateways::from([("test".into(), offline)]),
        Some(&state),
    );
    assert!(fresh.confirmed.is_empty());
    reader.update(visual, |r| {
        r.merge_icon_links(fresh.confirmed.into_iter().collect(), fresh.links)
    });
    visual.read(|cx| {
        assert_eq!(
            okilum_shell_kit::project_avatar::avatar(&project, cx),
            refreshed
        )
    });
    assert_eq!(
        cached_project_icons(Some(&state), &[project])[&folder].icon,
        t3.icon.lock().unwrap().clone()
    );
}

/// #1627: Save shows the icon at once and writes it to T3; a refusal
/// puts the old icon back and is a toast, never silence, and nothing
/// is written to project.yaml in T3's place.
#[gpui::test]
fn a_saved_icon_shows_at_once_and_a_refused_one_is_put_back_with_a_toast(cx: &mut TestAppContext) {
    init(cx);
    let temp = canonical_tempdir();
    let root = temp.path().join("vault");
    let folder = root.join("Dev/Areas/okilum");
    std::fs::create_dir_all(folder.join("ops")).unwrap();
    std::fs::write(root.join("start.md"), "# Start\n").unwrap();
    let manifest = folder.join("ops/project.yaml");
    std::fs::write(
        &manifest,
        "name: Okilum\nt3:\n  environment: test\n  executor: {project_id: okilum}\n",
    )
    .unwrap();
    let project = Project::read(&folder).unwrap();
    let (reader, visual) = open_reader(
        cx,
        &root,
        temp.path().join("index"),
        temp.path().join("state"),
    );
    visual.run_until_parked();

    let icon = ProjectIcon::Lucide {
        name: "calculator".into(),
        color: IconColor::Green,
    };
    let t3 = Arc::new(IconT3::default());
    reader.update(visual, |r| {
        connect(r, &t3);
        r.app()
            .default_global::<okilum_shell_kit::project_avatar::ProjectIcons>()
            .links
            .insert(
                folder.clone(),
                Counterpart {
                    environment: "test".into(),
                    project_id: "okilum".into(),
                    icon: None,
                    logo: None,
                },
            );
        r.save_project_icon(project.clone(), Some(icon.clone()));
        assert_eq!(
            okilum_shell_kit::project_avatar::avatar(&project, r.app()),
            Avatar::Icon(icon.clone()),
            "the icon shows before T3 answers"
        );
    });
    visual.run_until_parked();
    assert_eq!(*t3.writes.lock().unwrap(), [Some(icon.clone())]);
    visual.read(|cx| {
        assert_eq!(
            okilum_shell_kit::project_avatar::avatar(&project, cx),
            Avatar::Icon(icon.clone())
        );
    });
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(visual.debug_bounds("reader-error-toast").is_none());

    let refusing = Arc::new(IconT3 {
        refuse: true,
        icon: Mutex::new(Some(icon.clone())),
        ..Default::default()
    });
    let rocket = ProjectIcon::Emoji {
        emoji: "🚀".into()
    };
    reader.update(visual, |r| {
        connect(r, &refusing);
        r.save_project_icon(project.clone(), Some(rocket.clone()));
        assert_eq!(
            okilum_shell_kit::project_avatar::avatar(&project, r.app()),
            Avatar::Icon(rocket.clone())
        );
    });
    visual.run_until_parked();
    assert_eq!(*refusing.writes.lock().unwrap(), [Some(rocket.clone())]);
    visual.read(|cx| {
        assert_eq!(
            okilum_shell_kit::project_avatar::avatar(&project, cx),
            Avatar::Icon(icon.clone()),
            "the icon T3 kept is back"
        );
    });
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        visual.debug_bounds("reader-error-toast").is_some(),
        "the refusal is a toast"
    );
    assert!(!std::fs::read_to_string(&manifest)
        .unwrap()
        .contains("icon:"));
}
