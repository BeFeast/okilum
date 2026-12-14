//! One desktop Reader process per application state directory. The lock is OS
//! owned (a crash releases it); the authenticated loopback endpoint only carries
//! open intents. Canonical path selection remains in reader_open.
use super::*;
#[cfg(test)]
use okilum_shell_platform::reader_instance::Endpoint;
pub(crate) use okilum_shell_platform::reader_instance::{
    Instance, LaunchIntent, Request, StartupReservation,
};
#[cfg(test)]
use std::io::{Read, Write};
#[cfg(test)]
use std::net::TcpStream;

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
    okilum_shell_platform::reader_instance::connect_reserved(
        directory,
        LaunchIntent {
            vault: opts.vault.clone(),
            open_path: opts.open_path.clone(),
            note: opts.note.clone(),
            index_dir: opts.index_dir.clone(),
            query: opts.query.clone(),
            use_html: opts.use_html,
            copy_source: opts.copy_source,
            jump: opts.jump,
            link: opts.link.clone(),
            single_file: opts.single_file,
            new_draft: opts.new_draft,
        },
        reservation,
    )
}

pub(crate) fn receive(receiver: async_channel::Receiver<Request>, cx: &mut App) {
    cx.spawn(async move |cx| {
        while let Ok(request) = receiver.recv().await {
            cx.update(|cx| {
                if request.new_draft.is_some() {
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
                            ..Default::default()
                        },
                        cx,
                    ) {
                        diagnostic_error!("Cannot open requested document: {error:#}");
                    }
                } else {
                    cx.activate(true);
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
