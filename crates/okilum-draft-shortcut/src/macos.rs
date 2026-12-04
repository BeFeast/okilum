#[path = "carbon.rs"]
mod carbon;

pub use crate::service::{agent_available, set_service, ServiceStatus};
pub use carbon::{native_key, HotKey, Key};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    os::unix::{
        fs::{DirBuilderExt, OpenOptionsExt},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    time::Duration,
};

const TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
pub struct Preference {
    pub enabled: bool,
    pub combination: String,
    // Older installs store only the human-readable combination. The UI derives
    // the Carbon codes before registering the service for the first time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_key: Option<Key>,
}

impl Default for Preference {
    fn default() -> Self {
        Self {
            enabled: false,
            combination: "Ctrl+Alt+Cmd+N".into(),
            native_key: None,
        }
    }
}

pub fn load(path: &Path) -> Result<Preference> {
    match fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Preference::default()),
        Err(error) => Err(error.into()),
    }
}

pub fn persist(path: &Path, value: &Preference) -> Result<()> {
    let parent = path
        .parent()
        .context("Shortcut settings folder is unavailable")?;
    fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(&mut file, value)?;
    file.flush()?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

fn socket(path: &Path) -> PathBuf {
    path.with_file_name("draft-agent").join("control")
}

/// Holds the service's endpoint until process exit. The file lock serializes
/// startup and makes it safe to replace a socket left behind by a crash.
pub fn listen(path: &Path) -> Result<(fs::File, UnixListener)> {
    let socket = socket(path);
    let directory = socket.parent().expect("control socket has a parent");
    match fs::DirBuilder::new().mode(0o700).create(directory) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    use std::os::unix::fs::PermissionsExt as _;
    let metadata = fs::symlink_metadata(directory)?;
    anyhow::ensure!(
        metadata.is_dir() && metadata.permissions().mode() & 0o077 == 0,
        "Shortcut agent socket directory must be private"
    );
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(directory.join("lock"))?;
    lock.try_lock()?;
    match fs::remove_file(&socket) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok((lock, UnixListener::bind(socket)?))
}

#[derive(Serialize, Deserialize)]
pub enum Request {
    Probe,
    Apply {
        previous: Preference,
        next: Preference,
    },
}

fn write_line<T: Serialize>(stream: &mut UnixStream, value: &T) -> Result<()> {
    serde_json::to_writer(&mut *stream, value)?;
    stream.write_all(b"\n")?;
    Ok(())
}

fn read_line<T: serde::de::DeserializeOwned>(stream: &mut UnixStream) -> Result<T> {
    let mut line = String::new();
    BufReader::new(stream.take(4096)).read_line(&mut line)?;
    anyhow::ensure!(line.ends_with('\n'), "Incomplete shortcut agent message");
    Ok(serde_json::from_str(&line)?)
}

pub fn request(path: &Path, request: Request) -> Result<Option<bool>> {
    let mut stream = match UnixStream::connect(socket(path)) {
        Ok(stream) => stream,
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
            ) =>
        {
            return Ok(None)
        }
        Err(error) => return Err(error.into()),
    };
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    write_line(&mut stream, &request)?;
    let reply: Result<bool, String> = read_line(&mut stream)?;
    reply.map(Some).map_err(anyhow::Error::msg)
}

pub fn serve(
    listener: UnixListener,
    path: PathBuf,
    configure: fn(&Path, Preference, Preference) -> Result<()>,
    active: fn() -> bool,
) {
    for mut stream in listener.incoming().flatten() {
        if stream.set_read_timeout(Some(TIMEOUT)).is_err()
            || stream.set_write_timeout(Some(TIMEOUT)).is_err()
        {
            continue;
        }
        let Ok(request) = read_line(&mut stream) else {
            continue;
        };
        dispatch2::DispatchQueue::main().exec_sync({
            let path = path.clone();
            move || {
                // A timed-out client can re-read the authoritative preference.
                let reply = match request {
                    Request::Probe => Ok(active()),
                    Request::Apply { previous, next } => {
                        configure(&path, previous, next).map(|()| true)
                    }
                }
                .map_err(|error| format!("{error:#}"));
                let _ = write_line(&mut stream, &reply);
            }
        });
    }
}

pub struct BindingStatus {
    pub service: ServiceStatus,
    pub managed: bool,
    pub agent_has_key: bool,
    pub local_has_key: bool,
    pub uninstalling: bool,
}

impl BindingStatus {
    pub fn new(isolated: bool) -> Self {
        Self {
            service: ServiceStatus::Unavailable,
            managed: !isolated && agent_available(),
            agent_has_key: false,
            local_has_key: false,
            uninstalling: false,
        }
    }

    pub fn description(&self, enabled: bool) -> &'static str {
        if !enabled {
            return "Opens a new Markdown draft.";
        }
        if self.agent_has_key {
            return "This shortcut can also start Okilum.";
        }
        match (self.local_has_key, self.service) {
            (true, ServiceStatus::ApprovalRequired) =>
                "Works while Okilum is open. Allow Okilum under System Settings → General → Login Items & Extensions to use it after Quit.",
            (true, _) => "Works while Okilum is open.",
            (false, _) => "The system shortcut is unavailable.",
        }
    }
}

pub fn probe(path: &Path) -> Result<(ServiceStatus, Option<bool>)> {
    let service = set_service(None)?;
    let remote = if service == ServiceStatus::Enabled {
        request(path, Request::Probe)?
    } else {
        None
    };
    Ok((service, remote))
}

pub fn unregister_for_uninstall(path: &Path) -> Result<()> {
    let mut disabled = load(path).unwrap_or_default();
    disabled.enabled = false;
    // Suppress a queued press before removing the service. The preference
    // is already in the settings purge plan.
    persist(path, &disabled)?;
    set_service(Some(false))?;
    Ok(())
}
