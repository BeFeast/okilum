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
