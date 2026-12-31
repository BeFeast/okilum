use okilum_shell::reader_instance_fixture::{connect, connect_reserved};
use okilum_shell::reader_open_fixture::Opts;
use okilum_shell_platform::reader_instance::{
    Endpoint, Instance, Ownership, Request, StartupReservation,
};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::time::Duration;

struct PrimaryFixture {
    _lock: Ownership,
    requests: async_channel::Receiver<Request>,
    endpoint: Endpoint,
}

impl PrimaryFixture {
    fn start(opts: &Opts, reservation: Option<StartupReservation>) -> Self {
        let Instance::Primary(lock, requests) = connect_reserved(opts, reservation).unwrap() else {
            panic!("fixture must own its listener");
        };
        let directory = opts.session_directory.as_ref().unwrap();
        let endpoint =
            serde_json::from_slice(&std::fs::read(directory.join("reader-instance.json")).unwrap())
                .unwrap();
        Self {
            _lock: lock,
            requests,
            endpoint,
        }
    }

    fn wake_listener(&self) -> anyhow::Result<()> {
        let address = (std::net::Ipv4Addr::LOCALHOST, self.endpoint.port).into();
        let timeout = Duration::from_secs(2);
        let mut stream = TcpStream::connect_timeout(&address, timeout)?;
        stream.set_read_timeout(Some(timeout))?;
        stream.set_write_timeout(Some(timeout))?;
        // A valid request wakes accept. The closed channel makes the
        // listener exit before it can acknowledge or dispatch the request.
        serde_json::to_writer(
            &mut stream,
            &serde_json::json!({
                "nonce": self.endpoint.nonce,
                "use_html": false,
                "copy_source": false,
                "jump": false,
            }),
        )?;
        stream.write_all(b"\n")?;
        anyhow::ensure!(
            stream.read(&mut [0; 1])? == 0,
            "closed fixture acknowledged a request"
        );
        Ok(())
    }
}

impl Drop for PrimaryFixture {
    fn drop(&mut self) {
        self.requests.close();
        let result = self.wake_listener();
        if !std::thread::panicking() {
            result.expect("stop fixture listener");
        }
    }
}

#[test]
fn windows_startup_reservation_remains_owned_until_primary_handoff() {
    let fixture = tempfile::tempdir().unwrap();
    let directory = fixture.path().join("state");
    let first = StartupReservation::reserve(directory.clone()).unwrap();
    assert!(
        first.allows_auto_apply(),
        "cold primary may consider a verified update"
    );
    let competing = StartupReservation::reserve(directory.clone()).unwrap();
    assert!(
        !competing.allows_auto_apply(),
        "startup itself owns the lock before IPC exists"
    );
    assert!(!directory.join("reader-instance.json").exists());
    let opts = Opts {
        session_directory: Some(directory.clone()),
        ..Default::default()
    };
    let primary = PrimaryFixture::start(&opts, Some(first));
    assert!(!StartupReservation::reserve(directory.clone())
        .unwrap()
        .allows_auto_apply());
    assert!(matches!(
        connect_reserved(&opts, Some(competing)).unwrap(),
        Instance::Forwarded
    ));
    primary.requests.try_recv().unwrap();
    drop(primary);
    assert!(
        StartupReservation::reserve(directory)
            .unwrap()
            .allows_auto_apply(),
        "owner exit releases reservation"
    );
}

#[test]
fn windows_rejected_profile_releases_reservation_and_owner_exit_allows_handoff() {
    let fixture = tempfile::tempdir().unwrap();
    let directory = fixture.path().join("state");
    let reserved = StartupReservation::reserve(directory.clone()).unwrap();
    let wrong = Opts {
        session_directory: Some(fixture.path().join("other")),
        ..Default::default()
    };
    assert!(connect_reserved(&wrong, Some(reserved)).is_err());
    let owner = StartupReservation::reserve(directory.clone()).unwrap();
    assert!(
        owner.allows_auto_apply(),
        "profile refusal closes the old lock handle"
    );
    let waiting = StartupReservation::reserve(directory.clone()).unwrap();
    assert!(!waiting.allows_auto_apply());
    drop(owner);
    let opts = Opts {
        session_directory: Some(directory),
        ..Default::default()
    };
    let _primary = PrimaryFixture::start(&opts, Some(waiting));
}

#[test]
fn second_launch_delivers_vault_and_note_to_the_lock_owner() {
    let fixture = tempfile::tempdir().unwrap();
    let opts = Opts {
        session_directory: Some(fixture.path().join("state")),
        vault: Some(PathBuf::from("relative vault")),
        note: Some("note.md".into()),
        ..Default::default()
    };
    let primary = PrimaryFixture::start(&opts, None);
    assert!(matches!(connect(&opts).unwrap(), Instance::Forwarded));
    let request = primary.requests.try_recv().unwrap();
    assert_eq!(
        request.vault,
        Some(std::env::current_dir().unwrap().join("relative vault"))
    );
    assert_eq!(request.note.as_deref(), Some("note.md"));
    assert_eq!(request.session_directory, opts.session_directory);
    assert!(
        primary.requests.try_recv().is_err(),
        "one launch creates one request"
    );
    let different = Opts {
        session_directory: Some(fixture.path().join("isolated-state")),
        ..Default::default()
    };
    let _isolated = PrimaryFixture::start(&different, None);
}

#[test]
fn second_launch_preserves_single_file_intent() {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().join("state");
    let primary = Opts {
        session_directory: Some(state.clone()),
        ..Default::default()
    };
    let primary = PrimaryFixture::start(&primary, None);
    let single = Opts {
        session_directory: Some(state),
        open_path: Some(PathBuf::from("vault/Beta.md")),
        single_file: true,
        ..Default::default()
    };
    assert!(matches!(connect(&single).unwrap(), Instance::Forwarded));
    let request = primary.requests.try_recv().unwrap();
    assert!(request.single_file);
    assert_eq!(
        request.path,
        Some(std::env::current_dir().unwrap().join("vault/Beta.md"))
    );
    assert!(request.vault.is_none());
}

#[cfg(target_os = "linux")]
#[test]
fn fixture_closes_its_listener_fds() {
    const PROBE: &str = "OKILUM_INSTANCE_FD_PROBE";
    const NAME: &str = "reader_instance::tests::fixture_closes_its_listener_fds";
    const CYCLES: usize = 16;
    if std::env::var_os(PROBE).is_none() {
        // A dedicated process keeps other tests' sockets out of the census.
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", NAME, "--nocapture"])
            .env(PROBE, "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("Listener descriptor probe passed"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        print!("{stdout}");
        return;
    }

    fn socket_count() -> usize {
        std::fs::read_dir("/proc/self/fd")
            .unwrap()
            .filter_map(|entry| std::fs::read_link(entry.ok()?.path()).ok())
            .filter(|target| {
                target
                    .as_os_str()
                    .as_encoded_bytes()
                    .starts_with(b"socket:[")
            })
            .count()
    }

    let baseline = socket_count();
    let fixture = tempfile::tempdir().unwrap();
    for cycle in 0..CYCLES {
        let opts = Opts {
            session_directory: Some(fixture.path().join(cycle.to_string())),
            ..Default::default()
        };
        let primary = PrimaryFixture::start(&opts, None);
        if cycle == 0 {
            assert_eq!(
                socket_count(),
                baseline + 1,
                "positive control: the fixture's live listener occupies one socket fd"
            );
        }
        drop(primary);
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(1);
    while socket_count() > baseline && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        socket_count(),
        baseline,
        "listener fds survived {CYCLES} fixture teardowns"
    );
    // The parent process reads this line; shipped sources avoid the panicking print macros.
    use std::io::Write as _;
    let _ = writeln!(
        std::io::stdout(),
        "Listener descriptor probe passed: live +1, {CYCLES} cycles, baseline {baseline}"
    );
}

#[cfg(target_os = "linux")]
fn okilum(home: &std::path::Path, update: bool) -> std::process::Command {
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_okilum"));
    command
        .env("HOME", home)
        .env("XDG_STATE_HOME", home.join("state"))
        // It comes before XDG_STATE_HOME, and other tests of this binary set it
        // for the whole process (`reader_outline_fixture::init`).
        .env_remove("OKILUM_STATE_DIR")
        .env_remove("APPIMAGE")
        .env_remove("APPDIR")
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("OKILUM_APPIMAGE_UPDATE_RECEIPT");
    if update {
        command.env("OKILUM_APPIMAGE_UPDATE_RECEIPT", home.join("stage"));
    }
    command
}

/// The helper restores the previous version as soon as this process ends, so
/// the window that explains a refused start would only delay that (#4254).
#[cfg(target_os = "linux")]
#[test]
fn a_refused_first_start_of_an_update_ends_without_a_window() {
    use std::time::Instant;
    let home = tempfile::tempdir().unwrap();
    let state = home.path().join("state/okilum");
    std::fs::create_dir_all(&state).unwrap();
    // Another process owns the lock and answers nobody.
    let lock = std::fs::File::create(state.join("reader-instance.lock")).unwrap();
    lock.lock().unwrap();
    // A display that never answers: a process that opens a window waits here.
    let display = home.path().join("display");
    let _display = std::os::unix::net::UnixListener::bind(&display).unwrap();
    for update in [false, true] {
        let mut child = okilum(home.path(), update)
            .env("WAYLAND_DISPLAY", &display)
            .env("XDG_RUNTIME_DIR", home.path())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(if update { 20 } else { 6 });
        let ended = loop {
            let ended = child.try_wait().unwrap();
            if ended.is_some() || Instant::now() >= deadline {
                break ended;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let _ = child.kill();
        child.wait().unwrap();
        let code = ended.map(|status| status.code());
        // The ordinary start is the control: it does go on to its window.
        assert_eq!(code, update.then_some(Some(1)), "update {update}");
    }
}

/// The native message of a launch without a first window (#4009) must not come
/// from the first start of an update either: the helper speaks to the user.
#[cfg(target_os = "linux")]
#[test]
fn a_refused_first_start_of_an_update_shows_no_native_message() {
    use std::os::unix::fs::PermissionsExt as _;
    let home = tempfile::tempdir().unwrap();
    let state = home.path().join("state/okilum");
    std::fs::create_dir_all(&state).unwrap();
    let lock = std::fs::File::create(state.join("reader-instance.lock")).unwrap();
    lock.lock().unwrap();
    let message = home.path().join("message");
    let zenity = home.path().join("zenity");
    std::fs::write(&zenity, "#!/bin/sh\necho \"$*\" > \"$HOME/message\"\n").unwrap();
    std::fs::set_permissions(&zenity, std::fs::Permissions::from_mode(0o755)).unwrap();
    for update in [true, false] {
        let ended = okilum(home.path(), update)
            .env("PATH", format!("{}:/usr/bin:/bin", home.path().display()))
            .env_remove("GPUI_HEADLESS")
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        assert_eq!(ended.code(), Some(1), "update {update}");
        // It is a process of its own. The ordinary start, which finds no
        // display for its window, is the control.
        for _ in 0..if update { 20 } else { 100 } {
            if message.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        assert_eq!(message.exists(), !update, "update {update}");
    }
}

/// The update helper must tell this from a user's quit (#4252).
#[cfg(target_os = "linux")]
#[test]
fn the_first_start_of_an_update_reports_that_it_handed_over() {
    let home = tempfile::tempdir().unwrap();
    let opts = Opts {
        session_directory: Some(home.path().join("state/okilum")),
        ..Default::default()
    };
    let primary = PrimaryFixture::start(&opts, None);
    for (update, status) in [(false, 0), (true, okilum_appimage::HANDED_OVER_EXIT)] {
        let ended = okilum(home.path(), update).status().unwrap();
        assert_eq!(ended.code(), Some(status), "update {update}");
        primary.requests.try_recv().expect("the request arrived");
    }
}

/// Which tests ran before in this process must not matter: with the state folder
/// that some of them set, the started Okilum finds no owner and becomes one.
#[cfg(target_os = "linux")]
#[test]
fn a_started_okilum_ignores_the_state_folder_of_other_tests() {
    let elsewhere = tempfile::tempdir().unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "reader_instance::tests::the_first_start_of_an_update_reports_that_it_handed_over",
            "--exact",
        ])
        .env("OKILUM_STATE_DIR", elsewhere.path())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("test result: ok. 1 passed"),
        "{stdout}{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// The owner quits after the lock check (#4342). An ordinary start becomes the
/// owner. The first start of an update must not: it ends with its status 1.
#[cfg(target_os = "linux")]
#[test]
fn only_an_ordinary_start_takes_over_from_an_owner_that_quit() {
    use std::io::BufRead as _;
    for update in [true, false] {
        let home = tempfile::tempdir().unwrap();
        let state = home.path().join("state/okilum");
        std::fs::create_dir_all(&state).unwrap();
        let lock = std::fs::File::create(state.join("reader-instance.lock")).unwrap();
        lock.lock().unwrap();
        let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let endpoint = serde_json::json!({ "port": port, "pid": 1, "nonce": "quitting" });
        let descriptor = state.join("reader-instance.json");
        std::fs::write(&descriptor, endpoint.to_string()).unwrap();
        let mut child = okilum(home.path(), update)
            .env_remove("GPUI_HEADLESS")
            .env("PATH", "/nonexistent")
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let (mut stream, _) = listener.accept().unwrap();
        std::io::BufReader::new(&mut stream)
            .read_line(&mut String::new())
            .unwrap();
        drop(listener);
        lock.unlock().unwrap();
        drop(stream);
        // Without a display both end with 1; only an owner has its endpoint.
        assert_eq!(child.wait().unwrap().code(), Some(1), "update {update}");
        let now: Endpoint = serde_json::from_slice(&std::fs::read(&descriptor).unwrap()).unwrap();
        let owner = if update { 1 } else { child.id() };
        assert_eq!(now.pid, owner, "update {update}");
    }
}

/// The arguments of a quitting Okilum reach the queue of the next one (#4255).
#[test]
fn reopen_arguments_reach_the_queue_of_the_started_process() {
    use okilum_shell::reader_open_fixture::{parse_args, Command};
    let fixture = tempfile::tempdir().unwrap();
    let request = |link: &str| {
        serde_json::json!({
            "nonce": "", "use_html": false, "copy_source": false, "jump": false, "link": link
        })
    };
    let links = ["okilum://open?note=a", "okilum://open?note=b"];
    let json = serde_json::json!([request(links[0]), request(links[1])]).to_string();
    let parse = |json: &str| {
        let defaults = Opts {
            session_directory: Some(fixture.path().join("state")),
            ..Default::default()
        };
        parse_args(["--reopen".into(), json.into()], defaults)
    };
    assert!(parse("not JSON").is_err());
    let Command::Launch(opts) = parse(&json).unwrap() else {
        panic!("launch expected");
    };
    let primary = PrimaryFixture::start(&opts, None);
    for link in links {
        let request = primary.requests.try_recv().unwrap();
        assert_eq!(request.link.as_deref(), Some(link));
    }
    assert!(primary.requests.try_recv().is_err());
}

/// `--reopen` cannot name another profile: it has a lock of its own.
#[test]
fn a_reopened_draft_stays_in_the_profile_whose_lock_is_held() {
    use okilum_shell::reader_open_fixture::{parse_args, Command};
    let fixture = tempfile::tempdir().unwrap();
    let [own, other] = ["own", "other"].map(|name| fixture.path().join(name));
    let profile = |directory: &PathBuf| Opts {
        session_directory: Some(directory.clone()),
        ..Default::default()
    };
    let running = PrimaryFixture::start(&profile(&other), None);
    let files = || {
        let mut names: Vec<_> = std::fs::read_dir(&other)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names.sort();
        names
    };
    let before = files();
    let json = serde_json::json!([{
        "nonce": "", "use_html": false, "copy_source": false, "jump": false,
        "session_directory": other, "new_draft": "6f1c0c4e-6a0b-4d3c-9b0e-0d8f2f1f7a11"
    }]);
    let arguments = ["--reopen".into(), json.to_string().into()];
    let Command::Launch(opts) = parse_args(arguments, profile(&own)).unwrap() else {
        panic!("launch expected");
    };
    let started = PrimaryFixture::start(&opts, None);
    let request = started.requests.try_recv().unwrap();
    assert!(request.new_draft.is_some(), "control: it is the draft");
    assert_eq!(request.session_directory.as_ref(), Some(&own));
    assert_eq!(files(), before);
    assert!(running.requests.try_recv().is_err());
}

/// #4289: the update helper refuses an update and starts the installed version
/// again while the user's Okilum already owns the instance lock. The helper's
/// start must forward the refusal reason with its open request.
#[cfg(target_os = "linux")]
#[test]
fn a_refused_update_relaunch_forwards_its_reason_to_the_running_instance() {
    use std::io::BufRead as _;
    let home = tempfile::tempdir().unwrap();
    let state = home.path().join("state/okilum");
    std::fs::create_dir_all(&state).unwrap();
    let lock = std::fs::File::create(state.join("reader-instance.lock")).unwrap();
    lock.lock().unwrap();
    let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let endpoint =
        serde_json::json!({ "port": port, "pid": std::process::id(), "nonce": "running" });
    std::fs::write(state.join("reader-instance.json"), endpoint.to_string()).unwrap();
    let mut child = okilum(home.path(), false)
        .env("OKILUM_APPIMAGE_UPDATE_REFUSED", "disk-full")
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let (mut stream, _) = listener.accept().unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut line = String::new();
    std::io::BufReader::new(&mut stream)
        .read_line(&mut line)
        .unwrap();
    stream.write_all(b"OK\n").unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(0));
    let payload: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(payload["nonce"].as_str(), Some("running"));
    assert_eq!(
        payload["update_refused"].as_str(),
        Some("disk-full"),
        "forwarded request omitted update_refused: {line}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn r2_rolled_back_second_start_forwards_notice_and_persists_record() {
    use std::io::BufRead as _;
    use std::os::unix::fs::PermissionsExt as _;

    let home = tempfile::tempdir().unwrap();
    let state = home.path().join("state/okilum");
    std::fs::create_dir_all(&state).unwrap();
    let stage = tempfile::Builder::new()
        .prefix(".okilum-update-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in(home.path())
        .unwrap();
    let expected = serde_json::json!({
        "schema": 1,
        "platform": "linux-appimage",
        "channel": "beta",
        "build": 8761,
        "version": "0.1.8761",
        "source": "1".repeat(40),
        "filename": "Okilum-x86_64.AppImage",
        "sha256": "a".repeat(64),
        "size": 1024,
        "key": "okilum/linux/builds/8761/Okilum-x86_64.AppImage",
        "fingerprint": okilum_appimage::FINGERPRINT,
        "provenance_sha256": "c".repeat(64),
    });
    std::fs::write(
        stage.path().join("expected.json"),
        serde_json::to_vec(&expected).unwrap(),
    )
    .unwrap();

    let lock = std::fs::File::create(state.join("reader-instance.lock")).unwrap();
    lock.lock().unwrap();
    let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let endpoint =
        serde_json::json!({ "port": port, "pid": std::process::id(), "nonce": "running" });
    std::fs::write(state.join("reader-instance.json"), endpoint.to_string()).unwrap();

    let mut child = okilum(home.path(), false)
        .env("OKILUM_APPIMAGE_ROLLED_BACK", stage.path())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let (mut stream, _) = listener.accept().unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut line = String::new();
    std::io::BufReader::new(&mut stream)
        .read_line(&mut line)
        .unwrap();
    stream.write_all(b"OK\n").unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(0));

    let payload: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(payload["nonce"].as_str(), Some("running"));
    assert_eq!(
        payload["update_rolled_back"].as_bool(),
        Some(true),
        "forwarded request omitted update_rolled_back: {line}"
    );
    assert_eq!(
        payload["update_rolled_back_stage"].as_str(),
        okilum_appimage::FailedUpdate::stage_event_id(stage.path()).as_deref(),
        "forwarded request omitted update_rolled_back_stage: {line}"
    );
    let saved = okilum_appimage::FailedUpdate::load(
        &state.join(okilum_appimage::failed_update::RECORD_FILE),
    )
    .expect("rollback record must be saved before instance handover");
    assert_eq!(saved.build, 8761);
    assert!(saved.notice_unread);
}

/// #4289: opposite order — the helper's start owns the lock first, and the
/// user's ordinary start (or deep link) forwards to it without any refusal.
#[cfg(target_os = "linux")]
#[test]
fn opposite_order_helper_owns_lock_and_user_start_forwards_without_refusal() {
    let home = tempfile::tempdir().unwrap();
    let opts = Opts {
        session_directory: Some(home.path().join("state/okilum")),
        ..Default::default()
    };
    let primary = PrimaryFixture::start(&opts, None);
    let ended = okilum(home.path(), false)
        .arg("okilum://open?note=a")
        .env_remove("OKILUM_APPIMAGE_UPDATE_REFUSED")
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert_eq!(ended.code(), Some(0));
    let request = primary.requests.try_recv().expect("user request arrived");
    assert_eq!(request.link.as_deref(), Some("okilum://open?note=a"));
    assert_eq!(request.update_refused, None);
    assert!(primary.requests.try_recv().is_err());

    // Plain ordinary second start also carries no refusal.
    let plain = okilum(home.path(), false)
        .env_remove("OKILUM_APPIMAGE_UPDATE_REFUSED")
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert_eq!(plain.code(), Some(0));
    let request = primary.requests.try_recv().expect("plain start arrived");
    assert_eq!(request.link, None);
    assert_eq!(request.update_refused, None);
    assert!(primary.requests.try_recv().is_err());
}

/// #4289: an older running Okilum that does not know `update_refused` still
/// parses the forwarded request and opens the link/note as before.
#[cfg(target_os = "linux")]
#[test]
fn a_refused_update_relaunch_still_works_with_an_older_running_receiver() {
    use std::io::BufRead as _;
    #[derive(serde::Deserialize)]
    struct OlderRequest {
        nonce: String,
        link: Option<String>,
    }
    let home = tempfile::tempdir().unwrap();
    let state = home.path().join("state/okilum");
    std::fs::create_dir_all(&state).unwrap();
    let lock = std::fs::File::create(state.join("reader-instance.lock")).unwrap();
    lock.lock().unwrap();
    let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let endpoint = serde_json::json!({ "port": port, "pid": std::process::id(), "nonce": "older" });
    std::fs::write(state.join("reader-instance.json"), endpoint.to_string()).unwrap();
    let mut child = okilum(home.path(), false)
        .arg("okilum://open?note=a")
        .env("OKILUM_APPIMAGE_UPDATE_REFUSED", "disk-full")
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let (mut stream, _) = listener.accept().unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut line = String::new();
    std::io::BufReader::new(&mut stream)
        .read_line(&mut line)
        .unwrap();
    let older: OlderRequest = serde_json::from_str(&line).unwrap();
    assert_eq!(older.nonce, "older");
    assert_eq!(older.link.as_deref(), Some("okilum://open?note=a"));
    stream.write_all(b"OK\n").unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(0));
}

#[cfg(target_os = "linux")]
mod update_restart_round2 {
    use okilum_shell::reader_open_fixture::{self, Opts};
    use okilum_shell::reader_startup_fixture::{self, UpdateRestart};
    use okilum_shell_platform::reader_instance::{
        connect_reopening, connect_reserved, parse_reopen, quit_cancelled, run_update_restart,
        Instance, LaunchIntent, Queue, Request,
    };
    use std::cell::RefCell;
    use std::ffi::OsString;
    use std::rc::Rc;
    use std::sync::Mutex;
    use std::time::Duration;

    static TEST_LOCK: Mutex<()> = Mutex::new(());

    fn bare_intent() -> LaunchIntent {
        LaunchIntent {
            vault: None,
            open_path: None,
            note: None,
            index_dir: None,
            query: None,
            use_html: false,
            copy_source: false,
            jump: false,
            link: None,
            single_file: false,
            new_draft: false,
            update_refused: None,
            update_rolled_back: false,
            update_rolled_back_stage: None,
            update_restored_manually: false,
        }
    }

    fn dispatch_request(request: Request, cx: &mut gpui::App) {
        if let Some(link) = &request.link {
            reader_open_fixture::open_deep_link(link, cx);
            return;
        }
        let opts = Opts {
            vault: request.vault,
            open_path: request.path,
            note: request.note,
            index_dir: request.index_dir,
            session_directory: request.session_directory,
            query: request.query,
            copy_source: request.copy_source,
            jump: request.jump,
            single_file: request.single_file,
            ..Default::default()
        };
        if opts.vault.is_some() || opts.open_path.is_some() {
            let _ = reader_open_fixture::open_window(opts, cx);
        }
    }

    fn extract_reopen(args: &[OsString]) -> Vec<Request> {
        let Some(pos) = args.iter().position(|a| a == "--reopen") else {
            return Vec::new();
        };
        parse_reopen(&args[pos + 1]).unwrap()
    }

    fn drain_timers(cx: &mut gpui::TestAppContext, steps: usize) {
        for _ in 0..steps {
            cx.executor().advance_clock(Duration::from_millis(100));
            cx.run_until_parked();
        }
    }

    #[gpui::test]
    fn r2_in_flight_file_open_is_carried_until_window_exists_and_not_twice(
        cx: &mut gpui::TestAppContext,
    ) {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        quit_cancelled();
        cx.executor().allow_parking();
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let file = fixture.path().join("solo.md");
        std::fs::write(&file, "# Solo").unwrap();
        let Instance::Primary(lock, rx) =
            connect_reserved(state.clone(), bare_intent(), None).unwrap()
        else {
            panic!("primary");
        };
        let queue = Queue::new(lock, rx);
        let armed_mid = Rc::new(RefCell::new(Vec::<OsString>::new()));
        let armed_mid_copy = armed_mid.clone();
        let windows_mid = Rc::new(RefCell::new(usize::MAX));
        let windows_mid_copy = windows_mid.clone();
        cx.update(|cx| {
            reader_startup_fixture::test_init(cx);
            reader_startup_fixture::install_open(cx);
            reader_startup_fixture::set_test_session_directory(state.clone(), cx);
            queue.clone().serve(cx, move |request, cx| {
                dispatch_request(request, cx);
                // Immediately after `open_window` starts its async resolve, no
                // window exists yet: an update restart here must carry it.
                *windows_mid_copy.borrow_mut() = reader_startup_fixture::reader_snapshots(cx).len();
                let _: anyhow::Result<()> = run_update_restart(
                    cx,
                    |_| Ok(Vec::new()),
                    |args| {
                        *armed_mid_copy.borrow_mut() = args.to_vec();
                        anyhow::bail!("abort so the open can finish")
                    },
                );
            });
        });
        let mut req = bare_intent();
        req.open_path = Some(file.clone());
        req.single_file = true;
        assert!(matches!(
            connect_reserved(state.clone(), req, None).unwrap(),
            Instance::Forwarded
        ));
        drain_timers(cx, 30);
        assert_eq!(
            *windows_mid.borrow(),
            0,
            "control: window did not exist yet"
        );
        let reopened_while_opening = extract_reopen(&armed_mid.borrow());
        assert_eq!(
            reopened_while_opening.len(),
            1,
            "in-flight file open was neither captured nor carried in --reopen"
        );
        // After the open task finishes, the window exists and must not be carried again.
        let windows_after = cx.update(|cx| reader_startup_fixture::reader_snapshots(cx).len());
        assert_eq!(windows_after, 1, "control: window opened");
        let armed_after = Rc::new(RefCell::new(Vec::<OsString>::new()));
        let armed_after_copy = armed_after.clone();
        cx.update(|cx| {
            run_update_restart(
                cx,
                |_| Ok(Vec::new()),
                |args| {
                    *armed_after_copy.borrow_mut() = args.to_vec();
                    Ok(())
                },
            )
            .unwrap();
            cx.quit();
        });
        cx.quit();
        queue.restart();
        assert!(
            extract_reopen(&armed_after.borrow()).is_empty(),
            "settled file open must not be carried twice"
        );
    }

    #[gpui::test]
    fn r2_link_waiting_in_open_link_prompt_is_carried_and_dropped_on_decline(
        cx: &mut gpui::TestAppContext,
    ) {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        quit_cancelled();
        cx.executor().allow_parking();
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let vault = fixture.path().join("UntrustedVault");
        std::fs::create_dir_all(&vault).unwrap();
        let vault = vault.canonicalize().unwrap();
        std::fs::write(vault.join("A.md"), "# A").unwrap();
        let Instance::Primary(lock, rx) =
            connect_reserved(state.clone(), bare_intent(), None).unwrap()
        else {
            panic!("primary");
        };
        let queue = Queue::new(lock, rx);
        let known = vec![vault.clone()];
        cx.update(|cx| {
            reader_startup_fixture::test_init(cx);
            reader_startup_fixture::install_open(cx);
            reader_startup_fixture::install_ui_state(&state, cx);
            reader_startup_fixture::set_test_session_directory(state.clone(), cx);
            queue.clone().serve(cx, move |request, cx| {
                if let Some(link) = &request.link {
                    reader_open_fixture::open_deep_link_among(link, &known, cx);
                }
            });
        });
        let link = "okilum://v/UntrustedVault/A.md";
        let mut req = bare_intent();
        req.link = Some(link.into());
        assert!(matches!(
            connect_reserved(state.clone(), req, None).unwrap(),
            Instance::Forwarded
        ));
        drain_timers(cx, 10);
        let windows = cx.update(|cx| cx.windows().len());
        let readers = cx.update(|cx| reader_startup_fixture::reader_snapshots(cx).len());
        assert_eq!(
            (windows, readers),
            (1, 0),
            "control: Open link prompt window must be open (not a Reader)"
        );
        let armed = Rc::new(RefCell::new(Vec::<OsString>::new()));
        let armed_copy = armed.clone();
        cx.update(|cx| {
            let _: anyhow::Result<()> = run_update_restart(
                cx,
                |_| Ok(Vec::new()),
                |args| {
                    *armed_copy.borrow_mut() = args.to_vec();
                    anyhow::bail!("abort so we can test declining the prompt")
                },
            );
        });
        let reopened = extract_reopen(&armed.borrow());
        assert_eq!(
            reopened.len(),
            1,
            "link waiting in Open link prompt must be carried in --reopen"
        );
        assert_eq!(reopened[0].link.as_deref(), Some(link));

        cx.update(|cx| {
            for window in cx.windows() {
                let _ = window.update(cx, |_, window, _| window.remove_window());
            }
        });
        cx.run_until_parked();
        let armed_declined = Rc::new(RefCell::new(Vec::<OsString>::new()));
        let armed_declined_copy = armed_declined.clone();
        cx.update(|cx| {
            run_update_restart(
                cx,
                |_| Ok(Vec::new()),
                |args| {
                    *armed_declined_copy.borrow_mut() = args.to_vec();
                    Ok(())
                },
            )
            .unwrap();
            cx.quit();
        });
        cx.quit();
        queue.restart();
        assert!(
            extract_reopen(&armed_declined.borrow()).is_empty(),
            "declined prompt link must not be carried"
        );
    }

    #[gpui::test]
    fn r2_reopened_dashboard_link_with_restore_opens_one_vault_window(
        cx: &mut gpui::TestAppContext,
    ) {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        quit_cancelled();
        cx.executor().allow_parking();
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let vault = fixture.path().join("VaultOne");
        std::fs::create_dir_all(&vault).unwrap();
        let vault = vault.canonicalize().unwrap();
        std::fs::write(vault.join("A.md"), "# A").unwrap();
        std::fs::create_dir_all(&state).unwrap();
        std::fs::write(
            state.join("open-windows.json"),
            serde_json::to_vec(&serde_json::json!({
                "version": 1, "roots": [&vault], "notes": ["A.md"], "single_file": [false]
            }))
            .unwrap(),
        )
        .unwrap();
        let dashboard_req = Request {
            nonce: String::new(),
            vault: None,
            path: None,
            note: None,
            index_dir: None,
            session_directory: Some(state.clone()),
            query: None,
            use_html: false,
            copy_source: false,
            jump: false,
            link: Some("okilum://dashboard".into()),
            single_file: false,
            new_draft: None,
            draft_activation_token: None,
            update_refused: None,
            update_rolled_back: false,
            update_rolled_back_stage: None,
            update_restored_manually: false,
        };
        let Instance::Primary(lock, rx) =
            connect_reopening(state.clone(), bare_intent(), None, vec![dashboard_req]).unwrap()
        else {
            panic!("primary");
        };
        let queue = Queue::new(lock, rx);
        cx.update(|cx| {
            reader_startup_fixture::test_init(cx);
            reader_startup_fixture::install_open(cx);
            reader_startup_fixture::install_open_windows(state.clone(), cx);
            reader_startup_fixture::set_test_session_directory(state.clone(), cx);
            reader_open_fixture::reader_startup::set_reopen_base(
                Opts {
                    session_directory: Some(state.clone()),
                    cache_base_override: Some(fixture.path().join("cache")),
                    ..Default::default()
                },
                cx,
            );
            queue.clone().serve(cx, dispatch_request);
            UpdateRestart::without_note(vault.clone()).restore(state.clone(), cx);
        });
        drain_timers(cx, 60);
        let vaults = cx.update(|cx| reader_startup_fixture::reader_snapshots(cx).len());
        cx.quit();
        queue.restart();
        assert_eq!(
            vaults, 1,
            "reopened okilum://dashboard must not restore the vault twice"
        );
    }

    #[gpui::test]
    fn r2_reopened_control_plane_topic_waits_for_restore(cx: &mut gpui::TestAppContext) {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        quit_cancelled();
        cx.executor().allow_parking();
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let vault = fixture.path().join("VaultTopic");
        std::fs::create_dir_all(&vault).unwrap();
        let vault = vault.canonicalize().unwrap();
        std::fs::write(vault.join("A.md"), "# A").unwrap();
        let topic_req = Request {
            nonce: String::new(),
            vault: None,
            path: None,
            note: None,
            index_dir: None,
            session_directory: Some(state.clone()),
            query: None,
            use_html: false,
            copy_source: false,
            jump: false,
            link: Some("okilum://control-plane?v=1&topic=alpha".into()),
            single_file: false,
            new_draft: None,
            draft_activation_token: None,
            update_refused: None,
            update_rolled_back: false,
            update_rolled_back_stage: None,
            update_restored_manually: false,
        };
        let Instance::Primary(lock, rx) =
            connect_reopening(state.clone(), bare_intent(), None, vec![topic_req]).unwrap()
        else {
            panic!("primary");
        };
        let queue = Queue::new(lock, rx);
        cx.update(|cx| {
            reader_startup_fixture::test_init(cx);
            reader_startup_fixture::install_open(cx);
            reader_startup_fixture::install_open_windows(state.clone(), cx);
            reader_startup_fixture::set_test_session_directory(state.clone(), cx);
            queue.clone().serve(cx, dispatch_request);
            UpdateRestart::without_note(vault.clone()).restore(state.clone(), cx);
        });
        drain_timers(cx, 60);
        let titles = cx.update(reader_startup_fixture::window_titles);
        let vaults = cx.update(|cx| reader_startup_fixture::reader_snapshots(cx).len());
        cx.quit();
        queue.restart();
        assert_eq!(vaults, 1, "restored vault window must be open");
        assert!(
            !titles
                .iter()
                .any(|t| t.contains("Could not open") || t.contains("Error")),
            "topic link must wait for restore instead of showing an error window: {titles:?}"
        );
    }

    #[gpui::test]
    fn r2_link_into_open_vault_while_note_is_loading_is_carried(cx: &mut gpui::TestAppContext) {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        quit_cancelled();
        cx.executor().allow_parking();
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let vault = fixture.path().join("OpenVault");
        std::fs::create_dir_all(&vault).unwrap();
        let vault = vault.canonicalize().unwrap();
        std::fs::write(vault.join("A.md"), "# A").unwrap();
        std::fs::write(vault.join("B.md"), "# B").unwrap();
        let Instance::Primary(lock, rx) =
            connect_reserved(state.clone(), bare_intent(), None).unwrap()
        else {
            panic!("primary");
        };
        let queue = Queue::new(lock, rx);
        let armed_mid = Rc::new(RefCell::new(Vec::<OsString>::new()));
        let armed_mid_copy = armed_mid.clone();
        let known = vec![vault.clone()];
        cx.update(|cx| {
            reader_startup_fixture::test_init(cx);
            reader_startup_fixture::install_open(cx);
            reader_startup_fixture::install_ui_state(&state, cx);
            reader_startup_fixture::set_test_session_directory(state.clone(), cx);
            let _ = reader_open_fixture::open_window(
                Opts {
                    vault: Some(vault.clone()),
                    note: Some("A.md".into()),
                    session_directory: Some(state.clone()),
                    cache_base_override: Some(fixture.path().join("cache")),
                    ..Default::default()
                },
                cx,
            );
        });
        drain_timers(cx, 30);
        cx.update(|cx| {
            queue.clone().serve(cx, move |request, cx| {
                if let Some(link) = &request.link {
                    reader_open_fixture::open_deep_link_among(link, &known, cx);
                }
                let _: anyhow::Result<()> = run_update_restart(
                    cx,
                    |_| Ok(Vec::new()),
                    |args| {
                        *armed_mid_copy.borrow_mut() = args.to_vec();
                        anyhow::bail!("abort so note can finish loading")
                    },
                );
            });
        });
        let link = "okilum://v/OpenVault/B.md";
        let mut req = bare_intent();
        req.link = Some(link.into());
        assert!(matches!(
            connect_reserved(state.clone(), req, None).unwrap(),
            Instance::Forwarded
        ));
        drain_timers(cx, 30);
        let reopened = extract_reopen(&armed_mid.borrow());
        assert_eq!(
            reopened.len(),
            1,
            "link into open vault while note is still loading must be carried in --reopen"
        );
        assert_eq!(reopened[0].link.as_deref(), Some(link));

        // Once B.md has finished loading, update restart must not carry it again.
        let snaps = cx.update(|cx| reader_startup_fixture::reader_snapshots(cx));
        assert_eq!(snaps.len(), 1);
        assert_eq!(
            snaps[0].current_rel, "B.md",
            "control: B.md finished loading"
        );
        let armed_after = Rc::new(RefCell::new(Vec::<OsString>::new()));
        let armed_after_copy = armed_after.clone();
        cx.update(|cx| {
            run_update_restart(
                cx,
                |_| Ok(Vec::new()),
                |args| {
                    *armed_after_copy.borrow_mut() = args.to_vec();
                    Ok(())
                },
            )
            .unwrap();
            cx.quit();
        });
        cx.quit();
        queue.restart();
        assert!(
            extract_reopen(&armed_after.borrow()).is_empty(),
            "settled note link must not be carried twice"
        );
    }

    fn captured_has(
        windows: &[okilum_shell::reader_loading_fixture::reader_update_restart::Window],
        root: &std::path::Path,
        note: Option<&str>,
    ) -> bool {
        use okilum_shell::reader_loading_fixture::reader_update_restart::Window;
        windows.iter().any(|w| match w {
            Window::Vault { root: r, note: n } | Window::Quick { root: r, note: n } => {
                r == root && (note.is_none() || n.as_deref() == note)
            }
            Window::File { path } => path == root,
        })
    }

    fn reopen_has(reopen: &[Request], root: &std::path::Path, note: Option<&str>) -> bool {
        reopen.iter().any(|r| {
            r.vault.as_deref() == Some(root) && (note.is_none() || r.note.as_deref() == note)
                || r.path
                    .as_deref()
                    .is_some_and(|p| note.map_or(p == root, |n| p == root.join(n)))
                || r.link.as_deref().is_some_and(|l| {
                    let name = root.file_name().and_then(|n| n.to_str()).unwrap_or("");
                    l.contains(name) && note.is_none_or(|n| l.contains(n))
                })
        })
    }

    fn probe_restart(
        cx: &mut gpui::App,
    ) -> (
        Vec<okilum_shell::reader_loading_fixture::reader_update_restart::Window>,
        Vec<Request>,
    ) {
        let captured = okilum_shell::reader_loading_fixture::reader_update_restart::capture(cx);
        let armed = Rc::new(RefCell::new(Vec::<OsString>::new()));
        let armed_copy = armed.clone();
        let _: anyhow::Result<()> = run_update_restart(
            cx,
            |_| Ok(Vec::new()),
            |args| {
                *armed_copy.borrow_mut() = args.to_vec();
                anyhow::bail!("probe only")
            },
        );
        let reopen = extract_reopen(&armed.borrow());
        (captured, reopen)
    }

    /// Advance a seeded `TestDispatcher` one task at a time and check at EVERY
    /// step that `capture` + `--reopen` preserve the target:
    /// - at least once from "OK" until `is_shown` becomes true,
    /// - exactly once once `is_shown` is true (and never in `--reopen` then).
    ///
    /// Returns `(steps_run, saw_both_overlap)`.
    fn step_until_shown_with(
        dispatcher: &gpui::TestDispatcher,
        cx: &mut gpui::TestAppContext,
        root: &std::path::Path,
        note: Option<&str>,
        label: &str,
        mut is_shown: impl FnMut(&mut gpui::App) -> bool,
        mut on_step: impl FnMut(
            usize,
            &[okilum_shell::reader_loading_fixture::reader_update_restart::Window],
            &[Request],
            &mut gpui::App,
        ),
    ) -> (usize, bool) {
        let mut saw_overlap = false;
        let mut steps = 0usize;
        let mut idle_ticks = 0usize;
        for _ in 0..2_000 {
            let (captured, reopen, shown) = cx.update(|cx| {
                let (captured, reopen) = probe_restart(cx);
                let shown = is_shown(cx);
                on_step(steps, &captured, &reopen, cx);
                (captured, reopen, shown)
            });
            let cap_count = captured
                .iter()
                .filter(|w| captured_has(std::slice::from_ref(*w), root, note))
                .count();
            let reopen_count = reopen
                .iter()
                .filter(|r| reopen_has(std::slice::from_ref(*r), root, note))
                .count();
            let total = cap_count + reopen_count;
            if shown {
                assert_eq!(
                    (cap_count, reopen_count),
                    (1, 0),
                    "{label}: once shown (step {steps}), target must be captured once and not in --reopen (captured={captured:?})"
                );
                return (steps, saw_overlap);
            }
            assert!(
                total >= 1,
                "{label}: target lost at step {steps} (captured={captured:?}, reopen_len={})",
                reopen.len()
            );
            if cap_count >= 1 && reopen_count >= 1 {
                saw_overlap = true;
            }
            if dispatcher.tick(false) {
                steps += 1;
                idle_ticks = 0;
            } else {
                idle_ticks += 1;
                if idle_ticks > 40 {
                    panic!(
                        "{label}: never reached shown state after {steps} steps (captured={captured:?})"
                    );
                }
                cx.executor().advance_clock(Duration::from_millis(50));
            }
        }
        panic!("{label}: exceeded 2000 steps without reaching shown state");
    }

    fn step_until_shown(
        dispatcher: &gpui::TestDispatcher,
        cx: &mut gpui::TestAppContext,
        root: &std::path::Path,
        note: Option<&str>,
        label: &str,
        is_shown: impl FnMut(&mut gpui::App) -> bool,
    ) -> (usize, bool) {
        step_until_shown_with(dispatcher, cx, root, note, label, is_shown, |_, _, _, _| {})
    }

    fn seeded_cx(seed: u64) -> (gpui::TestDispatcher, gpui::TestAppContext) {
        let dispatcher = gpui::TestDispatcher::new(seed);
        let cx = gpui::TestAppContext::build(dispatcher.clone(), None);
        cx.executor().allow_parking();
        (dispatcher, cx)
    }

    #[test]
    fn r4_step_helper_covers_new_vault_and_single_file_and_open_vault_and_non_md() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        for seed in [1u64, 7, 42] {
            // 1. New vault window (replaces weak r3_a).
            {
                quit_cancelled();
                let (dispatcher, mut cx) = seeded_cx(seed);
                let fixture = tempfile::tempdir().unwrap();
                let state = fixture.path().join("state");
                let vault = fixture.path().join("NewVault");
                std::fs::create_dir_all(&vault).unwrap();
                let vault = vault.canonicalize().unwrap();
                std::fs::write(vault.join("A.md"), "# A").unwrap();
                std::fs::write(vault.join("B.md"), "# B").unwrap();
                let Instance::Primary(lock, rx) =
                    connect_reserved(state.clone(), bare_intent(), None).unwrap()
                else {
                    panic!("primary");
                };
                let queue = Queue::new(lock, rx);
                cx.update(|cx| {
                    reader_startup_fixture::test_init(cx);
                    reader_startup_fixture::install_open(cx);
                    reader_startup_fixture::install_ui_state(&state, cx);
                    reader_startup_fixture::set_test_session_directory(state.clone(), cx);
                    queue.clone().serve(cx, dispatch_request);
                });
                let mut req = bare_intent();
                req.vault = Some(vault.clone());
                req.note = Some("B.md".into());
                assert!(matches!(
                    connect_reserved(state.clone(), req, None).unwrap(),
                    Instance::Forwarded
                ));
                let (_steps, saw_overlap) = step_until_shown(
                    &dispatcher,
                    &mut cx,
                    &vault,
                    Some("B.md"),
                    &format!("new_vault(seed={seed})"),
                    |cx| {
                        let snaps = reader_startup_fixture::reader_snapshots(cx);
                        snaps.len() == 1 && snaps[0].current_rel == "B.md"
                    },
                );
                let _ = saw_overlap;
                cx.quit();
                queue.restart();
            }

            // 2. Note in an open vault + non-Markdown file in an open vault.
            {
                quit_cancelled();
                let (dispatcher, mut cx) = seeded_cx(seed);
                let fixture = tempfile::tempdir().unwrap();
                let state = fixture.path().join("state");
                let vault = fixture.path().join("OpenVault");
                std::fs::create_dir_all(&vault).unwrap();
                let vault = vault.canonicalize().unwrap();
                std::fs::write(vault.join("A.md"), "# A").unwrap();
                std::fs::write(vault.join("B.md"), "# B").unwrap();
                std::fs::write(vault.join("plain.txt"), "hello").unwrap();
                let Instance::Primary(lock, rx) =
                    connect_reserved(state.clone(), bare_intent(), None).unwrap()
                else {
                    panic!("primary");
                };
                let queue = Queue::new(lock, rx);
                cx.update(|cx| {
                    reader_startup_fixture::test_init(cx);
                    reader_startup_fixture::install_open(cx);
                    reader_startup_fixture::install_ui_state(&state, cx);
                    reader_startup_fixture::set_test_session_directory(state.clone(), cx);
                    let _ = reader_open_fixture::open_window(
                        Opts {
                            vault: Some(vault.clone()),
                            note: Some("A.md".into()),
                            session_directory: Some(state.clone()),
                            cache_base_override: Some(fixture.path().join("cache")),
                            ..Default::default()
                        },
                        cx,
                    );
                });
                drain_timers(&mut cx, 30);
                cx.update(|cx| queue.clone().serve(cx, dispatch_request));
                let mut req = bare_intent();
                req.vault = Some(vault.clone());
                req.note = Some("B.md".into());
                assert!(matches!(
                    connect_reserved(state.clone(), req, None).unwrap(),
                    Instance::Forwarded
                ));
                step_until_shown(
                    &dispatcher,
                    &mut cx,
                    &vault,
                    Some("B.md"),
                    &format!("open_vault_md(seed={seed})"),
                    |cx| {
                        let snaps = reader_startup_fixture::reader_snapshots(cx);
                        snaps.len() == 1 && snaps[0].current_rel == "B.md"
                    },
                );
                let mut txt = bare_intent();
                txt.vault = Some(vault.clone());
                txt.note = Some("plain.txt".into());
                assert!(matches!(
                    connect_reserved(state.clone(), txt, None).unwrap(),
                    Instance::Forwarded
                ));
                step_until_shown(
                    &dispatcher,
                    &mut cx,
                    &vault,
                    Some("plain.txt"),
                    &format!("open_vault_non_md(seed={seed})"),
                    |cx| {
                        reader_open_fixture::reader_of(&vault, cx)
                            .and_then(|r| r.upgrade())
                            .is_some_and(|r| r.read(cx).selected_file() == "plain.txt")
                    },
                );
                cx.quit();
                queue.restart();
            }
        }
    }

    #[test]
    fn r5_single_file_window_preserved_until_registered() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        for seed in [1u64, 7, 42] {
            quit_cancelled();
            let (dispatcher, mut cx) = seeded_cx(seed);
            let fixture = tempfile::tempdir().unwrap();
            let state = fixture.path().join("state");
            let folder = fixture.path().join("SingleDir");
            std::fs::create_dir_all(&folder).unwrap();
            let folder = folder.canonicalize().unwrap();
            let file = folder.join("solo.md");
            std::fs::write(&file, "# Solo").unwrap();
            let Instance::Primary(lock, rx) =
                connect_reserved(state.clone(), bare_intent(), None).unwrap()
            else {
                panic!("primary");
            };
            let queue = Queue::new(lock, rx);
            cx.update(|cx| {
                reader_open_fixture::test_init(cx);
                reader_startup_fixture::install_open(cx);
                reader_startup_fixture::install_ui_state(&state, cx);
                reader_startup_fixture::set_test_session_directory(state.clone(), cx);
                queue.clone().serve(cx, dispatch_request);
            });
            let mut req = bare_intent();
            req.open_path = Some(file.clone());
            req.single_file = true;
            assert!(matches!(
                connect_reserved(state.clone(), req, None).unwrap(),
                Instance::Forwarded
            ));
            let mut saw_unregistered_reopen = 0usize;
            step_until_shown_with(
                &dispatcher,
                &mut cx,
                &folder,
                Some("solo.md"),
                &format!("single_file(seed={seed})"),
                |cx| {
                    let snaps = reader_startup_fixture::reader_snapshots(cx);
                    snaps.len() == 1 && snaps[0].current_rel == "solo.md"
                },
                |_, _, reopen, cx| {
                    if cx.windows().len() == 1
                        && reader_startup_fixture::reader_snapshots(cx).is_empty()
                        && reopen_has(reopen, &folder, Some("solo.md"))
                    {
                        saw_unregistered_reopen += 1;
                    }
                },
            );
            assert!(
                saw_unregistered_reopen >= 1,
                "single_file(seed={seed}): must observe at least one step with window open, unregistered Reader, and request in --reopen"
            );
            cx.quit();
            queue.restart();
        }
    }

    #[test]
    fn r4_repair1_restart_during_vault_scan_restores_shown_document() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        for seed in [1u64, 5, 19] {
            for target in ["plain.txt", "second.md"] {
                quit_cancelled();
                let (dispatcher, cx) = seeded_cx(seed);
                let fixture = tempfile::tempdir().unwrap();
                let state = fixture.path().join("state");
                let vault = fixture.path().join("ScanVault");
                std::fs::create_dir_all(&vault).unwrap();
                let vault = vault.canonicalize().unwrap();
                std::fs::write(vault.join("first.md"), "# First").unwrap();
                std::fs::write(vault.join("second.md"), "# Second").unwrap();
                std::fs::write(vault.join("plain.txt"), "plain text").unwrap();
                let (release_scan, hold_scan) = async_channel::bounded::<()>(1);
                let mut release_scan = Some(release_scan);
                cx.update(|cx| {
                    reader_open_fixture::test_init(cx);
                    reader_startup_fixture::install_open(cx);
                    reader_startup_fixture::install_ui_state(&state, cx);
                    reader_startup_fixture::set_test_session_directory(state.clone(), cx);
                    let _ = reader_open_fixture::open_window(
                        Opts {
                            vault: Some(vault.clone()),
                            note: Some("first.md".into()),
                            session_directory: Some(state.clone()),
                            cache_base_override: Some(fixture.path().join("cache")),
                            preparation_hold: Some(hold_scan),
                            ..Default::default()
                        },
                        cx,
                    );
                });
                let mut switched = false;
                let mut active_checks = 0usize;
                for _ in 0..1_000 {
                    let snaps = cx.update(|cx| reader_startup_fixture::reader_snapshots(cx));
                    if !switched
                        && snaps.len() == 1
                        && snaps[0].document_ready
                        && snaps[0].current_rel == "first.md"
                    {
                        cx.update(|cx| {
                            let window = cx.windows()[0];
                            reader_startup_fixture::navigate(window, target, cx);
                        });
                        switched = true;
                    }
                    if switched {
                        let (selected, scan_active) = cx.update(|cx| {
                            let sel = reader_open_fixture::reader_of(&vault, cx)
                                .and_then(|r| r.upgrade())
                                .map(|r| r.read(cx).selected_file().to_owned());
                            let snaps = reader_startup_fixture::reader_snapshots(cx);
                            let active = snaps.len() == 1 && snaps[0].load_phase.is_none();
                            (sel, active)
                        });
                        if selected.as_deref() == Some(target) && scan_active {
                            active_checks += 1;
                            let captured = cx.update(|cx| {
                                okilum_shell::reader_loading_fixture::reader_update_restart::capture(cx)
                            });
                            assert!(
                                captured_has(&captured, &vault, Some(target)),
                                "Repair 1 (seed={seed}, target={target}): restart during active scan captured wrong doc: {captured:?}"
                            );
                            if active_checks >= 2 {
                                if let Some(tx) = release_scan.take() {
                                    let _ = tx.try_send(());
                                }
                            }
                        }
                    }
                    if !dispatcher.tick(false) {
                        cx.executor().advance_clock(Duration::from_millis(50));
                        if switched
                            && release_scan.is_none()
                            && cx.update(|cx| {
                                let snaps = reader_startup_fixture::reader_snapshots(cx);
                                snaps.len() == 1 && snaps[0].load_phase.is_some()
                            })
                        {
                            break;
                        }
                    }
                }
                assert!(switched, "control: switched to {target}");
                assert!(
                    active_checks > 0,
                    "Repair 1 (seed={seed}, {target}): scan must still be active while {target} is shown"
                );
                cx.quit();
            }
        }
    }

    #[test]
    fn r4_repair3_unsaved_text_request_preserved_during_save_and_cleared_on_refusal() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        for refuse_exit in [false, true] {
            for seed in [1u64, 11] {
                quit_cancelled();
                let (dispatcher, mut cx) = seeded_cx(seed);
                let fixture = tempfile::tempdir().unwrap();
                let state = fixture.path().join("state");
                let vault = fixture.path().join("UnsavedVault");
                std::fs::create_dir_all(&vault).unwrap();
                let vault = vault.canonicalize().unwrap();
                std::fs::write(vault.join("first.md"), "# First\n").unwrap();
                std::fs::write(vault.join("asked.md"), "# Asked\n").unwrap();
                let Instance::Primary(lock, rx) =
                    connect_reserved(state.clone(), bare_intent(), None).unwrap()
                else {
                    panic!("primary");
                };
                let queue = Queue::new(lock, rx);
                cx.update(|cx| {
                    okilum_shell::reader_editor_fixture::test_init(cx);
                    reader_startup_fixture::install_open(cx);
                    reader_startup_fixture::install_ui_state(&state, cx);
                    reader_startup_fixture::set_test_session_directory(state.clone(), cx);
                });
                let (editor, visual) = okilum_shell::reader_editor_fixture::EditorReader::open(
                    okilum_shell::reader_editor_fixture::Opts {
                        vault: Some(vault.clone()),
                        note: Some("first.md".into()),
                        session_directory: Some(state.clone()),
                        ..Default::default()
                    },
                    &mut cx,
                );
                visual.run_until_parked();
                editor.update_in(visual, |r, window| r.toggle_source(window));
                visual.run_until_parked();
                editor.compose(visual, false, "unsaved ");
                visual.update(|_, cx| queue.clone().serve(cx, dispatch_request));
                if refuse_exit {
                    // External modification creates a canonical conflict so
                    // save_before_pane_exit refuses to leave first.md.
                    std::fs::write(vault.join("first.md"), "# External change\n").unwrap();
                }
                let mut req = bare_intent();
                req.vault = Some(vault.clone());
                req.note = Some("asked.md".into());
                assert!(matches!(
                    connect_reserved(state.clone(), req, None).unwrap(),
                    Instance::Forwarded
                ));
                if refuse_exit {
                    let mut saw_target_live = false;
                    for _ in 0..400 {
                        let (captured, reopen) = visual.update(|_, cx| probe_restart(cx));
                        if captured_has(&captured, &vault, Some("asked.md"))
                            || reopen_has(&reopen, &vault, Some("asked.md"))
                        {
                            saw_target_live = true;
                        }
                        if !dispatcher.tick(false) {
                            visual.executor().advance_clock(Duration::from_millis(50));
                        }
                    }
                    assert!(
                        saw_target_live,
                        "Repair 3 (refuse_exit, seed={seed}): request for asked.md must arrive and become live before refusal"
                    );
                    let (captured, reopen) = visual.update(|_, cx| probe_restart(cx));
                    assert!(
                        reopen.is_empty(),
                        "Repair 3 (refuse_exit, seed={seed}): refused exit left stale --reopen"
                    );
                    assert!(
                        captured_has(&captured, &vault, Some("first.md"))
                            && !captured_has(&captured, &vault, Some("asked.md")),
                        "Repair 3 (refuse_exit, seed={seed}): refused exit must keep first.md, got {captured:?}"
                    );
                    let still_editing_text = editor.read_with(visual, |r| {
                        r.is_editing() && r.input().read(r.cx()).value().contains("unsaved ")
                    });
                    assert!(
                        still_editing_text,
                        "Repair 3 (refuse_exit, seed={seed}): unsaved text must remain in the editor after refused exit"
                    );
                } else {
                    step_until_shown(
                        &dispatcher,
                        &mut cx,
                        &vault,
                        Some("asked.md"),
                        &format!("unsaved_save(seed={seed})"),
                        |cx| {
                            let snaps = reader_startup_fixture::reader_snapshots(cx);
                            snaps.len() == 1 && snaps[0].current_rel == "asked.md"
                        },
                    );
                }
                cx.quit();
                queue.restart();
            }
        }
    }

    fn draw_visual(visual: &mut gpui::VisualTestContext) {
        visual.update(|window, cx| window.draw(cx).clear(cx));
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
    }

    fn click_selector(visual: &mut gpui::VisualTestContext, selector: &'static str) {
        draw_visual(visual);
        let bounds = visual
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} must be on screen"));
        visual.simulate_click(bounds.center(), gpui::Modifiers::default());
        visual.run_until_parked();
    }

    #[test]
    fn r5_deleted_note_question_preserves_target_until_answered_or_cancelled() {
        use gpui_component::WindowExt as _;
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        for (target, is_preview) in [("asked.md", false), ("plain.txt", true)] {
            quit_cancelled();
            let (dispatcher, mut cx) = seeded_cx(1);
            let fixture = tempfile::tempdir().unwrap();
            let state = fixture.path().join("state");
            let vault = fixture.path().join("DeletedVault");
            std::fs::create_dir_all(&vault).unwrap();
            let vault = vault.canonicalize().unwrap();
            std::fs::write(vault.join("first.md"), "# First\nonly copy\n").unwrap();
            std::fs::write(vault.join("asked.md"), "# Asked\n").unwrap();
            std::fs::write(vault.join("other.md"), "# Other\n").unwrap();
            std::fs::write(vault.join("plain.txt"), "plain text\n").unwrap();
            let Instance::Primary(lock, rx) =
                connect_reserved(state.clone(), bare_intent(), None).unwrap()
            else {
                panic!("primary");
            };
            let queue = Queue::new(lock, rx);
            cx.update(|cx| {
                okilum_shell::reader_editor_fixture::test_init(cx);
                reader_startup_fixture::install_open(cx);
                reader_startup_fixture::install_ui_state(&state, cx);
                reader_startup_fixture::set_test_session_directory(state.clone(), cx);
            });
            let (_editor, visual) = okilum_shell::reader_editor_fixture::EditorReader::open(
                okilum_shell::reader_editor_fixture::Opts {
                    vault: Some(vault.clone()),
                    note: Some("first.md".into()),
                    session_directory: Some(state.clone()),
                    ..Default::default()
                },
                &mut cx,
            );
            visual.run_until_parked();
            visual.update(|_, cx| queue.clone().serve(cx, dispatch_request));
            // Delete first.md on disk so leaving it triggers the deleted-note question.
            std::fs::remove_file(vault.join("first.md")).unwrap();

            // 1. Send target -> question opens; target kept in every step while open.
            let mut req = bare_intent();
            req.vault = Some(vault.clone());
            req.note = Some(target.into());
            assert!(matches!(
                connect_reserved(state.clone(), req, None).unwrap(),
                Instance::Forwarded
            ));
            let mut dialog_open = false;
            for step in 0..400 {
                let (captured, reopen, has_dialog) = visual.update(|window, cx| {
                    let (captured, reopen) = probe_restart(cx);
                    (captured, reopen, window.has_active_dialog(cx))
                });
                assert!(
                    captured_has(&captured, &vault, Some(target))
                        || reopen_has(&reopen, &vault, Some(target)),
                    "deleted-note({target}) step {step}: target lost before/during question (captured={captured:?}, reopen_len={})",
                    reopen.len()
                );
                if has_dialog {
                    assert!(
                        captured_has(&captured, &vault, Some(target)) && reopen.is_empty(),
                        "deleted-note({target}): while question is open, target must be in capture and not --reopen (captured={captured:?})"
                    );
                    dialog_open = true;
                    break;
                }
                if !dispatcher.tick(false) {
                    visual.executor().advance_clock(Duration::from_millis(50));
                }
            }
            assert!(dialog_open, "deleted-note({target}): question must open");

            // 2. A second request while the question is open must NOT overwrite the first target.
            let mut second = bare_intent();
            second.vault = Some(vault.clone());
            second.note = Some("other.md".into());
            assert!(matches!(
                connect_reserved(state.clone(), second, None).unwrap(),
                Instance::Forwarded
            ));
            for _ in 0..40 {
                if !dispatcher.tick(false) {
                    visual.executor().advance_clock(Duration::from_millis(20));
                }
            }
            let (captured, reopen) = visual.update(|_, cx| probe_restart(cx));
            assert!(
                captured_has(&captured, &vault, Some(target))
                    && !captured_has(&captured, &vault, Some("other.md"))
                    && reopen.is_empty(),
                "deleted-note({target}): second request while question open must not replace first target (captured={captured:?})"
            );

            // 3. Cancel clears target; restart restores first.md.
            click_selector(visual, "deleted-note-cancel");
            assert!(!visual.update(|window, cx| window.has_active_dialog(cx)));
            let (captured, reopen) = visual.update(|_, cx| probe_restart(cx));
            assert!(
                reopen.is_empty()
                    && captured_has(&captured, &vault, Some("first.md"))
                    && !captured_has(&captured, &vault, Some(target)),
                "deleted-note({target}): Cancel must drop target and restore first.md (captured={captured:?})"
            );

            // 4. Ask again and consent ("Don't Save") -> target opens once and is not in --reopen.
            let mut req2 = bare_intent();
            req2.vault = Some(vault.clone());
            req2.note = Some(target.into());
            assert!(matches!(
                connect_reserved(state.clone(), req2, None).unwrap(),
                Instance::Forwarded
            ));
            for _ in 0..400 {
                if visual.update(|window, cx| window.has_active_dialog(cx)) {
                    break;
                }
                if !dispatcher.tick(false) {
                    visual.executor().advance_clock(Duration::from_millis(50));
                }
            }
            assert!(visual.update(|window, cx| window.has_active_dialog(cx)));
            click_selector(visual, "deleted-note-dont-save");
            step_until_shown(
                &dispatcher,
                &mut cx,
                &vault,
                Some(target),
                &format!("deleted_note_consent({target})"),
                |cx| {
                    if is_preview {
                        reader_open_fixture::reader_of(&vault, cx)
                            .and_then(|r| r.upgrade())
                            .is_some_and(|r| r.read(cx).selected_file() == target)
                    } else {
                        let snaps = reader_startup_fixture::reader_snapshots(cx);
                        snaps.len() == 1 && snaps[0].current_rel == target
                    }
                },
            );
            cx.quit();
            queue.restart();
        }
    }

    #[test]
    fn r5_cancelled_single_file_load_releases_flight_hold() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        quit_cancelled();
        let (dispatcher, cx) = seeded_cx(1);
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let folder = fixture.path().join("CancelSingleDir");
        std::fs::create_dir_all(&folder).unwrap();
        let folder = folder.canonicalize().unwrap();
        let file = folder.join("solo.md");
        std::fs::write(&file, "# Solo").unwrap();
        let Instance::Primary(lock, rx) =
            connect_reserved(state.clone(), bare_intent(), None).unwrap()
        else {
            panic!("primary");
        };
        let queue = Queue::new(lock, rx);
        let (_release_hold, hold) = async_channel::bounded::<()>(1);
        cx.update(|cx| {
            reader_open_fixture::test_init(cx);
            reader_startup_fixture::install_open(cx);
            reader_startup_fixture::install_ui_state(&state, cx);
            reader_startup_fixture::set_test_session_directory(state.clone(), cx);
            queue.clone().serve(cx, move |request, cx| {
                let opts = Opts {
                    vault: request.vault,
                    open_path: request.path,
                    note: request.note,
                    session_directory: request.session_directory,
                    single_file: request.single_file,
                    validation_hold: Some(hold.clone()),
                    ..Default::default()
                };
                let _ = reader_open_fixture::open_window(opts, cx);
            });
        });
        let mut req = bare_intent();
        req.open_path = Some(file.clone());
        req.single_file = true;
        assert!(matches!(
            connect_reserved(state.clone(), req, None).unwrap(),
            Instance::Forwarded
        ));
        let mut window_handle = None;
        for _ in 0..400 {
            let found = cx.update(|cx| {
                let (_, reopen) = probe_restart(cx);
                if cx.windows().len() == 1
                    && reader_startup_fixture::reader_snapshots(cx).is_empty()
                    && reopen_has(&reopen, &folder, Some("solo.md"))
                {
                    Some(cx.windows()[0])
                } else {
                    None
                }
            });
            if found.is_some() {
                window_handle = found;
                break;
            }
            if !dispatcher.tick(false) {
                cx.executor().advance_clock(Duration::from_millis(50));
            }
        }
        let window_handle = window_handle.expect(
            "control: must reach unregistered single-file window with active --reopen hold",
        );
        let mut visual = gpui::VisualTestContext::from_window(window_handle, &cx);
        // Draw without `run_until_parked` so the background load stays active
        // while we click the Cancel button.
        visual.update(|window, cx| window.draw(cx).clear(cx));
        let bounds = visual
            .debug_bounds("cancel-reader-loading")
            .expect("cancel-reader-loading must be on screen while loading");
        visual.simulate_click(bounds.center(), gpui::Modifiers::default());
        for _ in 0..40 {
            if !dispatcher.tick(false) {
                visual.executor().advance_clock(Duration::from_millis(20));
            }
        }
        let (win_count, snaps_len, reopen) = visual.update(|_, cx| {
            let (_, reopen) = probe_restart(cx);
            (
                cx.windows().len(),
                reader_startup_fixture::reader_snapshots(cx).len(),
                reopen,
            )
        });
        assert_eq!(win_count, 1, "cancelled window stays open");
        assert_eq!(
            snaps_len, 0,
            "control: cancelled single-file load must not have registered"
        );
        assert!(
            reopen.is_empty(),
            "cancelled single-file load must release its flight hold (reopen_len={})",
            reopen.len()
        );
        cx.quit();
        queue.restart();
    }

    #[test]
    fn r5_replace_vault_prompts_and_queued_note_through_step_helper() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        for seed in [1u64, 7] {
            // 1. replace_vault through step_until_shown.
            {
                quit_cancelled();
                let (dispatcher, mut cx) = seeded_cx(seed);
                let fixture = tempfile::tempdir().unwrap();
                let state = fixture.path().join("state");
                let v1 = fixture.path().join("RV1");
                let v2 = fixture.path().join("RV2");
                std::fs::create_dir_all(&v1).unwrap();
                std::fs::create_dir_all(&v2).unwrap();
                let (v1, v2) = (v1.canonicalize().unwrap(), v2.canonicalize().unwrap());
                std::fs::write(v1.join("A.md"), "# A").unwrap();
                std::fs::write(v2.join("B.md"), "# B").unwrap();
                let Instance::Primary(lock, rx) =
                    connect_reserved(state.clone(), bare_intent(), None).unwrap()
                else {
                    panic!("primary");
                };
                let queue = Queue::new(lock, rx);
                cx.update(|cx| {
                    reader_startup_fixture::test_init(cx);
                    reader_startup_fixture::install_open(cx);
                    reader_startup_fixture::install_ui_state(&state, cx);
                    reader_open_fixture::reader_ui_state::set_vault_open("current", cx);
                    reader_startup_fixture::set_test_session_directory(state.clone(), cx);
                    let _ = reader_open_fixture::open_window(
                        Opts {
                            vault: Some(v1.clone()),
                            note: Some("A.md".into()),
                            session_directory: Some(state.clone()),
                            cache_base_override: Some(fixture.path().join("cache")),
                            ..Default::default()
                        },
                        cx,
                    );
                });
                drain_timers(&mut cx, 30);
                cx.update(|cx| {
                    let v1_reader = reader_open_fixture::reader_of(&v1, cx).unwrap();
                    reader_open_fixture::focused(v1_reader, cx);
                    queue.clone().serve(cx, dispatch_request);
                });
                let mut req = bare_intent();
                req.vault = Some(v2.clone());
                req.note = Some("B.md".into());
                assert!(matches!(
                    connect_reserved(state.clone(), req, None).unwrap(),
                    Instance::Forwarded
                ));
                let mut saw_in_reopen = 0usize;
                let mut saw_unpublished_load = 0usize;
                step_until_shown_with(
                    &dispatcher,
                    &mut cx,
                    &v2,
                    Some("B.md"),
                    &format!("replace_vault(seed={seed})"),
                    |cx| {
                        let snaps = reader_startup_fixture::reader_snapshots(cx);
                        snaps.len() == 1
                            && snaps[0].vault_root == v2
                            && snaps[0].current_rel == "B.md"
                    },
                    |_, captured, reopen, cx| {
                        if reopen_has(reopen, &v2, Some("B.md")) {
                            saw_in_reopen += 1;
                        }
                        let snaps = reader_startup_fixture::reader_snapshots(cx);
                        if snaps.len() == 1
                            && snaps[0].vault_root == v1
                            && captured_has(captured, &v2, Some("B.md"))
                            && !reopen_has(reopen, &v2, Some("B.md"))
                        {
                            saw_unpublished_load += 1;
                        }
                    },
                );
                assert!(
                    saw_in_reopen >= 1 && saw_unpublished_load >= 1,
                    "replace_vault(seed={seed}): must observe both --reopen ({saw_in_reopen}) and unpublished load ({saw_unpublished_load})"
                );
                cx.quit();
                queue.restart();
            }

            // 2. "Open another vault" prompt: hold until answer, gone on Cancel, once on Open.
            for accept in [false, true] {
                quit_cancelled();
                let (dispatcher, mut cx) = seeded_cx(seed);
                let fixture = tempfile::tempdir().unwrap();
                let state = fixture.path().join("state");
                let v1 = fixture.path().join("AskV1");
                let v2 = fixture.path().join("AskV2");
                std::fs::create_dir_all(&v1).unwrap();
                std::fs::create_dir_all(&v2).unwrap();
                let (v1, v2) = (v1.canonicalize().unwrap(), v2.canonicalize().unwrap());
                std::fs::write(v1.join("A.md"), "# A").unwrap();
                std::fs::write(v2.join("B.md"), "# B").unwrap();
                let Instance::Primary(lock, rx) =
                    connect_reserved(state.clone(), bare_intent(), None).unwrap()
                else {
                    panic!("primary");
                };
                let queue = Queue::new(lock, rx);
                cx.update(|cx| {
                    reader_startup_fixture::test_init(cx);
                    reader_startup_fixture::install_open(cx);
                    reader_startup_fixture::install_ui_state(&state, cx);
                    reader_startup_fixture::set_test_session_directory(state.clone(), cx);
                    let _ = reader_open_fixture::open_window(
                        Opts {
                            vault: Some(v1.clone()),
                            note: Some("A.md".into()),
                            session_directory: Some(state.clone()),
                            cache_base_override: Some(fixture.path().join("cache")),
                            ..Default::default()
                        },
                        cx,
                    );
                });
                drain_timers(&mut cx, 30);
                cx.update(|cx| {
                    let v1_reader = reader_open_fixture::reader_of(&v1, cx).unwrap();
                    reader_open_fixture::focused(v1_reader, cx);
                    queue.clone().serve(cx, dispatch_request);
                });
                let mut req = bare_intent();
                req.vault = Some(v2.clone());
                req.note = Some("B.md".into());
                assert!(matches!(
                    connect_reserved(state.clone(), req, None).unwrap(),
                    Instance::Forwarded
                ));
                let mut prompt_win = None;
                for step in 0..400 {
                    let (captured, reopen, win) = cx.update(|cx| {
                        let (captured, reopen) = probe_restart(cx);
                        let p = (cx.windows().len() == 2).then(|| cx.windows()[1]);
                        (captured, reopen, p)
                    });
                    assert!(
                        captured_has(&captured, &v2, Some("B.md"))
                            || reopen_has(&reopen, &v2, Some("B.md")),
                        "open_another_vault(seed={seed}, accept={accept}) step {step}: lost before prompt"
                    );
                    if win.is_some() {
                        assert!(reopen_has(&reopen, &v2, Some("B.md")));
                        prompt_win = win;
                        break;
                    }
                    if !dispatcher.tick(false) {
                        cx.executor().advance_clock(Duration::from_millis(50));
                    }
                }
                let prompt_win = prompt_win.expect("Open another vault prompt must open");
                if accept {
                    cx.update(|cx| {
                        reader_open_fixture::with_destination(prompt_win, cx, |d| d.answer(false));
                    });
                    step_until_shown(
                        &dispatcher,
                        &mut cx,
                        &v2,
                        Some("B.md"),
                        &format!("open_another_vault_accept(seed={seed})"),
                        |cx| {
                            reader_startup_fixture::reader_snapshots(cx)
                                .iter()
                                .any(|s| s.vault_root == v2 && s.current_rel == "B.md")
                        },
                    );
                } else {
                    cx.update(|cx| {
                        let _ = prompt_win.update(cx, |_, window, _| window.remove_window());
                    });
                    drain_timers(&mut cx, 20);
                    let (captured, reopen) = cx.update(probe_restart);
                    assert!(
                        !captured_has(&captured, &v2, Some("B.md"))
                            && !reopen_has(&reopen, &v2, Some("B.md")),
                        "open_another_vault_cancel(seed={seed}): target must be gone after Cancel"
                    );
                }
                cx.quit();
                queue.restart();
            }

            // 3. "Open link" prompt: hold until answer, gone on Cancel, once on Open.
            for accept in [false, true] {
                quit_cancelled();
                let (dispatcher, mut cx) = seeded_cx(seed);
                let fixture = tempfile::tempdir().unwrap();
                let state = fixture.path().join("state");
                let vault = fixture.path().join("LinkPromptVault");
                std::fs::create_dir_all(&vault).unwrap();
                let vault = vault.canonicalize().unwrap();
                std::fs::write(vault.join("B.md"), "# B").unwrap();
                let Instance::Primary(lock, rx) =
                    connect_reserved(state.clone(), bare_intent(), None).unwrap()
                else {
                    panic!("primary");
                };
                let queue = Queue::new(lock, rx);
                let known = vec![vault.clone()];
                cx.update(|cx| {
                    reader_startup_fixture::test_init(cx);
                    reader_startup_fixture::install_open(cx);
                    reader_startup_fixture::install_ui_state(&state, cx);
                    reader_startup_fixture::set_test_session_directory(state.clone(), cx);
                    queue.clone().serve(cx, move |request, cx| {
                        if let Some(link) = &request.link {
                            reader_open_fixture::open_deep_link_among(link, &known, cx);
                        }
                    });
                });
                let mut req = bare_intent();
                req.link = Some("okilum://v/LinkPromptVault/B.md".into());
                assert!(matches!(
                    connect_reserved(state.clone(), req, None).unwrap(),
                    Instance::Forwarded
                ));
                let mut prompt_entry = None;
                for step in 0..400 {
                    let (captured, reopen, entry) = cx.update(|cx| {
                        let (captured, reopen) = probe_restart(cx);
                        let entry = (cx.windows().len() == 1)
                            .then(|| reader_open_fixture::link_prompts(cx).remove(&vault))
                            .flatten();
                        (captured, reopen, entry)
                    });
                    assert!(
                        captured_has(&captured, &vault, Some("B.md"))
                            || reopen_has(&reopen, &vault, Some("B.md")),
                        "open_link_prompt(seed={seed}, accept={accept}) step {step}: lost before prompt"
                    );
                    if entry.is_some() {
                        assert!(reopen_has(&reopen, &vault, Some("B.md")));
                        prompt_entry = entry;
                        break;
                    }
                    if !dispatcher.tick(false) {
                        cx.executor().advance_clock(Duration::from_millis(50));
                    }
                }
                let (prompt_win, _prompt_opts) = prompt_entry.expect("Open link prompt must open");
                if accept {
                    let mut visual = gpui::VisualTestContext::from_window(prompt_win, &cx);
                    visual.update(|window, cx| window.draw(cx).clear(cx));
                    visual.simulate_keystrokes("enter");
                    step_until_shown(
                        &dispatcher,
                        &mut cx,
                        &vault,
                        Some("B.md"),
                        &format!("open_link_accept(seed={seed})"),
                        |cx| {
                            let snaps = reader_startup_fixture::reader_snapshots(cx);
                            snaps.len() == 1 && snaps[0].current_rel == "B.md"
                        },
                    );
                } else {
                    cx.update(|cx| {
                        let _ = prompt_win.update(cx, |_, window, _| window.remove_window());
                    });
                    drain_timers(&mut cx, 20);
                    let (captured, reopen) = cx.update(probe_restart);
                    assert!(
                        !captured_has(&captured, &vault, Some("B.md"))
                            && !reopen_has(&reopen, &vault, Some("B.md")),
                        "open_link_cancel(seed={seed}): target must be gone after Cancel"
                    );
                }
                cx.quit();
                queue.restart();
            }

            // 4. Queued note in a loading window through step_until_shown.
            {
                quit_cancelled();
                let (dispatcher, mut cx) = seeded_cx(seed);
                let fixture = tempfile::tempdir().unwrap();
                let state = fixture.path().join("state");
                let vault = fixture.path().join("StepQueueVault");
                std::fs::create_dir_all(&vault).unwrap();
                let vault = vault.canonicalize().unwrap();
                std::fs::write(vault.join("A.md"), "# A").unwrap();
                std::fs::write(vault.join("B.md"), "# B").unwrap();
                let Instance::Primary(lock, rx) =
                    connect_reserved(state.clone(), bare_intent(), None).unwrap()
                else {
                    panic!("primary");
                };
                let queue = Queue::new(lock, rx);
                let (release_a, hold_a) = async_channel::bounded::<()>(1);
                cx.update(|cx| {
                    reader_open_fixture::test_init(cx);
                    reader_startup_fixture::install_open(cx);
                    reader_startup_fixture::install_ui_state(&state, cx);
                    reader_startup_fixture::set_test_session_directory(state.clone(), cx);
                    let _ = reader_open_fixture::create_window(
                        Opts {
                            vault: Some(vault.clone()),
                            note: Some("A.md".into()),
                            session_directory: Some(state.clone()),
                            cache_base_override: Some(fixture.path().join("cache")),
                            validation_hold: Some(hold_a),
                            ..Default::default()
                        },
                        cx,
                    );
                });
                for _ in 0..100 {
                    let snaps = cx.update(|cx| reader_startup_fixture::reader_snapshots(cx));
                    if snaps.len() == 1 && !snaps[0].document_ready {
                        break;
                    }
                    if !dispatcher.tick(false) {
                        cx.executor().advance_clock(Duration::from_millis(5));
                    }
                }
                cx.update(|cx| queue.clone().serve(cx, dispatch_request));
                let mut req = bare_intent();
                req.vault = Some(vault.clone());
                req.note = Some("B.md".into());
                assert!(matches!(
                    connect_reserved(state.clone(), req, None).unwrap(),
                    Instance::Forwarded
                ));
                let mut saw_queued = 0usize;
                let mut release_a = Some(release_a);
                step_until_shown_with(
                    &dispatcher,
                    &mut cx,
                    &vault,
                    Some("B.md"),
                    &format!("queued_note(seed={seed})"),
                    |cx| {
                        let snaps = reader_startup_fixture::reader_snapshots(cx);
                        snaps.len() == 1
                            && snaps[0].document_ready
                            && snaps[0].current_rel == "B.md"
                    },
                    |_, captured, reopen, cx| {
                        let snaps = reader_startup_fixture::reader_snapshots(cx);
                        if snaps.len() == 1
                            && !snaps[0].document_ready
                            && captured_has(captured, &vault, Some("B.md"))
                            && reopen.is_empty()
                        {
                            saw_queued += 1;
                            if let Some(tx) = release_a.take() {
                                let _ = tx.try_send(());
                            }
                        }
                    },
                );
                assert!(
                    saw_queued >= 1,
                    "queued_note(seed={seed}): must observe queued_open_note active while A.md is still loading"
                );
                cx.quit();
                queue.restart();
            }
        }
    }

    #[gpui::test]
    fn r4_overlap_in_capture_and_reopen_produces_one_window_in_new_version(
        cx: &mut gpui::TestAppContext,
    ) {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        quit_cancelled();
        cx.executor().allow_parking();
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let vault = fixture.path().join("OverlapVault");
        std::fs::create_dir_all(&vault).unwrap();
        let vault = vault.canonicalize().unwrap();
        std::fs::write(vault.join("B.md"), "# B").unwrap();
        let reopen_req = Request {
            nonce: String::new(),
            vault: Some(vault.clone()),
            path: None,
            note: Some("B.md".into()),
            index_dir: None,
            session_directory: Some(state.clone()),
            query: None,
            use_html: false,
            copy_source: false,
            jump: false,
            link: None,
            single_file: false,
            new_draft: None,
            draft_activation_token: None,
            update_refused: None,
            update_rolled_back: false,
            update_rolled_back_stage: None,
            update_restored_manually: false,
        };
        let Instance::Primary(lock, rx) =
            connect_reopening(state.clone(), bare_intent(), None, vec![reopen_req]).unwrap()
        else {
            panic!("primary");
        };
        let queue = Queue::new(lock, rx);
        cx.update(|cx| {
            reader_startup_fixture::test_init(cx);
            reader_startup_fixture::install_open(cx);
            reader_startup_fixture::install_open_windows(state.clone(), cx);
            reader_startup_fixture::set_test_session_directory(state.clone(), cx);
            queue.clone().serve(cx, dispatch_request);
            UpdateRestart::without_note(vault.clone()).restore(state.clone(), cx);
        });
        drain_timers(cx, 60);
        let snaps = cx.update(|cx| reader_startup_fixture::reader_snapshots(cx));
        cx.quit();
        queue.restart();
        assert_eq!(snaps.len(), 1, "overlap must produce exactly one window");
        assert_eq!(snaps[0].current_rel, "B.md");
    }

    #[gpui::test]
    fn r3_b_open_another_vault_prompt_carries_request_and_not_twice_after_open(
        cx: &mut gpui::TestAppContext,
    ) {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        quit_cancelled();
        cx.executor().allow_parking();
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let v1 = fixture.path().join("V1");
        let v2 = fixture.path().join("V2");
        std::fs::create_dir_all(&v1).unwrap();
        std::fs::create_dir_all(&v2).unwrap();
        let (v1, v2) = (v1.canonicalize().unwrap(), v2.canonicalize().unwrap());
        std::fs::write(v1.join("A.md"), "# A").unwrap();
        std::fs::write(v2.join("B.md"), "# B").unwrap();
        let Instance::Primary(lock, rx) =
            connect_reserved(state.clone(), bare_intent(), None).unwrap()
        else {
            panic!("primary");
        };
        let queue = Queue::new(lock, rx);
        cx.update(|cx| {
            reader_startup_fixture::test_init(cx);
            reader_startup_fixture::install_open(cx);
            reader_startup_fixture::install_ui_state(&state, cx);
            reader_startup_fixture::set_test_session_directory(state.clone(), cx);
            let _ = reader_open_fixture::open_window(
                Opts {
                    vault: Some(v1.clone()),
                    note: Some("A.md".into()),
                    session_directory: Some(state.clone()),
                    cache_base_override: Some(fixture.path().join("cache")),
                    ..Default::default()
                },
                cx,
            );
        });
        drain_timers(cx, 30);
        cx.update(|cx| {
            let v1_reader = reader_open_fixture::reader_of(&v1, cx).unwrap();
            reader_open_fixture::focused(v1_reader, cx);
            queue.clone().serve(cx, dispatch_request);
        });
        let mut req = bare_intent();
        req.vault = Some(v2.clone());
        req.note = Some("B.md".into());
        assert!(matches!(
            connect_reserved(state.clone(), req, None).unwrap(),
            Instance::Forwarded
        ));
        drain_timers(cx, 15);
        // "Open another vault" prompt is open (2 windows: V1 Reader + prompt).
        let (win_count, reader_count) = cx.update(|cx| {
            (
                cx.windows().len(),
                reader_startup_fixture::reader_snapshots(cx).len(),
            )
        });
        assert_eq!(
            (win_count, reader_count),
            (2, 1),
            "control: Open another vault prompt must be open"
        );
        let (_args, reopen) = cx.update(probe_restart);
        assert!(
            reopen_has(&reopen, &v2, Some("B.md")),
            "A.b: request waiting in Open another vault prompt was lost"
        );
        cx.quit();
        queue.restart();
    }

    #[gpui::test]
    fn r3_c_replace_vault_current_window_preserves_request_and_not_twice(
        cx: &mut gpui::TestAppContext,
    ) {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        quit_cancelled();
        cx.executor().allow_parking();
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let v1 = fixture.path().join("CurV1");
        let v2 = fixture.path().join("CurV2");
        std::fs::create_dir_all(&v1).unwrap();
        std::fs::create_dir_all(&v2).unwrap();
        let (v1, v2) = (v1.canonicalize().unwrap(), v2.canonicalize().unwrap());
        std::fs::write(v1.join("A.md"), "# A").unwrap();
        std::fs::write(v2.join("B.md"), "# B").unwrap();
        let Instance::Primary(lock, rx) =
            connect_reserved(state.clone(), bare_intent(), None).unwrap()
        else {
            panic!("primary");
        };
        let queue = Queue::new(lock, rx);
        cx.update(|cx| {
            reader_startup_fixture::test_init(cx);
            reader_startup_fixture::install_open(cx);
            reader_startup_fixture::install_ui_state(&state, cx);
            reader_open_fixture::reader_ui_state::set_vault_open("current", cx);
            reader_startup_fixture::set_test_session_directory(state.clone(), cx);
            let _ = reader_open_fixture::open_window(
                Opts {
                    vault: Some(v1.clone()),
                    note: Some("A.md".into()),
                    session_directory: Some(state.clone()),
                    cache_base_override: Some(fixture.path().join("cache")),
                    ..Default::default()
                },
                cx,
            );
        });
        drain_timers(cx, 30);
        cx.update(|cx| {
            let v1_reader = reader_open_fixture::reader_of(&v1, cx).unwrap();
            reader_open_fixture::focused(v1_reader, cx);
            queue.clone().serve(cx, dispatch_request);
        });
        let mut req = bare_intent();
        req.vault = Some(v2.clone());
        req.note = Some("B.md".into());
        assert!(matches!(
            connect_reserved(state.clone(), req, None).unwrap(),
            Instance::Forwarded
        ));
        for _ in 0..200 {
            cx.executor().advance_clock(Duration::from_millis(5));
            let (args, reopen, snaps) = cx.update(|cx| {
                let (args, reopen) = probe_restart(cx);
                let snaps = reader_startup_fixture::reader_snapshots(cx);
                (args, reopen, snaps)
            });
            let in_capture = captured_has(&args, &v2, Some("B.md"));
            let in_reopen = reopen_has(&reopen, &v2, Some("B.md"));
            assert!(
                in_capture || in_reopen,
                "A.c: replace_vault lost V2/B.md mid-switch (args={args:?}, reopen_len={})",
                reopen.len()
            );
            if snaps.len() == 1 && snaps[0].vault_root == v2 && snaps[0].current_rel == "B.md" {
                assert!(
                    in_capture && !in_reopen,
                    "A.c control: once switched, V2/B.md must be captured once and not in --reopen"
                );
                break;
            }
            cx.executor().run_until_parked();
        }
        let snaps = cx.update(|cx| reader_startup_fixture::reader_snapshots(cx));
        assert_eq!(snaps.len(), 1);
        assert_eq!(snaps[0].vault_root, v2);
        assert_eq!(snaps[0].current_rel, "B.md");
        cx.quit();
        queue.restart();
    }

    #[gpui::test]
    fn r3_d_queued_note_in_loading_window_survives_first_note_accept_and_not_twice(
        cx: &mut gpui::TestAppContext,
    ) {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        quit_cancelled();
        cx.executor().allow_parking();
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let vault = fixture.path().join("QueueVault");
        std::fs::create_dir_all(&vault).unwrap();
        let vault = vault.canonicalize().unwrap();
        std::fs::write(vault.join("A.md"), "# A").unwrap();
        std::fs::write(vault.join("B.md"), "# B").unwrap();
        let Instance::Primary(lock, rx) =
            connect_reserved(state.clone(), bare_intent(), None).unwrap()
        else {
            panic!("primary");
        };
        let queue = Queue::new(lock, rx);
        cx.update(|cx| {
            reader_startup_fixture::test_init(cx);
            reader_startup_fixture::install_open(cx);
            reader_startup_fixture::install_ui_state(&state, cx);
            reader_startup_fixture::set_test_session_directory(state.clone(), cx);
            let _ = reader_open_fixture::create_window(
                Opts {
                    vault: Some(vault.clone()),
                    note: Some("A.md".into()),
                    session_directory: Some(state.clone()),
                    cache_base_override: Some(fixture.path().join("cache")),
                    ..Default::default()
                },
                cx,
            );
        });
        for _ in 0..50 {
            cx.executor().advance_clock(Duration::from_millis(5));
            cx.run_until_parked();
            if cx.update(|cx| reader_startup_fixture::reader_snapshots(cx).len()) == 1 {
                break;
            }
        }
        assert_eq!(
            cx.update(|cx| reader_startup_fixture::reader_snapshots(cx).len()),
            1,
            "control: vault window exists before B.md arrives"
        );
        cx.update(|cx| {
            queue.clone().serve(cx, dispatch_request);
        });
        // Send request for B.md into the existing vault window.
        let mut req = bare_intent();
        req.vault = Some(vault.clone());
        req.note = Some("B.md".into());
        assert!(matches!(
            connect_reserved(state.clone(), req, None).unwrap(),
            Instance::Forwarded
        ));
        for _ in 0..200 {
            cx.executor().advance_clock(Duration::from_millis(50));
            let (args, reopen, snaps) = cx.update(|cx| {
                let (args, reopen) = probe_restart(cx);
                let snaps = reader_startup_fixture::reader_snapshots(cx);
                (args, reopen, snaps)
            });
            let in_capture = captured_has(&args, &vault, Some("B.md"));
            let in_reopen = reopen_has(&reopen, &vault, Some("B.md"));
            assert!(
                in_capture || in_reopen,
                "A.d: queued B.md lost when A.md accepted (snaps={}, captured={args:?})",
                snaps.len()
            );
            if snaps.len() == 1 && snaps[0].current_rel == "B.md" {
                assert!(
                    in_capture && !in_reopen,
                    "A.d control: once B.md shown, must be captured once and not in --reopen"
                );
                break;
            }
            cx.executor().run_until_parked();
        }
        let snaps = cx.update(|cx| reader_startup_fixture::reader_snapshots(cx));
        assert_eq!(snaps.len(), 1);
        assert_eq!(snaps[0].current_rel, "B.md");
        cx.quit();
        queue.restart();
    }

    #[gpui::test]
    fn r3_b_superseded_note_by_text_file_is_not_reopened_by_later_update(
        cx: &mut gpui::TestAppContext,
    ) {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        quit_cancelled();
        cx.executor().allow_parking();
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let vault = fixture.path().join("TextSupersede");
        std::fs::create_dir_all(&vault).unwrap();
        let vault = vault.canonicalize().unwrap();
        std::fs::write(vault.join("A.md"), "# A").unwrap();
        std::fs::write(vault.join("B.md"), "# B").unwrap();
        std::fs::write(vault.join("plain.txt"), "hello plain").unwrap();
        let Instance::Primary(lock, rx) =
            connect_reserved(state.clone(), bare_intent(), None).unwrap()
        else {
            panic!("primary");
        };
        let queue = Queue::new(lock, rx);
        let known = vec![vault.clone()];
        cx.update(|cx| {
            reader_startup_fixture::test_init(cx);
            reader_startup_fixture::install_open(cx);
            reader_startup_fixture::install_ui_state(&state, cx);
            reader_startup_fixture::set_test_session_directory(state.clone(), cx);
            let _ = reader_open_fixture::open_window(
                Opts {
                    vault: Some(vault.clone()),
                    note: Some("A.md".into()),
                    session_directory: Some(state.clone()),
                    cache_base_override: Some(fixture.path().join("cache")),
                    ..Default::default()
                },
                cx,
            );
        });
        drain_timers(cx, 30);
        // Send link to B.md, let open_window resolve and start preparing B.md,
        // then open plain.txt before B.md is accepted.
        cx.update(|cx| {
            queue.clone().serve(cx, move |request, cx| {
                if let Some(link) = &request.link {
                    reader_open_fixture::open_deep_link_among(link, &known, cx);
                }
            });
        });
        let mut req = bare_intent();
        req.link = Some("okilum://v/TextSupersede/B.md".into());
        assert!(matches!(
            connect_reserved(state.clone(), req, None).unwrap(),
            Instance::Forwarded
        ));
        drain_timers(cx, 15);
        cx.update(|cx| {
            let window = cx.windows()[0];
            reader_startup_fixture::navigate(window, "plain.txt", cx);
        });
        drain_timers(cx, 15);
        let (args, reopen) = cx.update(probe_restart);
        assert!(
            reopen.is_empty(),
            "B: superseded B.md stayed in --reopen after user opened plain.txt"
        );
        assert!(
            captured_has(&args, &vault, Some("plain.txt")),
            "B: capture must record plain.txt, got {args:?}"
        );
        cx.quit();
        queue.restart();
    }

    #[test]
    fn i4547_refuses_update_restart_on_another_vault_during_deleted_note_question() {
        use gpui_component::WindowExt as _;
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        quit_cancelled();
        let (dispatcher, mut cx) = seeded_cx(1);
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let v1 = fixture.path().join("DelVault1");
        let v2 = fixture.path().join("DelVault2");
        std::fs::create_dir_all(&v1).unwrap();
        std::fs::create_dir_all(&v2).unwrap();
        let (v1, v2) = (v1.canonicalize().unwrap(), v2.canonicalize().unwrap());
        std::fs::write(v1.join("first.md"), "# First\nonly in memory\n").unwrap();
        std::fs::write(v2.join("target.md"), "# Target\n").unwrap();
        let Instance::Primary(lock, rx) =
            connect_reserved(state.clone(), bare_intent(), None).unwrap()
        else {
            panic!("primary");
        };
        let queue = Queue::new(lock, rx);
        cx.update(|cx| {
            okilum_shell::reader_editor_fixture::test_init(cx);
            reader_startup_fixture::install_open(cx);
            reader_startup_fixture::install_ui_state(&state, cx);
            reader_open_fixture::reader_ui_state::set_vault_open("current", cx);
            reader_startup_fixture::set_test_session_directory(state.clone(), cx);
        });
        let (_editor, visual) = okilum_shell::reader_editor_fixture::EditorReader::open(
            okilum_shell::reader_editor_fixture::Opts {
                vault: Some(v1.clone()),
                note: Some("first.md".into()),
                session_directory: Some(state.clone()),
                ..Default::default()
            },
            &mut cx,
        );
        visual.run_until_parked();
        visual.update(|_, cx| {
            let v1_reader = reader_open_fixture::reader_of(&v1, cx).unwrap();
            reader_open_fixture::focused(v1_reader, cx);
            queue.clone().serve(cx, dispatch_request);
        });
        std::fs::remove_file(v1.join("first.md")).unwrap();

        let mut req = bare_intent();
        req.vault = Some(v2.clone());
        req.note = Some("target.md".into());
        assert!(matches!(
            connect_reserved(state.clone(), req, None).unwrap(),
            Instance::Forwarded
        ));
        let mut dialog_open = false;
        for _ in 0..400 {
            if visual.update(|window, cx| window.has_active_dialog(cx)) {
                dialog_open = true;
                break;
            }
            if !dispatcher.tick(false) {
                visual.executor().advance_clock(Duration::from_millis(50));
            }
        }
        assert!(
            dialog_open,
            "deleted-note question must open for replace_vault"
        );

        let armed = Rc::new(std::cell::Cell::new(false));
        let armed_copy = armed.clone();
        let err = visual
            .update(|_, cx| {
                run_update_restart(
                    cx,
                    okilum_shell::reader_loading_fixture::reader_update_restart::prepare,
                    |_| {
                        armed_copy.set(true);
                        Ok(())
                    },
                )
            })
            .expect_err("update restart must be refused while deleted-note question is open");
        assert!(!armed.get(), "arm must not run when restart is refused");
        let reason = okilum_shell_kit::restart_refusal::text(&err, None);
        assert!(
            reason.contains("deleted note") && reason.contains("stay open"),
            "unexpected refusal reason: {reason}"
        );
        assert!(
            visual.update(|window, cx| window.has_active_dialog(cx)),
            "question must stay open after refused restart"
        );

        click_selector(visual, "deleted-note-dont-save");
        for _ in 0..400 {
            let done = visual.update(|_, cx| {
                let snaps = reader_startup_fixture::reader_snapshots(cx);
                snaps.len() == 1 && snaps[0].vault_root == v2 && snaps[0].current_rel == "target.md"
            });
            if done {
                break;
            }
            if !dispatcher.tick(false) {
                visual.executor().advance_clock(Duration::from_millis(50));
            }
        }
        let args = visual
            .update(|_, cx| {
                run_update_restart(
                    cx,
                    okilum_shell::reader_loading_fixture::reader_update_restart::prepare,
                    |args| Ok(args.to_vec()),
                )
            })
            .expect("restart must succeed after answering deleted-note question");
        assert!(
            args.iter().any(|a| a == v2.as_os_str()) && args.iter().any(|a| a == "target.md"),
            "restart args must carry vault 2 target.md: {args:?}"
        );
        quit_cancelled();
        cx.quit();
        queue.restart();
    }

    #[test]
    fn i4547_refuses_update_restart_when_note_deleted_during_load() {
        use gpui_component::WindowExt as _;
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        quit_cancelled();
        let (dispatcher, mut cx) = seeded_cx(1);
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let vault = fixture.path().join("DelMidLoad");
        std::fs::create_dir_all(&vault).unwrap();
        let vault = vault.canonicalize().unwrap();
        std::fs::write(vault.join("first.md"), "# First\nonly in memory\n").unwrap();
        std::fs::write(vault.join("asked.md"), "# Asked\n").unwrap();
        let Instance::Primary(lock, rx) =
            connect_reserved(state.clone(), bare_intent(), None).unwrap()
        else {
            panic!("primary");
        };
        let queue = Queue::new(lock, rx);
        cx.update(|cx| {
            okilum_shell::reader_editor_fixture::test_init(cx);
            reader_startup_fixture::install_open(cx);
            reader_startup_fixture::install_ui_state(&state, cx);
            reader_startup_fixture::set_test_session_directory(state.clone(), cx);
        });
        let (_editor, visual) = okilum_shell::reader_editor_fixture::EditorReader::open(
            okilum_shell::reader_editor_fixture::Opts {
                vault: Some(vault.clone()),
                note: Some("first.md".into()),
                session_directory: Some(state.clone()),
                ..Default::default()
            },
            &mut cx,
        );
        visual.run_until_parked();
        visual.update(|_, cx| queue.clone().serve(cx, dispatch_request));

        // Request asked.md while first.md still exists on disk; delete first.md
        // once asked.md begins preparing so the question opens in accept_prepared_document_using.
        let mut req = bare_intent();
        req.vault = Some(vault.clone());
        req.note = Some("asked.md".into());
        assert!(matches!(
            connect_reserved(state.clone(), req, None).unwrap(),
            Instance::Forwarded
        ));
        let mut deleted_mid_load = false;
        let mut dialog_open = false;
        for _ in 0..400 {
            let (captured, has_dialog) = visual.update(|window, cx| {
                (
                    okilum_shell::reader_loading_fixture::reader_update_restart::capture(cx),
                    window.has_active_dialog(cx),
                )
            });
            if !deleted_mid_load && captured_has(&captured, &vault, Some("asked.md")) && !has_dialog
            {
                std::fs::remove_file(vault.join("first.md")).unwrap();
                deleted_mid_load = true;
            }
            if has_dialog {
                dialog_open = true;
                break;
            }
            if !dispatcher.tick(false) {
                visual.executor().advance_clock(Duration::from_millis(50));
            }
        }
        assert!(
            deleted_mid_load,
            "must delete first.md while asked.md is preparing"
        );
        assert!(
            dialog_open,
            "deleted-note question must open at end of load"
        );

        let armed = Rc::new(std::cell::Cell::new(false));
        let armed_copy = armed.clone();
        let err = visual
            .update(|_, cx| {
                run_update_restart(
                    cx,
                    okilum_shell::reader_loading_fixture::reader_update_restart::prepare,
                    |_| {
                        armed_copy.set(true);
                        Ok(())
                    },
                )
            })
            .expect_err("update restart must be refused while end-of-load question is open");
        assert!(!armed.get(), "arm must not run when restart is refused");
        let reason = okilum_shell_kit::restart_refusal::text(&err, None);
        assert!(
            reason.contains("deleted note") && reason.contains("stay open"),
            "unexpected refusal reason: {reason}"
        );

        click_selector(visual, "deleted-note-dont-save");
        for _ in 0..400 {
            let done = visual.update(|_, cx| {
                let snaps = reader_startup_fixture::reader_snapshots(cx);
                snaps.len() == 1 && snaps[0].current_rel == "asked.md"
            });
            if done {
                break;
            }
            if !dispatcher.tick(false) {
                visual.executor().advance_clock(Duration::from_millis(50));
            }
        }
        let args = visual
            .update(|_, cx| {
                run_update_restart(
                    cx,
                    okilum_shell::reader_loading_fixture::reader_update_restart::prepare,
                    |args| Ok(args.to_vec()),
                )
            })
            .expect("restart must succeed after answering end-of-load question");
        assert!(
            args.iter().any(|a| a == "asked.md"),
            "restart args must carry asked.md: {args:?}"
        );
        quit_cancelled();
        cx.quit();
        queue.restart();
    }

    #[test]
    fn i4547_refuses_update_restart_for_in_memory_deleted_note_and_clears_on_answer_or_close() {
        use gpui_component::WindowExt as _;
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        quit_cancelled();
        let (dispatcher, mut cx) = seeded_cx(1);
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let v1 = fixture.path().join("DelMem1");
        let v2 = fixture.path().join("DelMem2");
        std::fs::create_dir_all(&v1).unwrap();
        std::fs::create_dir_all(&v2).unwrap();
        let (v1, v2) = (v1.canonicalize().unwrap(), v2.canonicalize().unwrap());
        std::fs::write(v1.join("first.md"), "# First\nonly in memory\n").unwrap();
        std::fs::write(v1.join("asked.md"), "# Asked\n").unwrap();
        std::fs::write(v2.join("other.md"), "# Other\n").unwrap();
        let Instance::Primary(lock, rx) =
            connect_reserved(state.clone(), bare_intent(), None).unwrap()
        else {
            panic!("primary");
        };
        let queue = Queue::new(lock, rx);
        cx.update(|cx| {
            okilum_shell::reader_editor_fixture::test_init(cx);
            reader_startup_fixture::install_open(cx);
            reader_startup_fixture::install_ui_state(&state, cx);
            reader_startup_fixture::set_test_session_directory(state.clone(), cx);
        });
        let (_editor, visual) = okilum_shell::reader_editor_fixture::EditorReader::open(
            okilum_shell::reader_editor_fixture::Opts {
                vault: Some(v1.clone()),
                note: Some("first.md".into()),
                session_directory: Some(state.clone()),
                ..Default::default()
            },
            &mut cx,
        );
        visual.run_until_parked();
        // Open a second window (no deleted note) to verify refusal applies across
        // windows and clears when the asking window is answered or closed.
        visual.update(|_, cx| {
            let _ = reader_open_fixture::open_window(
                Opts {
                    vault: Some(v2.clone()),
                    note: Some("other.md".into()),
                    session_directory: Some(state.clone()),
                    cache_base_override: Some(fixture.path().join("cache")),
                    ..Default::default()
                },
                cx,
            );
        });
        for _ in 0..30 {
            visual.executor().advance_clock(Duration::from_millis(100));
            visual.run_until_parked();
        }
        visual.update(|_, cx| queue.clone().serve(cx, dispatch_request));
        std::fs::remove_file(v1.join("first.md")).unwrap();

        let trigger = |state: &std::path::Path,
                       v1: &std::path::Path,
                       visual: &mut gpui::VisualTestContext| {
            let mut req = bare_intent();
            req.vault = Some(v1.to_path_buf());
            req.note = Some("asked.md".into());
            assert!(matches!(
                connect_reserved(state.to_path_buf(), req, None).unwrap(),
                Instance::Forwarded
            ));
            for _ in 0..400 {
                if visual.update(|window, cx| window.has_active_dialog(cx)) {
                    return true;
                }
                if !dispatcher.tick(false) {
                    visual.executor().advance_clock(Duration::from_millis(50));
                }
            }
            false
        };

        assert!(trigger(&state, &v1, visual), "question must open");
        assert!(
            visual
                .update(|_, cx| {
                    okilum_shell::reader_loading_fixture::reader_update_restart::prepare(cx)
                })
                .is_err(),
            "restart must be refused while window 1 asks about unedited deleted note"
        );
        // Question answered (Cancel): refusal clears and restart succeeds.
        click_selector(visual, "deleted-note-cancel");
        assert!(!visual.update(|window, cx| window.has_active_dialog(cx)));
        assert!(
            visual
                .update(|_, cx| {
                    okilum_shell::reader_loading_fixture::reader_update_restart::prepare(cx)
                })
                .is_ok(),
            "restart must succeed after Cancel"
        );

        // Trigger again, verify refusal, then close window 1 -> refusal clears for window 2.
        assert!(trigger(&state, &v1, visual), "question must open again");
        assert!(
            visual
                .update(|_, cx| {
                    okilum_shell::reader_loading_fixture::reader_update_restart::prepare(cx)
                })
                .is_err(),
            "restart must be refused while window 1 asks again"
        );
        visual.update(|window, _| window.remove_window());
        drain_timers(&mut cx, 10);
        let args = cx
            .update(okilum_shell::reader_loading_fixture::reader_update_restart::prepare)
            .expect("restart must succeed after the asking window is closed");
        assert!(
            args.iter().any(|a| a == v2.as_os_str()),
            "remaining window 2 must still be captured: {args:?}"
        );
        quit_cancelled();
        cx.quit();
        queue.restart();
    }

    #[test]
    fn i4539_in_flight_link_position_survives_update_restart_once_and_clears() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut target_body = String::from("# Top\n\n");
        for i in 1..=25 {
            target_body.push_str(&format!("Paragraph {i} filler text.\n\n"));
        }
        target_body.push_str("## Deep Heading\n\n");
        target_body.push_str("Line target paragraph.\n\n");
        target_body.push_str("Block target paragraph. ^myblock\n");

        let cases = [
            (
                "heading",
                "okilum://v/LinkPosVault/target.md#Deep%20Heading",
            ),
            ("line", "okilum://v/LinkPosVault/target.md?line=54"),
            ("block", "okilum://v/LinkPosVault/target.md#%5Emyblock"),
        ];

        for (label, link_url) in cases {
            quit_cancelled();
            let (dispatcher, mut cx) = seeded_cx(1);
            let fixture = tempfile::tempdir().unwrap();
            let state = fixture.path().join("state");
            let vault = fixture.path().join("LinkPosVault");
            std::fs::create_dir_all(&vault).unwrap();
            let vault = vault.canonicalize().unwrap();
            std::fs::write(vault.join("first.md"), "# First\n").unwrap();
            std::fs::write(vault.join("target.md"), &target_body).unwrap();
            std::fs::write(vault.join("other.md"), "# Other\n").unwrap();
            let known = vec![vault.clone()];

            let Instance::Primary(lock, rx) =
                connect_reserved(state.clone(), bare_intent(), None).unwrap()
            else {
                panic!("primary");
            };
            let queue = Queue::new(lock, rx);
            cx.update(|cx| {
                reader_startup_fixture::test_init(cx);
                reader_startup_fixture::install_open(cx);
                reader_startup_fixture::install_ui_state(&state, cx);
                reader_startup_fixture::set_test_session_directory(state.clone(), cx);
                let _ = reader_open_fixture::open_window(
                    Opts {
                        vault: Some(vault.clone()),
                        note: Some("first.md".into()),
                        session_directory: Some(state.clone()),
                        cache_base_override: Some(fixture.path().join("cache")),
                        ..Default::default()
                    },
                    cx,
                );
            });
            drain_timers(&mut cx, 30);
            let known_serve = known.clone();
            cx.update(|cx| {
                queue.clone().serve(cx, move |request, cx| {
                    if let Some(link) = &request.link {
                        reader_open_fixture::open_deep_link_among(link, &known_serve, cx);
                    } else {
                        dispatch_request(request, cx);
                    }
                });
            });

            // Send positioned link into open vault window; probe while target.md is preparing.
            let mut req = bare_intent();
            req.link = Some(link_url.into());
            assert!(matches!(
                connect_reserved(state.clone(), req, None).unwrap(),
                Instance::Forwarded
            ));
            let mut captured_during_load: Option<(
                Vec<okilum_shell::reader_loading_fixture::reader_update_restart::Window>,
                Vec<Request>,
            )> = None;
            for _ in 0..400 {
                let (snaps, (captured, reopen)) = cx.update(|cx| {
                    (
                        reader_startup_fixture::reader_snapshots(cx),
                        probe_restart(cx),
                    )
                });
                if snaps.len() == 1
                    && snaps[0].current_rel == "first.md"
                    && captured_has(&captured, &vault, Some("target.md"))
                {
                    captured_during_load = Some((captured, reopen));
                    break;
                }
                if snaps.len() == 1 && snaps[0].current_rel == "target.md" {
                    break;
                }
                if !dispatcher.tick(false) {
                    cx.executor().advance_clock(Duration::from_millis(20));
                }
            }
            let (captured, reopen) = captured_during_load
                .unwrap_or_else(|| panic!("{label}: never observed preparing state for target.md"));
            assert!(
                captured_has(&captured, &vault, Some("target.md")),
                "{label}: capture must still carry target.md for rollback/older version"
            );
            assert!(
                reopen.iter().any(|r| r.link.as_deref() == Some(link_url)),
                "{label}: --reopen must preserve positioned link while target.md is loading (reopen_len={})",
                reopen.len()
            );

            // Let target.md finish loading -> finished link must leave nothing behind in --reopen.
            drain_timers(&mut cx, 30);
            let (_, reopen_after) = cx.update(probe_restart);
            assert!(
                reopen_after.is_empty(),
                "{label}: finished link must leave nothing in --reopen (got len={})",
                reopen_after.len()
            );

            // Simulate the new version starting with both restored window and --reopen.
            cx.update(|cx| {
                for w in cx.windows() {
                    let _ = w.update(cx, |_, window, _| window.remove_window());
                }
            });
            drain_timers(&mut cx, 10);
            cx.quit();
            queue.restart();

            // Fresh process with the captured window and --reopen.
            quit_cancelled();
            let (_d2, mut cx2) = seeded_cx(2);
            let state2 = fixture.path().join("state2");
            let Instance::Primary(lock2, rx2) =
                connect_reopening(state2.clone(), bare_intent(), None, reopen).unwrap()
            else {
                panic!("primary2");
            };
            let queue2 = Queue::new(lock2, rx2);
            let known2 = known.clone();
            cx2.update(|cx| {
                reader_startup_fixture::test_init(cx);
                reader_startup_fixture::install_open(cx);
                reader_startup_fixture::install_ui_state(&state2, cx);
                reader_startup_fixture::set_test_session_directory(state2.clone(), cx);
                queue2.clone().serve(cx, move |request, cx| {
                    if let Some(link) = &request.link {
                        reader_open_fixture::open_deep_link_among(link, &known2, cx);
                    } else {
                        dispatch_request(request, cx);
                    }
                });
                UpdateRestart::without_note(vault.clone()).restore(state2.clone(), cx);
            });
            drain_timers(&mut cx2, 60);
            let snaps2 = cx2.update(|cx| reader_startup_fixture::reader_snapshots(cx));
            assert_eq!(
                snaps2.len(),
                1,
                "{label}: new version must open exactly one window"
            );
            assert_eq!(snaps2[0].current_rel, "target.md");
            assert!(
                snaps2[0].place_item > 0,
                "{label}: new version must land at the link position, not at the top (place_item={})",
                snaps2[0].place_item
            );
            let (_, reopen_final) = cx2.update(probe_restart);
            assert!(
                reopen_final.is_empty(),
                "{label}: reopened link must clear once landed"
            );
            cx2.quit();
            queue2.restart();
        }

        // Superseded positioned link leaves nothing behind in --reopen.
        {
            quit_cancelled();
            let (dispatcher, mut cx) = seeded_cx(1);
            let fixture = tempfile::tempdir().unwrap();
            let state = fixture.path().join("state-sup");
            let vault = fixture.path().join("LinkPosVault");
            std::fs::create_dir_all(&vault).unwrap();
            let vault = vault.canonicalize().unwrap();
            std::fs::write(vault.join("first.md"), "# First\n").unwrap();
            std::fs::write(vault.join("target.md"), &target_body).unwrap();
            std::fs::write(vault.join("other.md"), "# Other\n").unwrap();
            let known = vec![vault.clone()];
            let Instance::Primary(lock, rx) =
                connect_reserved(state.clone(), bare_intent(), None).unwrap()
            else {
                panic!("primary");
            };
            let queue = Queue::new(lock, rx);
            cx.update(|cx| {
                reader_startup_fixture::test_init(cx);
                reader_startup_fixture::install_open(cx);
                reader_startup_fixture::install_ui_state(&state, cx);
                reader_startup_fixture::set_test_session_directory(state.clone(), cx);
                let _ = reader_open_fixture::open_window(
                    Opts {
                        vault: Some(vault.clone()),
                        note: Some("first.md".into()),
                        session_directory: Some(state.clone()),
                        cache_base_override: Some(fixture.path().join("cache")),
                        ..Default::default()
                    },
                    cx,
                );
            });
            drain_timers(&mut cx, 30);
            let known_serve = known.clone();
            cx.update(|cx| {
                queue.clone().serve(cx, move |request, cx| {
                    if let Some(link) = &request.link {
                        reader_open_fixture::open_deep_link_among(link, &known_serve, cx);
                    }
                });
            });
            let mut req = bare_intent();
            req.link = Some("okilum://v/LinkPosVault/target.md#Deep%20Heading".into());
            assert!(matches!(
                connect_reserved(state.clone(), req, None).unwrap(),
                Instance::Forwarded
            ));
            let mut saw_preparing = false;
            for _ in 0..400 {
                let (captured, reopen) = cx.update(probe_restart);
                if captured_has(&captured, &vault, Some("target.md")) && !reopen.is_empty() {
                    saw_preparing = true;
                    break;
                }
                if !dispatcher.tick(false) {
                    cx.executor().advance_clock(Duration::from_millis(20));
                }
            }
            assert!(
                saw_preparing,
                "must observe target.md preparing with --reopen"
            );
            cx.update(|cx| {
                let window = cx.windows()[0];
                reader_startup_fixture::navigate(window, "other.md", cx);
            });
            let (captured, reopen) = cx.update(probe_restart);
            assert!(
                reopen.is_empty(),
                "superseded positioned link must leave nothing in --reopen (got len={})",
                reopen.len()
            );
            assert!(
                captured_has(&captured, &vault, Some("other.md")),
                "capture must reflect superseding note other.md (got {captured:?})"
            );
            cx.quit();
            queue.restart();
        }
    }

    #[gpui::test]
    fn i4548_hung_restore_serves_link_in_time_and_late_restore_does_not_open_second_copy(
        cx: &mut gpui::TestAppContext,
    ) {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        quit_cancelled();
        cx.executor().allow_parking();
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let vault = fixture.path().join("HungVault");
        std::fs::create_dir_all(&vault).unwrap();
        let vault = vault.canonicalize().unwrap();
        std::fs::write(vault.join("A.md"), "# A\n").unwrap();

        let Instance::Primary(lock, rx) =
            connect_reserved(state.clone(), bare_intent(), None).unwrap()
        else {
            panic!("primary");
        };
        let queue = Queue::new(lock, rx);
        let release_restore = cx.update(|cx| {
            reader_startup_fixture::test_init(cx);
            reader_startup_fixture::install_open(cx);
            reader_startup_fixture::install_open_windows(state.clone(), cx);
            reader_startup_fixture::set_test_session_directory(state.clone(), cx);
            queue.clone().serve(cx, dispatch_request);
            let release = UpdateRestart::hold_next_restore(cx);
            UpdateRestart::without_note(vault.clone()).restore(state.clone(), cx);
            release
        });

        // Forward a link for HungVault while restore is hung.
        let mut req = bare_intent();
        req.vault = Some(vault.clone());
        req.note = Some("A.md".into());
        assert!(matches!(
            connect_reserved(state.clone(), req, None).unwrap(),
            Instance::Forwarded
        ));

        // Advance past the serve-hold timeout while restore is still hung.
        for _ in 0..80 {
            cx.executor().advance_clock(Duration::from_millis(100));
            cx.run_until_parked();
            let opened = cx.update(|cx| {
                let snaps = reader_startup_fixture::reader_snapshots(cx);
                snaps.len() == 1 && snaps[0].vault_root == vault && snaps[0].current_rel == "A.md"
            });
            if opened {
                break;
            }
        }
        let snaps_before = cx.update(|cx| reader_startup_fixture::reader_snapshots(cx));
        assert_eq!(
            snaps_before.len(),
            1,
            "link must be served after serve-hold timeout while restore is still hung"
        );
        assert_eq!(snaps_before[0].current_rel, "A.md");

        // Now let the hung restore finish late: it must NOT open a second copy.
        drop(release_restore);
        drain_timers(cx, 60);
        let snaps_after = cx.update(|cx| reader_startup_fixture::reader_snapshots(cx));
        cx.quit();
        queue.restart();
        assert_eq!(
            snaps_after.len(),
            1,
            "late-ending restore must not open a second copy of the vault window"
        );
    }

    /// Restores `saved` late, after the link `req` was served, and returns the
    /// notes of the windows that are open then (#4548).
    fn i4548_notes_after_late_restore(
        cx: &mut gpui::TestAppContext,
        saved: UpdateRestart,
        req: LaunchIntent,
    ) -> Vec<String> {
        let state = tempfile::tempdir().unwrap();
        let state = state.path().join("state");
        let Instance::Primary(lock, rx) =
            connect_reserved(state.clone(), bare_intent(), None).unwrap()
        else {
            panic!("primary");
        };
        let queue = Queue::new(lock, rx);
        let release_restore = cx.update(|cx| {
            reader_startup_fixture::test_init(cx);
            reader_startup_fixture::install_open(cx);
            reader_startup_fixture::install_open_windows(state.clone(), cx);
            reader_startup_fixture::set_test_session_directory(state.clone(), cx);
            queue.clone().serve(cx, dispatch_request);
            let release = UpdateRestart::hold_next_restore(cx);
            saved.restore(state.clone(), cx);
            release
        });
        assert!(matches!(
            connect_reserved(state.clone(), req, None).unwrap(),
            Instance::Forwarded
        ));
        drain_timers(cx, 80);
        let before = cx.update(|cx| reader_startup_fixture::reader_snapshots(cx).len());
        assert_eq!(before, 1, "the link is served while restore still hangs");
        drop(release_restore);
        drain_timers(cx, 100);
        let mut notes: Vec<_> = cx.update(|cx| {
            let snaps = reader_startup_fixture::reader_snapshots(cx);
            snaps.into_iter().map(|snap| snap.current_rel).collect()
        });
        notes.sort();
        cx.quit();
        queue.restart();
        notes
    }

    #[gpui::test]
    fn i4548_late_restore_keeps_every_other_saved_file(cx: &mut gpui::TestAppContext) {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        quit_cancelled();
        cx.executor().allow_parking();
        let fixture = tempfile::tempdir().unwrap();
        let folder = fixture.path().canonicalize().unwrap();
        for note in ["A.md", "B.md"] {
            std::fs::write(folder.join(note), "# Note\n").unwrap();
        }
        // Two single files of one folder; the link opened the second.
        let mut req = bare_intent();
        req.vault = Some(folder.clone());
        req.note = Some("B.md".into());
        req.single_file = true;
        let saved = UpdateRestart::quick(folder.clone(), "A.md")
            .and(UpdateRestart::quick(folder.clone(), "B.md"));
        assert_eq!(
            i4548_notes_after_late_restore(cx, saved, req),
            ["A.md", "B.md"],
            "a link to one file must not drop the saved window of another"
        );
    }

    #[gpui::test]
    fn i4548_late_restore_keeps_a_second_window_of_the_vault(cx: &mut gpui::TestAppContext) {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        quit_cancelled();
        cx.executor().allow_parking();
        let fixture = tempfile::tempdir().unwrap();
        let vault = fixture.path().canonicalize().unwrap();
        std::fs::write(vault.join("A.md"), "# A\n").unwrap();
        let mut req = bare_intent();
        req.vault = Some(vault.clone());
        req.note = Some("A.md".into());
        let saved =
            UpdateRestart::without_note(vault.clone()).and(UpdateRestart::without_note(vault));
        assert_eq!(
            i4548_notes_after_late_restore(cx, saved, req).len(),
            2,
            "the link stands for one of the two saved windows, not for both"
        );
    }
}
