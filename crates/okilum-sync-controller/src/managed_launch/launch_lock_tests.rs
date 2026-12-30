use super::*;
use std::sync::mpsc;

fn test_generation(
    pid: u32,
    start_time: String,
    owner_pid: u32,
    owner_start_time: String,
) -> Generation {
    Generation {
        id: Uuid::new_v4(),
        pid,
        start_time,
        owner_pid,
        owner_start_time,
        binding: Uuid::new_v4(),
        executable_hash: String::new(),
        rest_address: "127.0.0.1:1".parse().unwrap(),
        rest_start_time: None,
        paused_at_start: Vec::new(),
    }
}

/// Longer than any delay of a loaded machine; a test that needs it is red.
const LONG: Duration = Duration::from_secs(30);

/// Windows accepts these files only in a directory with a private access list.
fn launch_directory() -> Result<(tempfile::TempDir, PathBuf)> {
    let temp = tempfile::tempdir()?;
    let directory = temp.path().join("managed-launch");
    private::directory(&directory)?;
    Ok((temp, directory))
}

#[test]
fn launch_survives_observer_holding_process_lock() -> Result<()> {
    let (_temp, directory) = launch_directory()?;
    let path = directory.join("process.lock");
    let observer_lock = lock_file(&path, true, false)?;
    let (started_tx, started_rx) = mpsc::channel();
    let release = std::thread::spawn(move || {
        started_rx.recv().unwrap();
        std::thread::sleep(Duration::from_millis(40));
        observer_lock.unlock().unwrap();
    });
    started_tx.send(()).unwrap();
    let acquired = launch_process_lock_within(&directory, LONG);
    release.join().unwrap();
    let owner = acquired?;
    assert!(lock_file(&path, false, false).is_err());
    drop(owner);
    Ok(())
}

#[test]
fn launch_refuses_busy_lock_without_generation_in_bounded_time() -> Result<()> {
    let (_temp, directory) = launch_directory()?;
    let path = directory.join("process.lock");
    let owner = lock_file(&path, true, false)?;
    let start = Instant::now();
    let error = launch_process_lock(&directory).unwrap_err();
    assert!(start.elapsed() < LONG);
    assert_eq!(
        error.to_string(),
        "managed runtime is already running or busy"
    );
    assert!(lock_file(&path, false, false).is_err());
    owner.unlock()?;
    Ok(())
}

#[test]
fn launch_refuses_live_owner_in_bounded_time() -> Result<()> {
    let (_temp, directory) = launch_directory()?;
    let path = directory.join("process.lock");
    let owner = lock_file(&path, true, false)?;
    let pid = std::process::id();
    let start_time = owner_process_start(pid)?;
    let generation = test_generation(pid, start_time.clone(), pid, start_time);
    private::write(
        &directory.join("generation.json"),
        &serde_json::to_vec(&generation)?,
    )?;
    let start = Instant::now();
    let error = launch_process_lock_within(&directory, LONG).unwrap_err();
    assert!(
        start.elapsed() < LONG / 2,
        "live owner refusal took {:?}",
        start.elapsed()
    );
    assert_eq!(
        error.to_string(),
        "managed runtime is already running or busy"
    );
    owner.unlock()?;
    Ok(())
}

#[test]
fn launch_succeeds_after_dead_helper_with_stale_generation() -> Result<()> {
    let (_temp, directory) = launch_directory()?;
    let path = directory.join("process.lock");
    let stale = test_generation(
        u32::MAX,
        "stale-child".into(),
        std::process::id(),
        "stale-owner-start-time".into(),
    );
    private::write(
        &directory.join("generation.json"),
        &serde_json::to_vec(&stale)?,
    )?;
    let observer_lock = lock_file(&path, true, false)?;
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(40));
        observer_lock.unlock().unwrap();
    });
    let acquired = launch_process_lock_within(&directory, LONG);
    release.join().unwrap();
    let owner = acquired?;
    assert!(lock_file(&path, false, false).is_err());
    drop(owner);
    Ok(())
}

/// The recorded owner was alive, ended, and another helper has the lock now.
#[test]
fn a_lock_held_by_a_later_helper_does_not_prove_the_recorded_owner() -> Result<()> {
    let (_temp, directory) = launch_directory()?;
    let path = directory.join("process.lock");
    let later = lock_file(&path, true, false)?;
    let open = || open_lock_file(&path, false);
    assert!(!recorded_owner_holds(open()?, || Ok(false))?);
    assert!(recorded_owner_holds(open()?, || Ok(true))?, "control");
    later.unlock()?;
    assert!(!recorded_owner_holds(open()?, || Ok(true))?, "a free lock");
    let _free = lock_file(&path, false, false)?;
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn live_generation_rejects_stale_record_before_locking_and_keeps_lock_proof() -> Result<()> {
    let root = tempfile::tempdir()?;
    let home = root.path().join("syncthing");
    private::directory(&home)?;
    private::write(&home.join("cert.pem"), b"test-cert")?;
    private::write(&home.join("config.xml"), b"<configuration/>")?;
    let executable = std::env::current_exe()?;
    let reference = initialize(&ManagedInstance {
        home: home.clone(),
        executable: executable.clone(),
    })?;
    let binding_hash = digest(&executable)?;

    // Stale generation: live_generation fails on process identity without
    // acquiring process.lock.
    let stale = Generation {
        id: Uuid::new_v4(),
        pid: std::process::id(),
        start_time: "stale-child-start".into(),
        owner_pid: std::process::id(),
        owner_start_time: "stale-owner-start".into(),
        binding: reference.id,
        executable_hash: binding_hash.clone(),
        rest_address: "127.0.0.1:1".parse().unwrap(),
        rest_start_time: None,
        paused_at_start: Vec::new(),
    };
    private::write(
        &reference.directory.join("generation.json"),
        &serde_json::to_vec(&stale)?,
    )?;
    let stale_err = live_generation(&home).unwrap_err();
    assert!(
        stale_err
            .to_string()
            .contains("stale managed process generation"),
        "unexpected error for stale generation: {stale_err:#}"
    );

    // Forged live parent/child without holding process.lock: live_generation
    // must still fail the process.lock ownership check.
    let pid = std::process::id();
    let owner_pid = process_parent(pid)?;
    let unlocked = Generation {
        id: Uuid::new_v4(),
        pid,
        start_time: process_start(pid)?,
        owner_pid,
        owner_start_time: process_start(owner_pid)?,
        binding: reference.id,
        executable_hash: binding_hash,
        rest_address: "127.0.0.1:1".parse().unwrap(),
        rest_start_time: None,
        paused_at_start: Vec::new(),
    };
    private::write(
        &reference.directory.join("generation.json"),
        &serde_json::to_vec(&unlocked)?,
    )?;
    let unlocked_err = live_generation(&home).unwrap_err();
    assert!(
        unlocked_err
            .to_string()
            .contains("managed runtime has no verified live launch owner"),
        "unexpected error for unlocked generation: {unlocked_err:#}"
    );
    Ok(())
}
