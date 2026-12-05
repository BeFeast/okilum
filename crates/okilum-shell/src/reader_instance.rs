//! One desktop Reader process per application state directory. The lock is OS
//! owned (a crash releases it); the authenticated loopback endpoint only carries
//! open intents. Canonical path selection remains in reader_open.
use super::*;
use std::io::{BufRead, Read, Write};
use std::net::{TcpListener, TcpStream};

#[derive(serde::Serialize, serde::Deserialize)]
struct Endpoint {
    port: u16,
    pid: u32,
    nonce: String,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct Request {
    nonce: String,
    vault: Option<PathBuf>,
    path: Option<PathBuf>,
    note: Option<String>,
    index_dir: Option<PathBuf>,
    session_directory: Option<PathBuf>,
    query: Option<String>,
    use_html: bool,
    copy_source: bool,
    jump: bool,
    /// An external `okilum:` link (#1049); older senders omit it.
    #[serde(default)]
    link: Option<String>,
    /// Open `path` as a standalone single-file window even inside an open vault (#3264).
    #[serde(default)]
    single_file: bool,
    #[serde(default)]
    new_draft: Option<uuid::Uuid>,
    #[serde(default)]
    draft_activation_token: Option<String>,
    #[serde(default)]
    background: bool,
}

pub(crate) enum Instance {
    Primary(std::fs::File, async_channel::Receiver<Request>),
    Forwarded,
}

fn absolute(path: &Option<PathBuf>, cwd: &Path) -> Option<PathBuf> {
    path.as_ref().map(|path| {
        if path.is_absolute() {
            path.clone()
        } else {
            cwd.join(path)
        }
    })
}

/// Held across Velopack startup and transferred into the normal instance lock.
/// A probe followed by unlock would allow another launch to become primary
/// between the updater decision and IPC setup.
pub(crate) struct StartupReservation {
    directory: PathBuf,
    lock: Option<std::fs::File>,
}

impl StartupReservation {
    #[cfg(any(windows, test))]
    pub(crate) fn reserve(directory: PathBuf) -> anyhow::Result<Self> {
        let lock = open_lock(&directory)?;
        let lock = match lock.try_lock() {
            Ok(()) => Some(lock),
            Err(std::fs::TryLockError::WouldBlock) => None,
            Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
        };
        Ok(Self { directory, lock })
    }

    #[cfg(any(windows, test))]
    pub(crate) fn allows_auto_apply(&self) -> bool {
        self.lock.is_some()
    }
}

/// Parse only to choose the same IPC profile as the later normal launch. Fast
/// Velopack hooks and non-Reader commands still reach the SDK, without auto-apply.
#[cfg(windows)]
pub(crate) fn reserve_windows_launch() -> Option<StartupReservation> {
    let Ok(reader_open::Command::Launch(opts)) =
        reader_open::parse_args(std::env::args_os().skip(1), Opts::default())
    else {
        return None;
    };
    if opts.brain_endpoint.is_some() || opts.managed_workspace {
        return None;
    }
    let result = (|| {
        let directory = opts
            .session_directory
            .map(Ok)
            .unwrap_or_else(reader_history::state_directory)?;
        StartupReservation::reserve(directory)
    })();
    match result {
        Ok(reservation) => Some(reservation),
        Err(error) => {
            diagnostic_error!("Cannot reserve Reader startup; auto-apply disabled: {error:#}");
            None
        }
    }
}

fn open_lock(directory: &Path) -> anyhow::Result<std::fs::File> {
    std::fs::create_dir_all(directory)?;
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    Ok(options.open(directory.join("reader-instance.lock"))?)
}

#[cfg(any(not(windows), test))]
pub(crate) fn connect(opts: &Opts) -> anyhow::Result<Instance> {
    connect_reserved(opts, None)
}

pub(crate) fn connect_reserved(
    opts: &Opts,
    reservation: Option<StartupReservation>,
) -> anyhow::Result<Instance> {
    let directory = opts
        .session_directory
        .clone()
        .map(Ok)
        .unwrap_or_else(reader_history::state_directory)?;
    let reserved = match reservation {
        Some(reservation) => {
            anyhow::ensure!(
                reservation.directory == directory,
                "Reader startup profile changed"
            );
            reservation.lock
        }
        None => None,
    };
    let (lock, already_held) = match reserved {
        Some(lock) => (lock, true),
        None => (open_lock(&directory)?, false),
    };
    let ownership = if already_held {
        Ok(())
    } else {
        lock.try_lock()
    };
    match ownership {
        Ok(()) => {
            let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))?;
            let endpoint = Endpoint {
                port: listener.local_addr()?.port(),
                pid: std::process::id(),
                nonce: uuid::Uuid::new_v4().to_string(),
            };
            // Windows byte-range locks prohibit other processes from reading
            // the locked file. Publish the endpoint separately and atomically.
            let mut descriptor = tempfile::NamedTempFile::new_in(&directory)?;
            serde_json::to_writer(&mut descriptor, &endpoint)?;
            descriptor.flush()?;
            descriptor.persist(directory.join("reader-instance.json"))?;
            let (send, receive) = async_channel::unbounded();
            std::thread::Builder::new()
                .name("reader-open-intents".into())
                .spawn(move || {
                    let mut delivered_drafts = std::collections::VecDeque::new();
                    for connection in listener.incoming() {
                        let Ok(mut stream) = connection else {
                            break;
                        };
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                        let mut line = String::new();
                        if std::io::BufReader::new((&mut stream).take(65536))
                            .read_line(&mut line)
                            .is_err()
                        {
                            continue;
                        }
                        let Ok(request) = serde_json::from_str::<Request>(&line) else {
                            continue;
                        };
                        if request.nonce != endpoint.nonce {
                            continue;
                        }
                        let draft = request.new_draft;
                        // If the first acknowledgement was lost, retrying this
                        // request must not allocate a second scratch draft.
                        if !draft.is_some_and(|id| delivered_drafts.contains(&id)) {
                            if send.try_send(request).is_err() {
                                break;
                            }
                            if let Some(id) = draft {
                                if delivered_drafts.len() == 128 {
                                    delivered_drafts.pop_front();
                                }
                                delivered_drafts.push_back(id);
                            }
                        }
                        let _ = stream.write_all(b"OK\n");
                    }
                })?;
            Ok(Instance::Primary(lock, receive))
        }
        Err(std::fs::TryLockError::WouldBlock) if quiet_background_start(opts) => {
            // A Sprint background start (#3585) asks for nothing. The lock
            // owner may predate the `background` field: it drops the unknown
            // field and treats an empty request as a user reopen that
            // activates the app. Exit without contacting it.
            Ok(Instance::Forwarded)
        }
        Err(std::fs::TryLockError::WouldBlock) => {
            let cwd = std::env::current_dir()?;
            // The owner may still be writing its endpoint immediately after
            // winning the lock. Retry only that handoff; never start a duplicate.
            let mut last = anyhow::anyhow!("The existing Reader is not responding");
            let new_draft = opts.new_draft.then(uuid::Uuid::new_v4);
            for _ in 0..20 {
                let result = (|| -> anyhow::Result<()> {
                    let endpoint: Endpoint = serde_json::from_slice(&std::fs::read(
                        directory.join("reader-instance.json"),
                    )?)?;
                    #[cfg(windows)]
                    if !opts.background_launch {
                        unsafe {
                            windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(
                                endpoint.pid,
                            );
                        }
                    }
                    let mut stream = TcpStream::connect_timeout(
                        &std::net::SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, endpoint.port)),
                        Duration::from_millis(250),
                    )?;
                    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
                    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
                    let request = Request {
                        nonce: endpoint.nonce,
                        vault: absolute(&opts.vault, &cwd),
                        path: absolute(&opts.open_path, &cwd),
                        note: opts.note.clone(),
                        index_dir: absolute(&opts.index_dir, &cwd),
                        session_directory: Some(directory.clone()),
                        query: opts.query.clone(),
                        use_html: opts.use_html,
                        copy_source: opts.copy_source,
                        jump: opts.jump,
                        link: opts.link.clone(),
                        single_file: opts.single_file,
                        new_draft,
                        draft_activation_token: opts
                            .new_draft
                            .then(|| std::env::var("XDG_ACTIVATION_TOKEN").ok())
                            .flatten(),
                        background: opts.background_launch,
                    };
                    serde_json::to_writer(&mut stream, &request)?;
                    stream.write_all(b"\n")?;
                    let mut ack = [0; 3];
                    stream.read_exact(&mut ack)?;
                    anyhow::ensure!(&ack == b"OK\n", "Reader rejected the open request");
                    Ok(())
                })();
                match result {
                    Ok(()) => return Ok(Instance::Forwarded),
                    Err(error) => last = error,
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(last.context("Cannot contact the already running Reader"))
        }
        Err(std::fs::TryLockError::Error(error)) => Err(error.into()),
    }
}

/// A background start that carries no open target has nothing to hand to an
/// existing instance.
fn quiet_background_start(opts: &Opts) -> bool {
    opts.background_launch
        && !opts.new_draft
        && opts.link.is_none()
        && opts.vault.is_none()
        && opts.open_path.is_none()
}

pub(crate) fn receive(receiver: async_channel::Receiver<Request>, cx: &mut App) {
    cx.spawn(async move |cx| {
        while let Ok(request) = receiver.recv().await {
            cx.update(|cx| {
                if request.new_draft.is_some() {
                    window_state::leave_background_launch(cx);
                    reader_startup::open_new_draft(
                        Opts {
                            session_directory: request.session_directory,
                            draft_activation_token: request.draft_activation_token,
                            ..Default::default()
                        },
                        cx,
                    );
                } else if let Some(link) = &request.link {
                    reader_open::open_deep_link(link, cx);
                } else if request.vault.is_some() || request.path.is_some() {
                    if !request.background {
                        window_state::leave_background_launch(cx);
                    }
                    if let Err(error) = reader_open::open_window(
                        Opts {
                            vault: request.vault,
                            open_path: request.path,
                            note: request.note,
                            index_dir: request.index_dir,
                            session_directory: request.session_directory,
                            query: request.query,
                            use_html: request.use_html,
                            copy_source: request.copy_source,
                            jump: request.jump,
                            single_file: request.single_file,
                            prefer_quick_viewer: request.single_file,
                            background_launch: request.background,
                            ..Default::default()
                        },
                        cx,
                    ) {
                        diagnostic_error!("Cannot open requested document: {error:#}");
                    }
                } else if !request.background {
                    if !window_state::leave_background_launch(cx) {
                        window_state::activate_app(cx);
                    }
                    if let Some(window) =
                        cx.active_window().or_else(|| cx.windows().first().copied())
                    {
                        let _ = window.update(cx, |_, window, _| window.activate_window());
                    }
                }
            });
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    struct PrimaryFixture {
        _lock: std::fs::File,
        requests: async_channel::Receiver<Request>,
        endpoint: Endpoint,
    }

    impl PrimaryFixture {
        fn start(opts: &Opts, reservation: Option<StartupReservation>) -> Self {
            let Instance::Primary(lock, requests) = connect_reserved(opts, reservation).unwrap()
            else {
                panic!("fixture must own its listener");
            };
            let directory = opts.session_directory.as_ref().unwrap();
            let endpoint = serde_json::from_slice(
                &std::fs::read(directory.join("reader-instance.json")).unwrap(),
            )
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

    #[test]
    fn targetless_background_start_never_contacts_the_lock_owner() {
        // r4 #1: an owner that predates the `background` field reads an empty
        // request as a user reopen and activates. The background secondary
        // must not send one; the owner here records whatever arrives.
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let primary = PrimaryFixture::start(
            &Opts {
                session_directory: Some(state.clone()),
                ..Default::default()
            },
            None,
        );
        let background = Opts {
            session_directory: Some(state.clone()),
            background_launch: true,
            ..Default::default()
        };
        assert!(matches!(connect(&background).unwrap(), Instance::Forwarded));
        assert!(
            primary.requests.try_recv().is_err(),
            "a background start sent the lock owner a request"
        );
        // Positive control: the same targetless launch in the foreground is a
        // user reopen and does reach the owner.
        let foreground = Opts {
            session_directory: Some(state),
            ..Default::default()
        };
        assert!(matches!(connect(&foreground).unwrap(), Instance::Forwarded));
        let request = primary.requests.try_recv().unwrap();
        assert!(!request.background);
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
}
