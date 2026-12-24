//! One desktop Reader process per application state directory. The lock is OS
//! owned (a crash releases it); the authenticated loopback endpoint only carries
//! open intents. Canonical path selection remains in `reader_open`.
use anyhow::Context as _;
use okilum_shell_kit::storage_failure;
use std::io::{BufRead, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Endpoint {
    /// The protocol of versions before the greeting: the launch speaks first.
    /// Descriptors of those owners have only this port.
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
            Ok(()) => {
                // Repeated, with its result, once this becomes the owner.
                let _ = mark(&lock, &directory);
                Some(lock)
            }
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

/// Tell later launches that a descriptor without a greeting, if one is still
/// here, is not this holder's: date the lock file after it. That needs no space.
/// Owners of older versions never change the lock file and write their descriptor
/// after taking the lock, so theirs is never the older of the two.
fn mark(lock: &std::fs::File, directory: &Path) -> std::io::Result<()> {
    let left = std::fs::metadata(directory.join(DESCRIPTOR))
        .and_then(|metadata| metadata.modified())
        .ok();
    // Whatever the clock says, and at the coarsest file times (FAT, 2 s).
    let after = left.and_then(|left| left.checked_add(Duration::from_secs(2)));
    let now = SystemTime::now();
    lock.set_modified(after.map_or(now, |after| after.max(now)))?;
    if left >= Some(lock.metadata()?.modified()?) {
        return Err(std::io::Error::other("The file system keeps no lock time"));
    }
    Ok(())
}

/// The endpoint of the process that holds the lock now. A newer owner proves
/// itself with its greeting; an older one is recognised by [`mark`]'s absence.
fn described(directory: &Path) -> anyhow::Result<Endpoint> {
    let mut file = std::fs::File::open(directory.join(DESCRIPTOR))?;
    let written = file.metadata()?.modified()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let endpoint: Endpoint = serde_json::from_slice(&bytes)?;
    if endpoint.greeting_port == 0 {
        let marked = std::fs::metadata(directory.join("reader-instance.lock"))?.modified()?;
        anyhow::ensure!(
            written >= marked,
            "The endpoint does not belong to the running Reader"
        );
    }
    Ok(endpoint)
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
    mark: impl FnOnce(&std::fs::File, &Path) -> std::io::Result<()>,
    publish: impl Fn(&Path, &[u8]) -> anyhow::Result<()> + Send + 'static,
    spawn_listener: impl Fn(Box<dyn FnOnce() + Send>) -> std::io::Result<()>,
) -> anyhow::Result<Instance> {
    let marked = mark(&lock, &directory);
    let mut owner = Ownership {
        stop: Arc::default(),
        retry: None,
        _lock: lock,
    };
    let local = (std::net::Ipv4Addr::LOCALHOST, 0);
    let older = TcpListener::bind(local)?;
    let greeting = TcpListener::bind(local)?;
    let endpoint = Endpoint {
        port: older.local_addr()?.port(),
        greeting_port: greeting.local_addr()?.port(),
        pid: std::process::id(),
        nonce: uuid::Uuid::new_v4().to_string(),
    };
    let descriptor = serde_json::to_vec(&endpoint)?;
    if let Err(error) = publish(&directory, &descriptor) {
        storage_failure::report(ENDPOINT, &error);
        diagnostic_error!("Cannot publish the Reader endpoint: {error:#}");
        // The one left by an earlier owner names a port and a process that may
        // belong to anyone now. Removal needs no space; should it fail too, the
        // missing greeting or the mark still stops a later launch.
        match std::fs::remove_file(directory.join(DESCRIPTOR)) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                marked.context("Cannot withdraw the endpoint of an earlier Reader")?;
            }
            _ => {}
        }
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
    // A launch of an older version waits for no greeting, so it has its own port.
    for (listener, greets) in [(greeting, true), (older, false)] {
        let (nonce, send) = (endpoint.nonce.clone(), send.clone());
        let stop = owner.stop.clone();
        spawn_listener(Box::new(move || {
            listen(listener, &nonce, greets, send, &stop)
        }))?;
    }
    Ok(Instance::Primary(owner, receive))
}

fn listen(
    listener: TcpListener,
    nonce: &str,
    greets: bool,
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
        if greets && stream.write_all(greeting(nonce).as_bytes()).is_err() {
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
        if request.nonce != nonce {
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
        Ok(()) => own(directory, lock, mark, publish_endpoint, |listen| {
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
                    let endpoint = described(&directory)?;
                    let greets = endpoint.greeting_port != 0;
                    let port = if greets {
                        endpoint.greeting_port
                    } else {
                        endpoint.port
                    };
                    let mut stream = TcpStream::connect_timeout(
                        &std::net::SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, port)),
                        Duration::from_millis(250),
                    )?;
                    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
                    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
                    // An earlier owner's port can belong to any program now.
                    // Send nothing before this peer is known to be the owner.
                    let proved = if greets {
                        let expected = greeting(&endpoint.nonce);
                        let mut greeted = vec![0; expected.len()];
                        stream.read_exact(&mut greeted)?;
                        greeted == expected.as_bytes()
                    } else {
                        // A successor may have taken the lock since.
                        described(&directory)?.nonce == endpoint.nonce
                    };
                    anyhow::ensure!(proved, "The endpoint does not belong to the running Reader");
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
            Self::with_descriptor(
                state,
                |port| serde_json::json!({ "port": port, "greeting_port": port }),
            )
        }

        fn with_descriptor(state: &Path, ports: impl Fn(u16) -> serde_json::Value) -> Self {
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
            let mut stale = ports(port);
            stale["pid"] = 1.into();
            stale["nonce"] = "earlier".into();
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

    /// The same for a descriptor of a version that knew no greeting.
    #[cfg(unix)]
    #[test]
    fn an_older_descriptor_left_under_a_newer_owner_gets_no_request() {
        use std::os::unix::fs::PermissionsExt as _;
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        drop(held_lock(&state));
        let foreign = Foreign::with_descriptor(&state, |port| serde_json::json!({ "port": port }));
        assert!(described(&state).is_ok(), "control: valid while unmarked");
        let mode = |mode| std::fs::Permissions::from_mode(mode);
        std::fs::set_permissions(&state, mode(0o555)).unwrap();
        let primary = connect_reserved(state.clone(), intent(), None);
        let second = connect_reserved(state.clone(), intent(), None);
        std::fs::set_permissions(&state, mode(0o755)).unwrap();
        assert!(matches!(primary, Ok(Instance::Primary(..))));
        assert!(
            state.join(DESCRIPTOR).exists(),
            "control: it could not be removed"
        );
        assert!(second.is_err());
        foreign.assert_heard_nothing_but_can_hear();
    }

    /// The reservation holds the lock before the owner is set up (Windows).
    #[test]
    fn an_older_descriptor_gets_no_request_during_a_reservation() {
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        drop(held_lock(&state));
        let foreign = Foreign::with_descriptor(&state, |port| serde_json::json!({ "port": port }));
        let reservation = StartupReservation::reserve(state.clone()).unwrap();
        assert!(reservation.allows_auto_apply(), "control: it has the lock");
        assert!(connect_reserved(state, intent(), None).is_err());
        foreign.assert_heard_nothing_but_can_hear();
    }

    /// Nothing tells later launches about the old descriptor: refuse the start.
    #[test]
    fn an_owner_that_can_neither_mark_nor_withdraw_does_not_start() {
        let start = |withdrawable: bool| {
            let fixture = tempfile::tempdir().unwrap();
            let state = fixture.path().join("state");
            let lock = held_lock(&state);
            let descriptor = state.join(DESCRIPTOR);
            if withdrawable {
                std::fs::write(&descriptor, "{}").unwrap();
            } else {
                // No platform removes a folder as a file.
                std::fs::create_dir(&descriptor).unwrap();
            }
            own(
                state,
                lock,
                |_, _| Err(std::io::ErrorKind::Unsupported.into()),
                |_, _| anyhow::bail!("injected failure"),
                |_| Ok(()),
            )
            .is_ok()
        };
        assert!(start(true));
        assert!(!start(false));
    }

    /// The app file was updated under a running app: its owner still speaks the
    /// protocol without a greeting, and gets the new version's launches.
    #[test]
    fn a_launch_hands_over_to_a_running_owner_of_an_older_version() {
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        // A newer version ran here before a rollback, and left its mark.
        drop(connect_reserved(state.clone(), intent(), None).unwrap());
        std::thread::sleep(Duration::from_millis(50));

        let _older = held_lock(&state);
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        let descriptor = serde_json::json!({
            "port": listener.local_addr().unwrap().port(), "pid": 1, "nonce": "older"
        });
        publish_endpoint(&state, descriptor.to_string().as_bytes()).unwrap();
        // As that version answers: read the line, then acknowledge.
        let answered = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut line = String::new();
            std::io::BufReader::new(&mut stream)
                .read_line(&mut line)
                .unwrap();
            stream.write_all(b"OK\n").unwrap();
            line
        });
        let mut link = intent();
        link.link = Some("okilum://open?note=a".into());
        let started = Instant::now();
        assert!(matches!(
            connect_reserved(state, link, None).unwrap(),
            Instance::Forwarded
        ));
        assert!(started.elapsed() < Duration::from_secs(1), "added wait");
        let request: Request = serde_json::from_str(&answered.join().unwrap()).unwrap();
        assert_eq!(request.nonce, "older");
        assert_eq!(request.link.as_deref(), Some("okilum://open?note=a"));
    }

    /// A rollback, or an older copy: that version sends first, to `port`.
    #[test]
    fn a_launch_of_an_older_version_hands_over_to_this_owner() {
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let Ok(Instance::Primary(_owner, requests)) =
            connect_reserved(state.clone(), intent(), None)
        else {
            panic!("primary expected");
        };
        let endpoint = described(&state).unwrap();
        let address = (std::net::Ipv4Addr::LOCALHOST, endpoint.port);
        let mut stream = TcpStream::connect(address).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let request = serde_json::json!({
            "nonce": endpoint.nonce, "use_html": false, "copy_source": false,
            "jump": false, "link": "okilum://open?note=a"
        });
        writeln!(stream, "{request}").unwrap();
        let mut ack = [0; 3];
        stream.read_exact(&mut ack).unwrap();
        assert_eq!(&ack, b"OK\n");
        assert_eq!(
            requests.try_recv().unwrap().link.as_deref(),
            Some("okilum://open?note=a")
        );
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
        let refused = own(state.clone(), lock, mark, publish, |_| {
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
