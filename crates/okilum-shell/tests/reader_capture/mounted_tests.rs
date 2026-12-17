//! Mounted production menu item and existing composer, never a synthetic callback.
use ::core::prelude::v1::test;
use gpui::{px, size, Entity, Modifiers, TestAppContext, VisualTestContext};
use gpui_component::WindowExt as _;
use okilum_core::capture;
use okilum_shell::reader_capture_fixture::{
    self as harness, composer, hold, CaptureMenuHost, CaptureReader,
};
use okilum_shell_platform::reader_capture::composer::CaptureComposer;
use std::path::PathBuf;

struct Fixture {
    reader: CaptureReader,
    host: CaptureMenuHost,
    root: PathBuf,
    session: PathBuf,
    original: Vec<u8>,
    _directory: tempfile::TempDir,
}
fn fixture(cx: &mut TestAppContext) -> (Fixture, &mut VisualTestContext) {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("vault");
    let session = directory.path().join("state");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&session).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&session, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let original = b"# Untouched\r\nUnicode: \xce\xbb\r\n".to_vec();
    std::fs::write(root.join("start.md"), &original).unwrap();
    cx.update(harness::init);
    let (reader, host, visual) = CaptureReader::open(
        root.clone(),
        "start.md",
        session.clone(),
        directory.path().join("index"),
        directory.path().join("panels.json"),
        cx,
    );
    visual.simulate_resize(size(px(1400.), px(1000.)));
    visual.run_until_parked();
    (
        Fixture {
            reader,
            host,
            root,
            session,
            original,
            _directory: directory,
        },
        visual,
    )
}
fn menu(visual: &mut VisualTestContext) {
    visual.run_until_parked();
    let bounds = visual
        .debug_bounds("capture-test-menu")
        .expect("real menu trigger painted");
    visual.simulate_click(bounds.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(
        visual.update(|window, cx| window.is_action_available(&gpui_base::actions::SelectDown, cx)),
        "actual PopupMenu focused"
    );
}
fn choose(visual: &mut VisualTestContext) {
    visual.simulate_keystrokes("down enter");
    visual.run_until_parked();
}
fn click(visual: &mut VisualTestContext, selector: &'static str) {
    let bounds = visual
        .debug_bounds(selector)
        .expect("actual capture control painted");
    visual.simulate_click(bounds.center(), Modifiers::default());
    visual.run_until_parked();
}
fn unchanged(f: &Fixture) {
    assert_eq!(std::fs::read(f.root.join("start.md")).unwrap(), f.original);
    assert_eq!(
        std::fs::read_dir(&f.root).unwrap().count(),
        1,
        "opening/checkpointing never publishes notes"
    );
}
async fn open(f: &Fixture, visual: &mut VisualTestContext) -> Entity<CaptureComposer> {
    f.reader.ready(visual).await;
    let (reached, release, finished) = hold(&f.root);
    menu(visual);
    choose(visual);
    reached.await.unwrap();
    assert!(
        composer(&f.root).is_none(),
        "pre-publication hold actually intercepted preparation"
    );
    release.send(()).unwrap();
    finished.await.unwrap();
    let view = composer(&f.root).unwrap_or_else(|| {
        let preparation = harness::preparation();
        panic!("current owner did not publish composer; actual preparation={preparation:?}");
    });
    visual.condition(&view, |view, _| !view.loading).await;
    visual.run_until_parked();
    assert!(visual.debug_bounds("capture-composer-dialog").is_some());
    view
}

#[gpui::test]
async fn capture_ready_menu_close_reopen_keeps_durable_draft(cx: &mut TestAppContext) {
    let (f, visual) = fixture(cx);
    let view = open(&f, visual).await;
    visual.simulate_input("Retained \u{03bb} capture\n");
    visual
        .condition(&view, |view, _| view.persisted == Some(view.generation))
        .await;
    let (text, records) = view.read_with(visual, |view, _| {
        (
            view.draft.text.clone(),
            view.entry_namespace.as_ref().unwrap().records.clone(),
        )
    });
    assert!(!text.is_empty(), "real focused input reached composer");
    click(visual, "capture-cancel");
    visual
        .condition(&view, |view, _| view.entry_retained.is_none())
        .await;
    assert!(visual.debug_bounds("capture-composer-dialog").is_none());
    let recovered = capture::load_recovery(&f.root, &records).unwrap();
    assert!(recovered.drafts.iter().any(|draft| draft.text == text));
    let reopened = open(&f, visual).await;
    reopened.read_with(visual, |view, _| {
        assert!(view.recovered.iter().any(|draft| draft.text == text))
    });
    unchanged(&f);
}

async fn stale(cx: &mut TestAppContext, kind: &str) {
    let (f, visual) = fixture(cx);
    f.reader.ready(visual).await;
    let (reached, release, finished) = hold(&f.root);
    menu(visual);
    choose(visual);
    reached.await.unwrap();
    assert!(composer(&f.root).is_none());
    match kind {
        "root" => visual.update(|_, cx| {
            f.reader
                .set_vault_root(f.root.with_file_name("other-vault"), cx)
        }),
        "session" => visual.update(|_, cx| {
            f.reader
                .set_session_directory(f.session.with_file_name("other-state"), cx)
        }),
        "reader" => {
            visual.update(|_, cx| f.host.detach_reader(cx));
            // Root/session cases exercise a still-live captured Reader. This
            // case additionally destroys the actual asking entity below.
        }
        _ => unreachable!(),
    }
    if kind == "reader" {
        let root = f.root.clone();
        let original = f.original.clone();
        drop(f.reader);
        release.send(()).unwrap();
        finished.await.unwrap();
        assert!(composer(&root).is_none());
        assert_eq!(std::fs::read(root.join("start.md")).unwrap(), original);
    } else {
        release.send(()).unwrap();
        finished.await.unwrap();
        assert!(
            composer(&f.root).is_none(),
            "stale completion cannot publish a composer"
        );
        assert!(!visual.update(|window, cx| window.has_active_dialog(cx)));
        unchanged(&f);
    }
}
#[gpui::test]
async fn capture_ready_root_rebind_after_preparation_refuses(cx: &mut TestAppContext) {
    stale(cx, "root").await;
}
#[gpui::test]
async fn capture_ready_session_rebind_after_preparation_refuses(cx: &mut TestAppContext) {
    stale(cx, "session").await;
}
#[gpui::test]
async fn capture_ready_reader_release_after_preparation_refuses(cx: &mut TestAppContext) {
    stale(cx, "reader").await;
}

#[gpui::test]
async fn capture_ready_stale_open_menu_refuses_before_namespace(cx: &mut TestAppContext) {
    let (f, visual) = fixture(cx);
    f.reader.ready(visual).await;
    menu(visual);
    assert!(
        !f.session.join("capture-records-v1").exists(),
        "menu construction performs no storage preparation"
    );
    visual.update(|_, cx| {
        f.reader
            .set_session_directory(f.session.with_file_name("replacement-state"), cx)
    });
    choose(visual);
    assert!(composer(&f.root).is_none());
    assert!(
        !f.session.join("capture-records-v1").exists(),
        "stale menu click has no namespace authority"
    );
    unchanged(&f);
}

#[gpui::test]
async fn capture_ready_failed_checkpoint_retains_composer_and_text(cx: &mut TestAppContext) {
    let (f, visual) = fixture(cx);
    let view = open(&f, visual).await;
    visual.simulate_input("Do not discard on storage failure");
    visual
        .condition(&view, |view, _| view.persisted == Some(view.generation))
        .await;
    let (text, identity) = view.read_with(visual, |view, _| {
        (
            view.draft.text.clone(),
            view.entry_namespace
                .as_ref()
                .unwrap()
                .records
                .join("identity.json"),
        )
    });
    let bytes = std::fs::read(&identity).unwrap();
    let mut changed: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    changed["root"] = serde_json::json!(f.root.with_file_name("foreign"));
    std::fs::write(&identity, serde_json::to_vec(&changed).unwrap()).unwrap();
    click(visual, "capture-cancel");
    visual
        .condition(&view, |view, _| !view.busy && view.error.is_some())
        .await;
    view.read_with(visual, |view, _| {
        assert_eq!(view.draft.text, text);
        assert!(view.entry_retained.is_some());
        assert!(
            !view.entry_close_ready,
            "failed identity/checkpoint never authorizes close"
        );
    });
    assert!(visual.debug_bounds("capture-composer-dialog").is_some());
    std::fs::write(&identity, bytes).unwrap();
    click(visual, "capture-cancel");
    visual
        .condition(&view, |view, _| view.entry_retained.is_none())
        .await;
    unchanged(&f);
}
