//! Linux uninstall admission. Holds the Reader instance lock for the caller's
//! whole purge, and stops only the unit whose file matches the lifecycle journal.
use crate::lifecycle::{CurrentUnit, Lifecycle, Systemd, UserServices};
use std::{
    fs::{self, File, OpenOptions},
    io::ErrorKind,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

const QUIT: &str = "Quit Okilum first, then run this again.";
const SETUP: &str = "Sync is still set up on this computer. Automatic cleanup is unavailable \
     for this older connection. Your files and saved connection have been kept.";

/// Instance lock held until this value is dropped. Uninstall keeps it from the
/// preflight through the purge so a second Okilum cannot start in between.
#[derive(Debug)]
pub struct Admission {
    hold: Option<HeldLock>,
    state: Option<PathBuf>,
    units: Option<PathBuf>,
}
#[derive(Debug)]
struct HeldLock {
    file: File,
    path: PathBuf,
    created: bool,
    dev: u64,
    ino: u64,
}
impl Drop for Admission {
    fn drop(&mut self) {
        // The open file inside `hold` is the instance lock.
        let _kept = &self.hold;
    }
}
impl Drop for HeldLock {
    fn drop(&mut self) {
        // `file` owns the flock. Mention it so the lock is not treated as unused.
        let _lock = &self.file;
        if !self.created {
            return;
        }
        let Ok(meta) = fs::symlink_metadata(&self.path) else {
            return;
        };
        if meta.dev() == self.dev && meta.ino() == self.ino {
            let _ = fs::remove_file(&self.path);
        }
    }
}
impl Admission {
    /// Setup and foreign units again, without releasing the instance lock and
    /// without stopping a confirmed unit.
    pub fn recheck(&self) -> Result<(), String> {
        self.recheck_with(Systemd)
    }
    pub fn recheck_with<S: UserServices + Clone>(&self, services: S) -> Result<(), String> {
        assess(
            self.state.as_deref(),
            self.units.as_deref(),
            services,
            false,
        )
    }
    /// Stop and unregister every confirmed current unit. Foreign units are
    /// left untouched and this returns an error.
    pub fn retire(&self) -> Result<(), String> {
        self.retire_with(Systemd)
    }
    pub fn retire_with<S: UserServices + Clone>(&self, services: S) -> Result<(), String> {
        assess(self.state.as_deref(), self.units.as_deref(), services, true)
    }
}

/// Lock the Reader instance, refuse an active Sync setup or a foreign unit,
/// and return while still holding the instance lock. A confirmed
/// `okilum-syncthing-<id>.service` does not block; call [`Admission::retire`]
/// before deleting anything.
pub fn begin_data_removal(state: Option<&Path>, units: Option<&Path>) -> Result<Admission, String> {
    begin_with(state, units, Systemd)
}

pub fn begin_with<S: UserServices + Clone>(
    state: Option<&Path>,
    units: Option<&Path>,
    services: S,
) -> Result<Admission, String> {
    let hold = match state {
        Some(state) => hold_instance(state)?,
        None => None,
    };
    if let Err(error) = assess(state, units, services, false) {
        return Err(error);
    }
    Ok(Admission {
        hold,
        state: state.map(PathBuf::from),
        units: units.map(PathBuf::from),
    })
}

fn hold_instance(state: &Path) -> Result<Option<HeldLock>, String> {
    if !state.exists() {
        return Ok(None);
    }
    let directory = fs::symlink_metadata(state).map_err(|error| error.to_string())?;
    if directory.file_type().is_symlink() || !directory.is_dir() {
        return Err("Okilum state is not a directory".into());
    }
    let path = state.join("reader-instance.lock");
    let created = path.symlink_metadata().is_err();
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(&path)
        .map_err(|error| format!("Cannot hold the Okilum instance lock: {error}"))?;
    let meta = file.metadata().map_err(|error| error.to_string())?;
    ensure_regular(&meta)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(HeldLock {
            file,
            path,
            created,
            dev: meta.dev(),
            ino: meta.ino(),
        })),
        Err(std::fs::TryLockError::WouldBlock) => Err(QUIT.into()),
        Err(std::fs::TryLockError::Error(error)) => Err(error.to_string()),
    }
}

fn ensure_regular(meta: &fs::Metadata) -> Result<(), String> {
    if meta.is_file() && meta.uid() == rustix::process::geteuid().as_raw() {
        Ok(())
    } else {
        Err("Refusing an unsafe Okilum instance lock".into())
    }
}

fn assess<S: UserServices + Clone>(
    reader: Option<&Path>,
    units: Option<&Path>,
    services: S,
    stop: bool,
) -> Result<(), String> {
    if let Some(reader) = reader {
        if let Some(reason) = setup_block(reader) {
            return Err(reason);
        }
    }
    let Some(units) = units else {
        return Ok(());
    };
    let files = list_units(units)?;
    let mut owned = Vec::new();
    if let Some(reader) = reader {
        for state in service_states(reader)? {
            let lifecycle = Lifecycle::new(state.clone(), units.to_path_buf(), services.clone());
            match lifecycle
                .current_unit()
                .map_err(|error| format!("{error:#}"))?
            {
                Some(CurrentUnit::Confirmed(name)) => owned.push((state, name, true)),
                Some(CurrentUnit::Absent(name)) => owned.push((state, name, false)),
                None => {}
            }
        }
    }
    for name in &files {
        let confirmed = owned
            .iter()
            .any(|(_, owned_name, present)| owned_name == name && *present);
        if !confirmed {
            return Err(foreign_message(name));
        }
    }
    if !stop {
        return Ok(());
    }
    for (state, _, _) in &owned {
        Lifecycle::new(state.clone(), units.to_path_buf(), services.clone())
            .disable()
            .map_err(|error| format!("{error:#}"))?;
    }
    if let Some(name) = list_units(units)?.into_iter().next() {
        return Err(foreign_message(&name));
    }
    Ok(())
}

fn setup_block(state: &Path) -> Option<String> {
    let path = state.join("sync/setup.json");
    let bytes = fs::read(&path).ok()?;
    let record: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    if record.get("retired") == Some(&serde_json::Value::Bool(true)) {
        None
    } else {
        Some(SETUP.into())
    }
}

fn service_states(reader: &Path) -> Result<Vec<PathBuf>, String> {
    let sync = reader.join("sync");
    let meta = match fs::symlink_metadata(&sync) {
        Ok(meta) => meta,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.to_string()),
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err("Sync state is not a directory".into());
    }
    let mut found = Vec::new();
    for entry in fs::read_dir(&sync).map_err(|error| error.to_string())? {
        let entry = entry.map_err(|error| error.to_string())?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).map_err(|error| error.to_string())?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            continue;
        }
        for candidate in [path.join("service"), path.join("runtime/service")] {
            match fs::symlink_metadata(candidate.join("lifecycle.json")) {
                Ok(meta) if meta.is_file() && !meta.file_type().is_symlink() => {
                    found.push(candidate);
                }
                Ok(_) => return Err("Sync lifecycle journal is not a regular file".into()),
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(error.to_string()),
            }
        }
    }
    Ok(found)
}

fn list_units(dir: &Path) -> Result<Vec<String>, String> {
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut names = Vec::new();
    for entry in fs::read_dir(dir).map_err(|error| error.to_string())? {
        let entry = entry.map_err(|error| error.to_string())?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if !(name.starts_with("okilum-syncthing-") && name.ends_with(".service")) {
            continue;
        }
        let meta = fs::symlink_metadata(entry.path()).map_err(|error| error.to_string())?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(foreign_message(&name));
        }
        names.push(name);
    }
    Ok(names)
}

fn foreign_message(name: &str) -> String {
    format!(
        "An existing file sync process ({name}) is still installed. Automatic cleanup is \
         unavailable while it is present. Your files and connection settings have been kept."
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lifecycle::ManagedInstance;
    use anyhow::ensure;
    use std::{
        cell::{Cell, RefCell},
        os::unix::fs::PermissionsExt,
    };

    #[derive(Default)]
    struct Services {
        active: Cell<bool>,
        registered: Cell<bool>,
        fail_stop: Cell<bool>,
        calls: RefCell<Vec<String>>,
    }
    impl UserServices for &Services {
        fn verify_definition(&self, _: &str, _: &Path) -> anyhow::Result<()> {
            Ok(())
        }
        fn verify_stopped(&self, _: &str) -> anyhow::Result<()> {
            ensure!(
                !self.active.get() && !self.registered.get(),
                "still running or registered"
            );
            Ok(())
        }
        fn reload(&self) -> anyhow::Result<()> {
            self.calls.borrow_mut().push("reload".into());
            Ok(())
        }
        fn enable_start(&self, name: &str) -> anyhow::Result<()> {
            self.calls.borrow_mut().push(format!("start:{name}"));
            self.registered.set(true);
            self.active.set(true);
            Ok(())
        }
        fn disable_stop(&self, name: &str) -> anyhow::Result<()> {
            ensure!(!self.fail_stop.get(), "simulated systemd outage");
            self.calls.borrow_mut().push(format!("stop:{name}"));
            self.registered.set(false);
            self.active.set(false);
            Ok(())
        }
    }

    fn layout() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let reader = root.path().join("reader");
        let units = root.path().join("units");
        fs::create_dir_all(reader.join("sync/managed")).unwrap();
        fs::create_dir_all(&units).unwrap();
        (root, reader, units)
    }
    fn instance(root: &Path) -> ManagedInstance {
        let home = root.join("home");
        fs::create_dir_all(&home).unwrap();
        fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
        let home = home.canonicalize().unwrap();
        for name in ["config.xml", "cert.pem", "key.pem"] {
            let mut file = OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(home.join(name))
                .unwrap();
            std::io::Write::write_all(
                &mut file,
                if name == "config.xml" {
                    b"<configuration/>"
                } else {
                    name.as_bytes()
                },
            )
            .unwrap();
        }
        ManagedInstance {
            home,
            executable: PathBuf::from("/bin/true").canonicalize().unwrap(),
        }
    }
    fn enable(reader: &Path, units: &Path, services: &Services) -> String {
        Lifecycle::new(
            reader.join("sync/managed/service"),
            units.to_path_buf(),
            services,
        )
        .with_launcher(PathBuf::from("/bin/true").canonicalize().unwrap())
        .enable(instance(reader.parent().unwrap()))
        .unwrap()
    }
    fn stopped(calls: &[String]) -> usize {
        calls
            .iter()
            .filter(|call| call.starts_with("stop:"))
            .count()
    }

    #[test]
    fn instance_lock_stays_held_across_the_purge_window() {
        let (_root, reader, units) = layout();
        let services = Services::default();
        let lock_path = reader.join("reader-instance.lock");
        File::create(&lock_path).unwrap();
        let marker = reader.join("settings.json");
        fs::write(&marker, b"{}").unwrap();
        let admission = begin_with(Some(&reader), Some(&units), &services).unwrap();
        let probe = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&lock_path)
            .unwrap();
        assert!(
            probe.try_lock().is_err(),
            "instance lock released before uninstall purge"
        );
        fs::remove_file(&marker).unwrap();
        assert!(
            probe.try_lock().is_err(),
            "instance lock released while purge removes app state"
        );
        drop(admission);
        probe
            .try_lock()
            .expect("lock releases after uninstall drops the admission");
    }

    #[test]
    fn running_reader_blocks_before_any_unit_stop() {
        let (_root, reader, units) = layout();
        let services = Services::default();
        let name = enable(&reader, &units, &services);
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .open(reader.join("reader-instance.lock"))
            .unwrap();
        lock.try_lock().unwrap();
        let error = begin_with(Some(&reader), Some(&units), &services).unwrap_err();
        assert!(error.contains("Quit Okilum"), "{error}");
        assert!(units.join(&name).exists());
        assert!(services.active.get());
        assert_eq!(stopped(&services.calls.borrow()), 0);
    }

    #[test]
    fn active_setup_blocks_and_a_retired_setup_does_not() {
        let (_root, reader, units) = layout();
        let services = Services::default();
        fs::write(reader.join("sync/setup.json"), r#"{"retired":false}"#).unwrap();
        let error = begin_with(Some(&reader), Some(&units), &services).unwrap_err();
        assert!(error.contains("Sync is still set up"), "{error}");
        assert!(!error.contains("Settings"));
        assert!(error.contains("have been kept"));
        fs::write(reader.join("sync/setup.json"), r#"{"retired":true}"#).unwrap();
        begin_with(Some(&reader), Some(&units), &services).unwrap();
    }

    #[test]
    fn foreign_unit_blocks_without_stopping_a_confirmed_neighbor() {
        let (_root, reader, units) = layout();
        fs::write(reader.join("sync/setup.json"), r#"{"retired":true}"#).unwrap();
        let services = Services::default();
        let name = enable(&reader, &units, &services);
        let foreign = units.join("okilum-syncthing-abc.service");
        fs::write(&foreign, "[Unit]\n").unwrap();
        let error = begin_with(Some(&reader), Some(&units), &services).unwrap_err();
        assert!(error.contains("okilum-syncthing-abc.service"), "{error}");
        assert!(!error.contains("Settings"));
        assert!(error.contains("have been kept"));
        assert!(units.join(&name).exists());
        assert_eq!(fs::read(&foreign).unwrap(), b"[Unit]\n");
        assert!(services.active.get());
        assert_eq!(stopped(&services.calls.borrow()), 0);
    }

    #[test]
    fn tampered_unit_is_not_stopped() {
        let (_root, reader, units) = layout();
        fs::write(reader.join("sync/setup.json"), r#"{"retired":true}"#).unwrap();
        let services = Services::default();
        let name = enable(&reader, &units, &services);
        let path = units.join(&name);
        fs::write(&path, b"tampered").unwrap();
        let error = begin_with(Some(&reader), Some(&units), &services).unwrap_err();
        assert!(error.contains("service modified externally"), "{error}");
        assert_eq!(fs::read(&path).unwrap(), b"tampered");
        assert!(services.active.get());
        assert_eq!(stopped(&services.calls.borrow()), 0);
    }

    #[test]
    fn confirmed_running_unit_is_unregistered_without_blocking() {
        confirmed_unit_is_unregistered(true);
    }

    #[test]
    fn confirmed_stopped_unit_is_unregistered_without_blocking() {
        confirmed_unit_is_unregistered(false);
    }

    fn confirmed_unit_is_unregistered(running: bool) {
        let (_root, reader, units) = layout();
        fs::write(reader.join("sync/setup.json"), r#"{"retired":true}"#).unwrap();
        let services = Services::default();
        let name = enable(&reader, &units, &services);
        if !running {
            services.active.set(false);
            services.registered.set(false);
        }
        let admission = begin_with(Some(&reader), Some(&units), &services).unwrap();
        let path = units.join(&name);
        assert!(path.exists(), "admission must not delete the unit file");
        let probe = OpenOptions::new()
            .read(true)
            .write(true)
            .open(reader.join("reader-instance.lock"))
            .unwrap();
        assert!(
            probe.try_lock().is_err(),
            "instance lock dropped before retire"
        );
        admission.retire_with(&services).unwrap();
        assert!(!path.exists(), "confirmed unit must be unregistered");
        assert!(!services.active.get() && !services.registered.get());
        assert!(
            services
                .calls
                .borrow()
                .iter()
                .any(|call| call == &format!("stop:{name}")),
            "stop was not called: {:?}",
            services.calls.borrow()
        );
        assert!(
            probe.try_lock().is_err(),
            "instance lock dropped during retire"
        );
    }

    #[test]
    fn failed_stop_leaves_the_confirmed_unit_installed() {
        let (_root, reader, units) = layout();
        fs::write(reader.join("sync/setup.json"), r#"{"retired":true}"#).unwrap();
        let services = Services::default();
        let name = enable(&reader, &units, &services);
        services.fail_stop.set(true);
        let admission = begin_with(Some(&reader), Some(&units), &services).unwrap();
        assert!(admission.retire_with(&services).is_err());
        assert!(units.join(&name).exists());
        assert!(services.active.get());
        assert_eq!(stopped(&services.calls.borrow()), 0);
    }
}
