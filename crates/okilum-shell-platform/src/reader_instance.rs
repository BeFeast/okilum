//! One desktop Reader process per application state directory. The lock is OS
//! owned (a crash releases it); the authenticated loopback endpoint only carries
//! open intents. Canonical path selection remains in `reader_open`.
use anyhow::Context as _;
use std::io::{BufRead, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

#[path = "reader_instance/admission.rs"]
mod admission;
#[path = "reader_instance/handover.rs"]
mod handover;
pub use admission::{announce_update, quit, quit_for_update, serve, withdraw_update, Admission};
use admission::{Outcome, Ticket};

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Endpoint {
    pub port: u16,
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
    /// The same for every try of one launch, so a retry after a lost
    /// acknowledgement opens nothing twice. Older senders omit it.
    #[serde(default)]
    pub id: Option<uuid::Uuid>,
    #[serde(skip)]
    ticket: Option<Ticket>,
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
/// How long one try waits for the owner's answer. The owner gives up on a busy
/// UI thread earlier (`admission::TAKE`), so it never takes a request late.
const ANSWER: Duration = Duration::from_secs(2);
/// How long a launch waits for an owner that takes no requests: one that saves,
/// quits or is stuck. A quit normally ends within its 5 s limit after the saves.
const OWNER_WAIT: Duration = Duration::from_secs(30);
/// Tries to reach an owner that has published no endpoint yet.
const ENDPOINT_TRIES: usize = 20;

/// Holds the instance lock. A retry of a refused endpoint has ended before the
/// lock is released, so it cannot overwrite a successor's.
pub struct Ownership {
    retry: Option<(mpsc::Sender<()>, std::thread::JoinHandle<()>)>,
    admission: Arc<Admission>,
    _lock: std::fs::File,
}

impl Ownership {
    /// Hand this to [`serve`] with the requests.
    pub fn admission(&self) -> Arc<Admission> {
        self.admission.clone()
    }
}

impl Drop for Ownership {
    fn drop(&mut self) {
        if let Some((running, retry)) = self.retry.take() {
            drop(running);
            let _ = retry.join();
        }
    }
}

/// Windows byte-range locks prohibit other processes from reading the locked
/// file. Publish the endpoint separately and atomically.
fn publish(directory: &Path, descriptor: &[u8]) -> anyhow::Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    file.write_all(descriptor)?;
    file.persist(directory.join(DESCRIPTOR))?;
    Ok(())
}

/// A running owner has its own descriptor on disk, or none: an earlier owner's
/// names a port that any program can have now. Removal needs no free space, so
/// a full disk does not stop the start (#4232). Returns whether to try again.
fn publish_or_withdraw(directory: &Path, descriptor: &[u8]) -> anyhow::Result<bool> {
    let Err(error) = publish(directory, descriptor) else {
        return Ok(false);
    };
    match std::fs::remove_file(directory.join(DESCRIPTOR)) {
        Err(left) if left.kind() != std::io::ErrorKind::NotFound => {
            Err(error.context("Cannot replace the endpoint of an earlier Reader"))
        }
        _ => {
            okilum_shell_kit::storage_failure::report(ENDPOINT, &error);
            diagnostic_error!("Cannot publish the Reader endpoint: {error:#}");
            Ok(true)
        }
    }
}

pub fn connect_reserved(
    directory: PathBuf,
    intent: LaunchIntent,
    reservation: Option<StartupReservation>,
) -> anyhow::Result<Instance> {
    connect_within(directory, intent, reservation, OWNER_WAIT)
}

fn connect_within(
    directory: PathBuf,
    intent: LaunchIntent,
    reservation: Option<StartupReservation>,
    owner_wait: Duration,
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
    let lock = match reserved {
        Some(lock) => return own(directory, lock),
        None => open_lock(&directory)?,
    };
    match lock.try_lock() {
        Ok(()) => return own(directory, lock),
        Err(std::fs::TryLockError::WouldBlock) => {}
        Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
    }
    let mut request = intent.request(&directory)?;
    let started = Instant::now();
    let mut tries = 0;
    // The owner answered the connection, but did not take the request.
    let mut refused = false;
    loop {
        let error = match forward(&directory, &mut request) {
            Attempt::Taken => return Ok(Instance::Forwarded),
            Attempt::Refused(error) => {
                refused = true;
                error
            }
            Attempt::Unreachable(error) => error,
        };
        tries += 1;
        std::thread::sleep(Duration::from_millis(50));
        match lock.try_lock() {
            // The update helper starts the new version now, and that one must
            // own the lock: were this older process the owner, the new version
            // would hand over to it and the helper would undo the update.
            Ok(()) if refused && handover::update_announced(&directory) => {
                handover::leave(&directory, &request).context(
                    "Okilum is restarting to update, so nothing was opened. \
                     Open it again when Okilum is back",
                )?;
                return Ok(Instance::Forwarded);
            }
            Ok(()) => return own(directory, lock),
            Err(std::fs::TryLockError::WouldBlock) => {}
            Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
        }
        if refused {
            if started.elapsed() >= owner_wait {
                return Err(error.context(
                    "The running Okilum is still saving, closing or busy, so nothing was opened. \
                     Wait until it has finished, then open it again",
                ));
            }
        } else if tries >= ENDPOINT_TRIES {
            // The owner may still be writing its endpoint immediately after
            // winning the lock. Retry only that handoff; never start a duplicate.
            return Err(error.context("Cannot contact the already running Reader"));
        }
    }
}

impl LaunchIntent {
    fn request(self, directory: &Path) -> anyhow::Result<Request> {
        let cwd = std::env::current_dir()?;
        Ok(Request {
            nonce: String::new(),
            vault: absolute(&self.vault, &cwd),
            path: absolute(&self.open_path, &cwd),
            note: self.note,
            index_dir: absolute(&self.index_dir, &cwd),
            session_directory: Some(directory.to_owned()),
            query: self.query,
            use_html: self.use_html,
            copy_source: self.copy_source,
            jump: self.jump,
            link: self.link,
            single_file: self.single_file,
            new_draft: self.new_draft.then(uuid::Uuid::new_v4),
            draft_activation_token: self
                .new_draft
                .then(|| std::env::var("XDG_ACTIVATION_TOKEN").ok())
                .flatten(),
            id: Some(uuid::Uuid::new_v4()),
            ticket: None,
        })
    }
}

enum Attempt {
    Taken,
    /// Connected, but there was no acknowledgement.
    Refused(anyhow::Error),
    Unreachable(anyhow::Error),
}

fn forward(directory: &Path, request: &mut Request) -> Attempt {
    let connected = (|| -> anyhow::Result<(TcpStream, String)> {
        let endpoint: Endpoint =
            serde_json::from_slice(&std::fs::read(directory.join(DESCRIPTOR))?)?;
        #[cfg(windows)]
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(endpoint.pid);
        }
        let stream = TcpStream::connect_timeout(
            &std::net::SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, endpoint.port)),
            Duration::from_millis(250),
        )?;
        Ok((stream, endpoint.nonce))
    })();
    let (mut stream, nonce) = match connected {
        Ok(connected) => connected,
        Err(error) => return Attempt::Unreachable(error),
    };
    request.nonce = nonce;
    let taken = (|| -> anyhow::Result<()> {
        stream.set_read_timeout(Some(ANSWER))?;
        stream.set_write_timeout(Some(ANSWER))?;
        serde_json::to_writer(&mut stream, request)?;
        stream.write_all(b"\n")?;
        let mut ack = [0; 3];
        stream.read_exact(&mut ack)?;
        anyhow::ensure!(&ack == b"OK\n", "Reader rejected the open request");
        Ok(())
    })();
    match taken {
        Ok(()) => Attempt::Taken,
        Err(error) => Attempt::Refused(error),
    }
}

/// Become the owner: publish an endpoint and listen on it.
fn own(directory: PathBuf, lock: std::fs::File) -> anyhow::Result<Instance> {
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))?;
    let endpoint = Endpoint {
        port: listener.local_addr()?.port(),
        pid: std::process::id(),
        nonce: uuid::Uuid::new_v4().to_string(),
    };
    let descriptor = serde_json::to_vec(&endpoint)?;
    let unpublished = publish_or_withdraw(&directory, &descriptor)?;
    let (send, receive) = async_channel::unbounded();
    for request in handover::collect(&directory) {
        let _ = send.try_send(request);
    }
    let admission = Arc::new(Admission::new(directory.clone()));
    let admit = admission.clone();
    std::thread::Builder::new()
        .name("reader-open-intents".into())
        .spawn(move || listen(listener, &endpoint.nonce, &send, &admit))?;
    let mut owner = Ownership {
        retry: None,
        admission,
        _lock: lock,
    };
    if unpublished {
        let (running, ended) = mpsc::channel::<()>();
        let retry = std::thread::Builder::new()
            .name("reader-endpoint-retry".into())
            .spawn(move || {
                while ended.recv_timeout(ENDPOINT_RETRY) == Err(mpsc::RecvTimeoutError::Timeout) {
                    if publish(&directory, &descriptor).is_ok() {
                        okilum_shell_kit::storage_failure::saved(ENDPOINT);
                        break;
                    }
                }
            })?;
        owner.retry = Some((running, retry));
    }
    Ok(Instance::Primary(owner, receive))
}

fn listen(
    listener: TcpListener,
    nonce: &str,
    send: &async_channel::Sender<Request>,
    admission: &Arc<Admission>,
) {
    let mut delivered = std::collections::VecDeque::new();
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
        if request.nonce != nonce {
            continue;
        }
        // If the first acknowledgement was lost, retrying this request must not
        // open it twice, nor allocate a second scratch draft.
        let id = request.id.or(request.new_draft);
        if !id.is_some_and(|id| delivered.contains(&id)) {
            // While an earlier request waited for the UI thread, this sender
            // may have given up. It asks again, or has told its user.
            if hung_up(&stream) {
                continue;
            }
            match admission.offer(send, request) {
                Outcome::Taken => {}
                Outcome::Refused => continue,
                Outcome::Ended => break,
            }
            if let Some(id) = id {
                if delivered.len() == 128 {
                    delivered.pop_front();
                }
                delivered.push_back(id);
            }
        }
        let _ = stream.write_all(b"OK\n");
    }
}

fn hung_up(stream: &TcpStream) -> bool {
    if stream.set_nonblocking(true).is_err() {
        return true;
    }
    let peeked = stream.peek(&mut [0]);
    let restored = stream.set_nonblocking(false);
    let alive = match peeked {
        Ok(read) => read > 0,
        Err(error) => error.kind() == std::io::ErrorKind::WouldBlock,
    };
    !alive || restored.is_err()
}

#[cfg(test)]
#[path = "reader_instance/quit_tests.rs"]
mod quit_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    pub(super) fn intent() -> LaunchIntent {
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
            let stale = serde_json::json!({ "port": port, "pid": 1, "nonce": "earlier" });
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
    fn a_full_disk_withdraws_the_earlier_endpoint_and_publishes_later() {
        use crate::full_disk::{directory, in_child, FullDisk};
        if !in_child(
            "reader_instance::tests::a_full_disk_withdraws_the_earlier_endpoint_and_publishes_later",
        ) {
            return;
        }
        let fixture = directory();
        let state = fixture.path().join("state");
        let foreign = Foreign::start(&state);
        drop(open_lock(&state).unwrap());
        let disk = FullDisk::fill();
        let primary = connect_reserved(state.clone(), intent(), None);
        let Ok(Instance::Primary(_owner, requests)) = primary else {
            panic!("a full disk stopped the start");
        };
        let withdrawn = !state.join("reader-instance.json").exists();
        let started = Instant::now();
        assert!(connect_reserved(state.clone(), intent(), None).is_err());
        assert!(started.elapsed() < Duration::from_secs(2), "added wait");
        foreign.assert_heard_nothing_but_can_hear();
        assert!(withdrawn, "the earlier endpoint is still there");
        disk.free();
        let deadline = Instant::now() + Duration::from_secs(20);
        while !state.join("reader-instance.json").exists() {
            assert!(Instant::now() < deadline, "endpoint not retried");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(matches!(
            connect_reserved(state, intent(), None).unwrap(),
            Instance::Forwarded
        ));
        requests.try_recv().unwrap();
    }

    /// Not a full disk: the earlier descriptor can be neither replaced nor removed.
    #[cfg(unix)]
    #[test]
    fn an_endpoint_that_cannot_be_withdrawn_refuses_the_start() {
        use std::os::unix::fs::PermissionsExt as _;
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let foreign = Foreign::start(&state);
        drop(open_lock(&state).unwrap());
        let mode = |mode| std::fs::Permissions::from_mode(mode);
        std::fs::set_permissions(&state, mode(0o555)).unwrap();
        let refused = connect_reserved(state.clone(), intent(), None);
        let lock = open_lock(&state).and_then(|lock| Ok(lock.try_lock()?));
        std::fs::set_permissions(&state, mode(0o755)).unwrap();
        let Err(error) = refused else {
            panic!("started under an earlier owner's endpoint");
        };
        assert!(format!("{error:#}").contains("denied"), "{error:#}");
        assert!(lock.is_ok(), "the lock was not released");
        assert!(state.join("reader-instance.json").exists(), "control");
        foreign.assert_heard_nothing_but_can_hear();
    }

    /// The app file can be updated under a running app, so the protocol is
    /// shared with every earlier version. This is their owner.
    #[test]
    fn a_launch_hands_over_to_a_running_owner_of_an_older_version() {
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let _older = {
            let lock = open_lock(&state).unwrap();
            lock.try_lock().unwrap();
            lock
        };
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        let descriptor = serde_json::json!({
            "port": listener.local_addr().unwrap().port(), "pid": 1, "nonce": "older"
        });
        std::fs::write(state.join("reader-instance.json"), descriptor.to_string()).unwrap();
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

    /// A rollback, or an older copy: this is its launch.
    #[test]
    fn a_launch_of_an_older_version_hands_over_to_this_owner() {
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let Ok(Instance::Primary(_owner, requests)) =
            connect_reserved(state.clone(), intent(), None)
        else {
            panic!("primary expected");
        };
        let descriptor = std::fs::read(state.join("reader-instance.json")).unwrap();
        let endpoint: Endpoint = serde_json::from_slice(&descriptor).unwrap();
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
        std::thread::sleep(Duration::from_millis(2500));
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
}
