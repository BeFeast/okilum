//! One desktop Reader process per application state directory. The lock is OS
//! owned (a crash releases it); the authenticated loopback endpoint only carries
//! open intents. Canonical path selection remains in `reader_open`.
use std::io::{BufRead, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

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

const ENDPOINT_RETRY: Duration = Duration::from_secs(2);

/// Windows byte-range locks prohibit other processes from reading the locked
/// file, so the endpoint is published separately, and atomically.
fn publish_endpoint(directory: &Path, descriptor: &[u8]) -> anyhow::Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    file.write_all(descriptor)?;
    file.persist(directory.join("reader-instance.json"))?;
    Ok(())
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
        Ok(()) => {
            let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))?;
            let endpoint = Endpoint {
                port: listener.local_addr()?.port(),
                pid: std::process::id(),
                nonce: uuid::Uuid::new_v4().to_string(),
            };
            let descriptor = serde_json::to_vec(&endpoint)?;
            let (send, receive) = async_channel::unbounded();
            // The lock above is the instance check. The endpoint only lets a
            // later launch hand over its request, so a disk that refuses it does
            // not stop this one (#4232); it is published once writing works.
            if let Err(error) = publish_endpoint(&directory, &descriptor) {
                okilum_shell_kit::storage_failure::report(&error);
                diagnostic_error!("Cannot publish the Reader endpoint: {error:#}");
                let requests = send.clone();
                std::thread::Builder::new()
                    .name("reader-endpoint-retry".into())
                    .spawn(move || {
                        while !requests.is_closed() {
                            std::thread::sleep(ENDPOINT_RETRY);
                            if publish_endpoint(&directory, &descriptor).is_ok() {
                                break;
                            }
                        }
                    })?;
            }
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
        Err(std::fs::TryLockError::WouldBlock) => {
            let cwd = std::env::current_dir()?;
            // The owner may still be writing its endpoint immediately after
            // winning the lock. Retry only that handoff; never start a duplicate.
            let mut last = anyhow::anyhow!("The existing Reader is not responding");
            let new_draft = intent.new_draft.then(uuid::Uuid::new_v4);
            for _ in 0..20 {
                let result = (|| -> anyhow::Result<()> {
                    let endpoint: Endpoint = serde_json::from_slice(&std::fs::read(
                        directory.join("reader-instance.json"),
                    )?)?;
                    #[cfg(windows)]
                    unsafe {
                        windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(
                            endpoint.pid,
                        );
                    }
                    let mut stream = TcpStream::connect_timeout(
                        &std::net::SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, endpoint.port)),
                        Duration::from_millis(250),
                    )?;
                    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
                    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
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
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(last.context("Cannot contact the already running Reader"))
        }
        Err(std::fs::TryLockError::Error(error)) => Err(error.into()),
    }
}
