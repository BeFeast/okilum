//! One desktop Reader process per application state directory. The lock is OS
//! owned (a crash releases it); the authenticated loopback endpoint only carries
//! open intents. Canonical path selection remains in `reader_open`.
use okilum_shell_kit::storage_failure;
use std::io::{BufRead, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Endpoint {
    /// Older launches send their request here without a check, so newer owners
    /// give them no port. Descriptors of older owners have only this one.
    pub port: u16,
    /// The owner greets every connection to this port first; see `greeting`.
    #[serde(default)]
    pub greeting_port: u16,
    pub pid: u32,
    pub nonce: String,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Request {
    pub nonce: String,
    pub vault: Option<PathBuf>,
    pub path: Option<PathBuf>,
    pub note: Option<String>,
    pub index_dir: Option<PathBuf>,
    pub session_directory: Option<PathBuf>,
    pub query: Option<String>,
    pub use_html: bool,
    pub copy_source: bool,
    pub jump: bool,
    /// An external `okilum:` link (#1049); older senders omit it.
    #[serde(default)]
    pub link: Option<String>,
    /// Open `path` as a standalone single-file window even inside an open vault (#3264).
    #[serde(default)]
    pub single_file: bool,
    #[serde(default)]
    pub new_draft: Option<uuid::Uuid>,
    #[serde(default)]
    pub draft_activation_token: Option<String>,
}

/// Forwarded launch intent extracted from the CLI options without depending on `Opts`.
pub struct LaunchIntent {
    pub vault: Option<PathBuf>,
    pub open_path: Option<PathBuf>,
    pub note: Option<String>,
    pub index_dir: Option<PathBuf>,
    pub query: Option<String>,
    pub use_html: bool,
    pub copy_source: bool,
    pub jump: bool,
    pub link: Option<String>,
    pub single_file: bool,
    pub new_draft: bool,
}

pub enum Instance {
    Primary(Ownership, async_channel::Receiver<Request>),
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
pub struct StartupReservation {
    directory: PathBuf,
    lock: Option<std::fs::File>,
}

impl StartupReservation {
    #[cfg(any(windows, test, feature = "test-support"))]
    pub fn reserve(directory: PathBuf) -> anyhow::Result<Self> {
        let lock = open_lock(&directory)?;
        let lock = match lock.try_lock() {
            Ok(()) => Some(lock),
            Err(std::fs::TryLockError::WouldBlock) => None,
            Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
        };
        Ok(Self { directory, lock })
    }

    #[cfg(any(windows, test, feature = "test-support"))]
    pub fn allows_auto_apply(&self) -> bool {
        self.lock.is_some()
    }
}

pub fn open_lock(directory: &Path) -> anyhow::Result<std::fs::File> {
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

const DESCRIPTOR: &str = "reader-instance.json";
/// This writer's name in the shared unsaved-state notice.
const ENDPOINT: &str = "endpoint";
const ENDPOINT_RETRY: Duration = Duration::from_secs(2);
const HANDOFF_PATIENCE: Duration = Duration::from_secs(3);

/// Windows byte-range locks prohibit other processes from reading the locked
/// file, so the endpoint is published separately, and atomically.
fn publish_endpoint(directory: &Path, descriptor: &[u8]) -> anyhow::Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    file.write_all(descriptor)?;
    file.persist(directory.join(DESCRIPTOR))?;
    Ok(())
}

#[derive(Default)]
struct Stop {
    stopped: Mutex<bool>,
    wake: Condvar,
}

impl Stop {
    fn lock(&self) -> MutexGuard<'_, bool> {
        self.stopped.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Wait for `patience`, or less when stopped. Returns whether it is stopped.
    fn wait(&self, patience: Duration) -> bool {
        let waited = self
            .wake
            .wait_timeout_while(self.lock(), patience, |stopped| !*stopped);
        *waited.unwrap_or_else(|e| e.into_inner()).0
    }
}

/// This process is the one Reader of its state directory. Dropping it first ends
/// all that writes or answers for the owner, and only then releases the lock, so
/// nothing of this owner can reach a successor's endpoint.
pub struct Ownership {
    stop: Arc<Stop>,
    retry: Option<std::thread::JoinHandle<()>>,
    _lock: std::fs::File,
}

impl Drop for Ownership {
    fn drop(&mut self) {
        *self.stop.lock() = true;
        self.stop.wake.notify_all();
        if let Some(retry) = self.retry.take() {
            let _ = retry.join();
        }
    }
}

/// What the owner says first on every connection. Only the process that wrote
/// the descriptor's nonce, and still holds the lock, can say it.
fn greeting(nonce: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(format!("okilum-reader-endpoint\n{nonce}"));
    format!("{digest:x}\n")
}

/// Set up the holder of `lock`. The lock is the instance check. The endpoint only
/// lets a later launch hand over its request, so a disk that refuses it does not
/// stop this one (#4232); it is published once writing works.
fn own(
    directory: PathBuf,
    lock: std::fs::File,
    publish: impl Fn(&Path, &[u8]) -> anyhow::Result<()> + Send + 'static,
    spawn_listener: impl FnOnce(Box<dyn FnOnce() + Send>) -> std::io::Result<()>,
) -> anyhow::Result<Instance> {
    let mut owner = Ownership {
        stop: Arc::default(),
        retry: None,
        _lock: lock,
    };
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))?;
    let endpoint = Endpoint {
        port: 0,
        greeting_port: listener.local_addr()?.port(),
        pid: std::process::id(),
        nonce: uuid::Uuid::new_v4().to_string(),
    };
    let descriptor = serde_json::to_vec(&endpoint)?;
    if let Err(error) = publish(&directory, &descriptor) {
        storage_failure::report(ENDPOINT, &error);
        diagnostic_error!("Cannot publish the Reader endpoint: {error:#}");
        // The one left by an earlier owner names a port and a process that may
        // belong to anyone now. Removal needs no space; should it fail too, the
        // missing greeting still stops a later launch.
        let _ = std::fs::remove_file(directory.join(DESCRIPTOR));
        let stop = owner.stop.clone();
        let retry = move || {
            while !stop.wait(ENDPOINT_RETRY) {
                if publish(&directory, &descriptor).is_ok() {
                    storage_failure::saved(ENDPOINT);
                    break;
                }
            }
        };
        owner.retry = Some(
            std::thread::Builder::new()
                .name("reader-endpoint-retry".into())
                .spawn(retry)?,
        );
    }
    let (send, receive) = async_channel::unbounded();
    let stop = owner.stop.clone();
    spawn_listener(Box::new(move || listen(listener, endpoint, send, &stop)))?;
    Ok(Instance::Primary(owner, receive))
}

fn listen(
    listener: TcpListener,
    endpoint: Endpoint,
    send: async_channel::Sender<Request>,
    stop: &Stop,
) {
    let mut delivered_drafts = std::collections::VecDeque::new();
    for connection in listener.incoming() {
        let Ok(mut stream) = connection else {
            break;
        };
        if *stop.lock() {
            break;
        }
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
        if stream
            .write_all(greeting(&endpoint.nonce).as_bytes())
            .is_err()
        {
            continue;
        }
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
        // Held until acknowledged: the lock is not released in between.
        let stopped = stop.lock();
        if *stopped {
            break;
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
}

pub fn connect_reserved(
    directory: PathBuf,
    intent: LaunchIntent,
    reservation: Option<StartupReservation>,
) -> anyhow::Result<Instance> {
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
        Ok(()) => own(directory, lock, publish_endpoint, |listen| {
            std::thread::Builder::new()
                .name("reader-open-intents".into())
                .spawn(listen)
                .map(drop)
        }),
        Err(std::fs::TryLockError::WouldBlock) => {
            let cwd = std::env::current_dir()?;
            // The owner may still be writing its endpoint immediately after
            // winning the lock. Retry only that handoff; never start a duplicate.
            let mut last = anyhow::anyhow!("The existing Reader is not responding");
            let new_draft = intent.new_draft.then(uuid::Uuid::new_v4);
            let started = Instant::now();
            for _ in 0..20 {
                let result = (|| -> anyhow::Result<()> {
                    let endpoint: Endpoint =
                        serde_json::from_slice(&std::fs::read(directory.join(DESCRIPTOR))?)?;
                    anyhow::ensure!(
                        endpoint.greeting_port != 0,
                        "The running Reader is an older version"
                    );
                    let mut stream = TcpStream::connect_timeout(
                        &std::net::SocketAddr::from((
                            std::net::Ipv4Addr::LOCALHOST,
                            endpoint.greeting_port,
                        )),
                        Duration::from_millis(250),
                    )?;
                    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
                    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
                    // An earlier owner's port can belong to any program now.
                    // Send nothing before this peer has proved itself.
                    let expected = greeting(&endpoint.nonce);
                    let mut greeted = vec![0; expected.len()];
                    stream.read_exact(&mut greeted)?;
                    anyhow::ensure!(
                        greeted == expected.as_bytes(),
                        "The endpoint does not belong to the running Reader"
                    );
                    #[cfg(windows)]
                    unsafe {
                        windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(
                            endpoint.pid,
                        );
                    }
                    let request = Request {
                        nonce: endpoint.nonce,
                        vault: absolute(&intent.vault, &cwd),
                        path: absolute(&intent.open_path, &cwd),
                        note: intent.note.clone(),
                        index_dir: absolute(&intent.index_dir, &cwd),
                        session_directory: Some(directory.clone()),
                        query: intent.query.clone(),
                        use_html: intent.use_html,
                        copy_source: intent.copy_source,
                        jump: intent.jump,
                        link: intent.link.clone(),
                        single_file: intent.single_file,
                        new_draft,
                        draft_activation_token: intent
                            .new_draft
                            .then(|| std::env::var("XDG_ACTIVATION_TOKEN").ok())
                            .flatten(),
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
                if started.elapsed() > HANDOFF_PATIENCE {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(last.context("Cannot contact the already running Reader"))
        }
        Err(std::fs::TryLockError::Error(error)) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn intent() -> LaunchIntent {
        LaunchIntent {
            vault: Some("private vault".into()),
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
        }
    }

    fn held_lock(state: &Path) -> std::fs::File {
        let lock = open_lock(state).unwrap();
        lock.try_lock().unwrap();
        lock
    }

    /// Another program on the port an earlier owner published. Counts its
    /// connections and keeps every byte it is sent.
    struct Foreign {
        port: u16,
        heard: Arc<Mutex<(usize, Vec<u8>)>>,
    }

    impl Foreign {
        fn start(state: &Path) -> Self {
            let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
            let port = listener.local_addr().unwrap().port();
            let heard = Arc::<Mutex<(usize, Vec<u8>)>>::default();
            let log = heard.clone();
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let mut stream = stream.unwrap();
                    stream
                        .set_read_timeout(Some(Duration::from_millis(200)))
                        .unwrap();
                    let mut bytes = Vec::new();
                    let _ = stream.read_to_end(&mut bytes);
                    let mut log = log.lock().unwrap();
                    log.0 += 1;
                    log.1.extend(bytes);
                }
            });
            let foreign = Self { port, heard };
            // Valid for launches of every version.
            let stale = serde_json::json!({
                "port": port, "greeting_port": port, "pid": 1, "nonce": "earlier"
            });
            std::fs::create_dir_all(state).unwrap();
            std::fs::write(state.join("reader-instance.json"), stale.to_string()).unwrap();
            foreign
        }

        /// Control: this listener does record what a launch would send.
        fn assert_heard_nothing_but_can_hear(&self) {
            assert_eq!(
                String::from_utf8_lossy(&self.heard.lock().unwrap().1),
                "",
                "a request went to a foreign program"
            );
            let address = (std::net::Ipv4Addr::LOCALHOST, self.port);
            TcpStream::connect(address)
                .unwrap()
                .write_all(b"heard")
                .unwrap();
            let deadline = Instant::now() + Duration::from_secs(10);
            while self.heard.lock().unwrap().1 != b"heard" {
                assert!(Instant::now() < deadline, "the listener records nothing");
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_full_disk_never_sends_a_launch_to_an_earlier_owners_port() {
        use crate::full_disk::{directory, in_child, FullDisk};
        if !in_child(
            "reader_instance::tests::a_full_disk_never_sends_a_launch_to_an_earlier_owners_port",
        ) {
            return;
        }
        let fixture = directory();
        let state = fixture.path().join("state");
        let foreign = Foreign::start(&state);
        drop(open_lock(&state).unwrap());
        let disk = FullDisk::fill();
        let primary = connect_reserved(state.clone(), intent(), None).unwrap();
        assert!(matches!(primary, Instance::Primary(..)));
        assert!(connect_reserved(state.clone(), intent(), None).is_err());
        foreign.assert_heard_nothing_but_can_hear();
        disk.free();
    }

    /// The descriptor can be neither replaced nor removed.
    #[cfg(unix)]
    #[test]
    fn a_descriptor_that_stays_behind_gets_no_request_either() {
        use std::os::unix::fs::PermissionsExt as _;
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let foreign = Foreign::start(&state);
        drop(open_lock(&state).unwrap());
        let mode = |mode| std::fs::Permissions::from_mode(mode);
        std::fs::set_permissions(&state, mode(0o555)).unwrap();
        let primary = connect_reserved(state.clone(), intent(), None);
        let second = connect_reserved(state.clone(), intent(), None);
        std::fs::set_permissions(&state, mode(0o755)).unwrap();
        assert!(matches!(primary, Ok(Instance::Primary(..))));
        assert!(second.is_err());
        assert!(
            foreign.heard.lock().unwrap().0 > 0,
            "control: the stale descriptor was still there and was tried"
        );
        foreign.assert_heard_nothing_but_can_hear();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_retry_ends_with_its_owner_and_leaves_the_successors_endpoint() {
        use crate::full_disk::{directory, in_child, FullDisk};
        if !in_child(
            "reader_instance::tests::a_retry_ends_with_its_owner_and_leaves_the_successors_endpoint",
        ) {
            return;
        }
        let fixture = directory();
        let state = fixture.path().join("state");
        drop(open_lock(&state).unwrap());
        let disk = FullDisk::fill();
        let Ok(Instance::Primary(first, _first_requests)) =
            connect_reserved(state.clone(), intent(), None)
        else {
            panic!("a full disk stopped the start");
        };
        disk.free();
        let quit = Instant::now();
        drop(first);
        assert!(quit.elapsed() < Duration::from_secs(1), "quit was delayed");
        let Ok(Instance::Primary(_second, requests)) =
            connect_reserved(state.clone(), intent(), None)
        else {
            panic!("the lock was not released");
        };
        let descriptor = std::fs::read(state.join("reader-instance.json")).unwrap();
        std::thread::sleep(ENDPOINT_RETRY + Duration::from_millis(500));
        assert_eq!(
            std::fs::read(state.join("reader-instance.json")).unwrap(),
            descriptor,
            "the earlier owner overwrote its successor"
        );
        assert!(matches!(
            connect_reserved(state, intent(), None).unwrap(),
            Instance::Forwarded
        ));
        requests.try_recv().unwrap();
    }

    #[test]
    fn a_listener_that_cannot_start_leaves_no_retry_behind() {
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let lock = held_lock(&state);
        let working = Arc::new(AtomicBool::new(false));
        let writes = working.clone();
        let publish = move |directory: &Path, descriptor: &[u8]| {
            anyhow::ensure!(writes.load(Ordering::SeqCst), "injected failure");
            publish_endpoint(directory, descriptor)
        };
        let refused = own(state.clone(), lock, publish, |_| {
            Err(std::io::ErrorKind::OutOfMemory.into())
        });
        assert!(refused.is_err());
        working.store(true, Ordering::SeqCst);
        // Released at once, and nothing is written after that.
        let _successor = held_lock(&state);
        std::thread::sleep(ENDPOINT_RETRY + Duration::from_millis(500));
        assert!(!state.join("reader-instance.json").exists());
    }

    #[test]
    fn a_connection_to_an_owner_that_quit_is_not_greeted() {
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let Ok(Instance::Primary(owner, _requests)) =
            connect_reserved(state.clone(), intent(), None)
        else {
            panic!("primary expected");
        };
        drop(owner);
        let _successor = held_lock(&state);
        assert!(connect_reserved(state, intent(), None).is_err());
    }
}
