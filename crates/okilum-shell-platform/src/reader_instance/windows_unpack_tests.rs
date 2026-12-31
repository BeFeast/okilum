//! Start a second copy between the old owner's exit and Velopack's relaunch.
use super::*;
use crate::windows_update_restart as restart;
use ::core::prelude::v1::test;
use std::process::Command;

const FILE: &str = "update-restart-requests.json";
const CHILD: &str = "OKILUM_UNPACK_TEST_STATE";
const NAME: &str = "reader_instance::update_restart_tests::windows_unpack_tests::launch_child";

fn setup() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path();
    let record = restart::prepare(
        state,
        "51173",
        "51186",
        "example",
        &restart::install_id(state),
    )
    .unwrap();
    let attempt = record.arguments()[1].to_str().unwrap().to_owned();
    let saved = serde_json::json!({"no_history": true, "requests": [
        Request { link: Some(A.into()), ..Default::default() },
        Request { link: Some(B.into()), ..Default::default() }
    ]});
    std::fs::write(state.join(FILE), saved.to_string()).unwrap();
    record.finish(Ok::<(), ()>(())).unwrap();
    std::fs::write(state.join("helper-running"), "51173").unwrap();
    (dir, attempt)
}

fn launch(state: &Path, link: Option<&str>, attempt: Option<&str>) -> anyhow::Result<Instance> {
    let mut request = intent();
    request.vault = None;
    request.link = link.map(str::to_owned);
    let Some(reservation) = StartupReservation::for_install(
        state.into(),
        attempt,
        request.clone(),
        Vec::new(),
        false,
        Some(state),
        |root| {
            if std::env::var_os("OKILUM_UNPACK_CONTEND").is_some() {
                std::fs::write(root.join(std::process::id().to_string()), "ready").unwrap();
            }
            root.join("helper-running").exists()
        },
    )?
    else {
        return Ok(Instance::Forwarded);
    };
    connect_reserved(state.into(), request, Some(reservation))
}

#[test]
fn launch_child() {
    let Some(state) = std::env::var_os(CHILD).map(PathBuf::from) else {
        return;
    };
    let link = std::env::var("OKILUM_UNPACK_LINK").ok();
    let attempt = std::env::var("OKILUM_UNPACK_ATTEMPT").ok();
    let instance = launch(&state, link.as_deref(), attempt.as_deref()).unwrap();
    if let Instance::Primary(_lock, rx) = instance {
        let links: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok())
            .map(|r| r.link.unwrap())
            .collect();
        std::fs::write(state.join("opened"), serde_json::to_vec(&links).unwrap()).unwrap();
    }
}

fn child(state: &Path, link: Option<&str>, attempt: Option<&str>) -> Command {
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.args(["--exact", NAME, "--nocapture"]).env(CHILD, state);
    if let Some(link) = link {
        cmd.env("OKILUM_UNPACK_LINK", link);
    }
    if let Some(id) = attempt {
        cmd.env("OKILUM_UNPACK_ATTEMPT", id);
    }
    cmd
}

fn run(cmd: &mut Command) {
    let out = cmd.output().unwrap();
    assert!(
        out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn opened(state: &Path) -> Vec<String> {
    serde_json::from_slice(&std::fs::read(state.join("opened")).unwrap()).unwrap()
}

#[test]
fn plain_old_launch_leaves_the_snapshot_for_the_tagged_relaunch() {
    let (dir, id) = setup();
    let state = dir.path();
    let before = std::fs::read(state.join(FILE)).unwrap();
    run(&mut child(state, None, None));
    assert!(
        !state.join(DESCRIPTOR).exists(),
        "old build became the Reader owner"
    );
    assert!(!state.join("opened").exists());
    assert!(
        !state.join("reader-instance.lock").exists(),
        "plain launch reserved a lock"
    );
    assert_eq!(std::fs::read(state.join(FILE)).unwrap(), before);
    run(&mut child(state, None, Some(&id)));
    assert_eq!(opened(state), [A, B]);
    assert!(!state.join(FILE).exists());
    run(&mut child(state, None, Some(&id)));
    assert!(opened(state).is_empty());
}

#[test]
fn old_link_launches_append_until_the_new_build_takes_over() {
    let (dir, id) = setup();
    let state = dir.path();
    let mut expected = vec![A.to_owned(), B.to_owned()];
    for i in 0..28 {
        let link = format!("okilum://v/Notes/{i}.md");
        run(&mut child(state, Some(&link), None));
        assert!(
            !state.join(DESCRIPTOR).exists(),
            "old build published IPC during unpack"
        );
        expected.push(link);
    }
    let batch: serde_json::Value =
        serde_json::from_slice(&std::fs::read(state.join(FILE)).unwrap()).unwrap();
    assert_eq!(batch["no_history"], true);
    assert_eq!(batch["requests"].as_array().unwrap().len(), expected.len());
    run(&mut child(state, None, Some(&id)));
    assert_eq!(opened(state), expected);
    assert!(!state.join(FILE).exists());
}

#[test]
fn concurrent_launches_preserve_every_append_and_file_order() {
    let (dir, id) = setup();
    let state = dir.path();
    let links: Vec<_> = (0..12)
        .map(|i| format!("okilum://v/Notes/C{i}.md"))
        .collect();
    // Hold the profile until all senders have found the live attempt.
    // Even the first child must contend instead of finishing before the next starts.
    let held = open_lock(state).unwrap();
    held.try_lock().unwrap();
    let children: Vec<_> = links
        .iter()
        .map(|link| {
            child(state, Some(link), None)
                .env("OKILUM_UNPACK_CONTEND", "1")
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    let deadline = Instant::now() + Duration::from_secs(8);
    let ready = || {
        children
            .iter()
            .all(|child| state.join(child.id().to_string()).exists())
    };
    while !ready() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    let all_ready = ready();
    drop(held);
    for process in children {
        let out = process.wait_with_output().unwrap();
        assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"));
    }
    assert!(all_ready, "all senders reached the active helper check");
    assert!(!state.join(DESCRIPTOR).exists());
    let batch: serde_json::Value =
        serde_json::from_slice(&std::fs::read(state.join(FILE)).unwrap()).unwrap();
    let order: Vec<_> = batch["requests"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["link"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(order[..2], [A, B]);
    let mut appended = order[2..].to_vec();
    appended.sort();
    let mut expected = links;
    expected.sort();
    assert_eq!(appended, expected);
    run(&mut child(state, None, Some(&id)));
    assert_eq!(opened(state), order);
}

#[test]
fn late_sender_uses_ipc_after_consumption_even_with_live_record() {
    let (dir, id) = setup();
    let state = dir.path();
    let Instance::Primary(_owner, rx) = launch(state, None, Some(&id)).unwrap() else {
        panic!("tagged launch needs the lock")
    };
    assert!(!state.join(FILE).exists());
    run(&mut child(state, Some(C), None));
    let got: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok())
        .map(|r| r.link.unwrap())
        .collect();
    assert_eq!(got, [A, B, C]);
    assert!(!state.join(FILE).exists());
}

#[test]
fn manual_start_after_helper_exit_takes_the_saved_and_late_links_once() {
    let (dir, _) = setup();
    let state = dir.path();
    run(&mut child(state, Some(C), None));
    std::fs::remove_file(state.join("helper-running")).unwrap();
    run(&mut child(state, None, None));
    assert_eq!(opened(state), [A, B, C]);
    run(&mut child(state, None, None));
    assert!(opened(state).is_empty());
}

#[test]
fn install_and_age_must_match_before_looking_for_the_helper() {
    for case in [
        "portable",
        "elsewhere",
        "expired",
        "future",
        "corrupt",
        "tagged",
    ] {
        let (dir, id) = setup();
        let state = dir.path();
        let other = state.join("different");
        let root = match case {
            "portable" => None,
            "elsewhere" => Some(other.as_path()),
            _ => Some(state),
        };
        let path = state.join(format!("windows-update-restart-{id}"));
        if matches!(case, "expired" | "future" | "corrupt") {
            let content = std::fs::read_to_string(&path).unwrap();
            let age = match case {
                "expired" => "0",
                "future" => "18446744073709551615",
                _ => "broken",
            };
            let changed = content
                .lines()
                .map(|line| {
                    if line.starts_with("armed_at=") {
                        format!("armed_at={age}")
                    } else {
                        line.to_owned()
                    }
                })
                .collect::<Vec<_>>()
                .join("\n");
            std::fs::write(path, changed).unwrap();
        }
        let reservation = StartupReservation::for_install(
            state.into(),
            (case == "tagged").then_some(id.as_str()),
            intent(),
            vec![],
            false,
            root,
            |_| panic!("helper should not be queried"),
        )
        .unwrap()
        .unwrap();
        assert!(reservation.allows_auto_apply(), "{case}");
    }
}

#[test]
fn no_initial_batch_and_write_failure() {
    let (dir, _) = setup();
    let state = dir.path();
    std::fs::remove_file(state.join(FILE)).unwrap();
    assert!(matches!(
        launch(state, Some(C), None).unwrap(),
        Instance::Forwarded
    ));
    let path = state.join(FILE);
    let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved["requests"][0]["link"], C);
    std::fs::write(&path, b"unreadable batch").unwrap();
    assert!(launch(state, Some(B), None).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), b"unreadable batch");
    assert!(!state.join(DESCRIPTOR).exists());
}

#[test]
fn update_begins_while_an_ordinary_sender_is_in_the_sdk() {
    let (dir, id) = setup();
    let state = dir.path();
    let old = open_lock(state).unwrap();
    old.try_lock().unwrap();
    std::fs::remove_file(state.join("helper-running")).unwrap();
    let request = LaunchIntent {
        link: Some(C.into()),
        ..Default::default()
    };
    let reserve = |intent| {
        StartupReservation::for_install(
            state.into(),
            None,
            intent,
            vec![],
            false,
            Some(state),
            |root| root.join("helper-running").exists(),
        )
        .unwrap()
        .unwrap()
    };
    let plain = reserve(LaunchIntent::default());
    let reservation = reserve(request.clone());
    assert!(!reservation.allows_auto_apply());
    std::fs::write(state.join("helper-running"), "51173").unwrap();
    drop(old);
    let before = std::fs::read(state.join(FILE)).unwrap();
    assert!(matches!(
        connect_reserved(state.into(), LaunchIntent::default(), Some(plain)).unwrap(),
        Instance::Forwarded
    ));
    assert_eq!(std::fs::read(state.join(FILE)).unwrap(), before);
    assert!(matches!(
        connect_reserved(state.into(), request, Some(reservation)).unwrap(),
        Instance::Forwarded
    ));
    run(&mut child(state, None, Some(&id)));
    assert_eq!(opened(state), [A, B, C]);
}

#[cfg(target_os = "linux")]
#[test]
fn live_helper_is_matched_by_executable_path_and_stops_deferral_on_exit() {
    let (dir, _) = setup();
    let state = dir.path();
    let binary = state.join("Update.exe");
    std::fs::copy("/bin/sleep", &binary).unwrap();
    let mut helper = Command::new(binary).arg("30").spawn().unwrap();
    let probe = |root: &Path| restart::update_helper_running(Some(root), "example");
    let running = probe(state);
    let unrelated = probe(&state.join("another-install"));
    let during = StartupReservation::for_install(
        state.into(),
        None,
        LaunchIntent::default(),
        vec![],
        false,
        Some(state),
        probe,
    );
    helper.kill().unwrap();
    helper.wait().unwrap();
    assert!(
        running && !unrelated,
        "match only this installation's process"
    );
    assert!(during.unwrap().is_none());
    let manual = StartupReservation::for_install(
        state.into(),
        None,
        LaunchIntent::default(),
        vec![],
        false,
        Some(state),
        probe,
    )
    .unwrap();
    assert!(manual.unwrap().allows_auto_apply());
}
