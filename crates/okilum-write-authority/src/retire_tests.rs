//! Retirement of writer scopes whose folders were deleted (#3272), and the
//! fences every retirement must keep. Uses only names that exist before the
//! change too, so the same file shows which assertions fail on the base.
use super::*;

struct Account {
    temp: tempfile::TempDir,
    account: PathBuf,
    fresh: usize,
}

impl Account {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let account = temp.path().join("account");
        Self {
            temp,
            account,
            fresh: 0,
        }
    }
    fn path(&self, name: &str) -> PathBuf {
        self.temp.path().join(name)
    }
    fn open(&self, name: &str) -> Authority {
        let root = self.path(name);
        fs::create_dir_all(&root).unwrap();
        Authority::open_in(&self.account, &root).unwrap()
    }
    /// Register an unrelated new folder: the registration that sweeps.
    fn register_new(&mut self) {
        self.fresh += 1;
        let root = self.path(&format!("fresh-{}", self.fresh));
        fs::create_dir(&root).unwrap();
        Authority::open_in(&self.account, &root).unwrap();
    }
    fn records(&self) -> usize {
        self.entries(".json")
    }
    fn entries(&self, suffix: &str) -> usize {
        fs::read_dir(self.account.canonicalize().unwrap())
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .ends_with(suffix)
            })
            .count()
    }
    fn live(&self, authority: &Authority) -> bool {
        authority.binding_path.exists()
    }
}

fn away(account: &Account, name: &str) -> PathBuf {
    let from = account.path(name);
    let to = account.path(&format!("{name}-away"));
    fs::rename(&from, &to).unwrap();
    to
}

#[test]
fn retire_deleted_idle_scopes_on_registration() {
    let mut account = Account::new();
    let scopes: Vec<_> = (0..5)
        .map(|index| account.open(&format!("gone-{index}")))
        .collect();
    fs::write(account.path("gone-0/note.md"), "kept").unwrap();
    fs::write(account.path("sibling.md"), "kept").unwrap();
    for index in 0..4 {
        fs::remove_dir_all(account.path(&format!("gone-{index}"))).unwrap();
    }
    let moved = away(&account, "gone-4");
    fs::write(moved.join("moved.md"), "kept").unwrap();
    assert_eq!(account.records(), 5);
    account.register_new();
    assert_eq!(
        account.records(),
        1,
        "only the new folder keeps a scanned record"
    );
    for scope in &scopes {
        assert!(!scope.binding_path.exists());
        assert!(!scope.directory.exists(), "scope directory removed");
    }
    assert_eq!(account.entries(".retired"), 5, "path memory kept");
    // Vault data is never touched: only the account directory changes.
    assert_eq!(fs::read(moved.join("moved.md")).unwrap(), b"kept");
    assert_eq!(fs::read(account.path("sibling.md")).unwrap(), b"kept");
    for scope in &scopes {
        assert!(scope.admit().is_err(), "a retired handle stays refused");
    }
}

#[test]
fn retire_account_records_stay_bounded_as_folders_come_and_go() {
    let mut account = Account::new();
    for index in 0..40 {
        account.open(&format!("temporary-{index}"));
        fs::remove_dir_all(account.path(&format!("temporary-{index}"))).unwrap();
    }
    account.register_new();
    assert!(
        account.records() <= 2,
        "{} records for 1 live folder",
        account.records()
    );
}

#[test]
fn retire_keeps_unfinished_holds() {
    let mut account = Account::new();
    let draining = account.open("draining");
    let hold = draining.begin_drain("kept-drain").unwrap();
    let died = account.open("died");
    drop(died.begin_drain("holder-died").unwrap()); // durable Draining
    let draining_away = away(&account, "draining");
    let died_away = away(&account, "died");
    account.register_new();
    account.register_new();
    assert!(account.live(&draining) && account.live(&died));
    fs::rename(&draining_away, account.path("draining")).unwrap();
    fs::rename(&died_away, account.path("died")).unwrap();
    assert_eq!(draining.snapshot().unwrap().phase, Phase::Draining);
    assert_eq!(died.snapshot().unwrap().phase, Phase::RecoveryPending);
    let token = hold.token().clone();
    hold.release(&token).unwrap();
}

#[test]
fn retire_keeps_live_leases_and_retires_after_release() {
    let mut account = Account::new();
    let leased = account.open("leased");
    let lease = leased.admit().unwrap();
    fs::remove_dir_all(account.path("leased")).unwrap();
    account.register_new();
    assert!(account.live(&leased), "a live lease pins the scope");
    drop(lease);
    account.register_new();
    assert!(!account.live(&leased), "retired once idle");
}

#[test]
fn retire_keeps_replaced_roots() {
    let mut account = Account::new();
    let replaced = account.open("replaced");
    fs::remove_dir_all(account.path("replaced")).unwrap();
    fs::create_dir(account.path("replaced")).unwrap();
    account.register_new();
    assert!(account.live(&replaced), "a folder exists at the root path");
    let error = Authority::open_in(&account.account, &account.path("replaced")).unwrap_err();
    assert!(replaced_root(&error).is_some(), "{error:#}");
}

#[test]
fn retire_tombstone_keeps_the_path_identity_fence() {
    let mut account = Account::new();
    let stale = account.open("reused");
    away(&account, "reused");
    account.register_new();
    fs::create_dir(account.path("reused")).unwrap();
    let root = account.path("reused").canonicalize().unwrap();
    for path in [root.clone(), root.join("Sub")] {
        fs::create_dir_all(&path).unwrap();
        let error = Authority::open_in(&account.account, &path).unwrap_err();
        assert_eq!(replaced_root(&error), Some(root.clone()), "{error:#}");
    }
    // The explicit re-attach (Retry) registers the folder now at the path.
    let fresh = Authority::rebind_in(&account.account, &root).unwrap();
    fresh.operation().unwrap();
    assert!(stale.admit().is_err(), "the old folder's handle is refused");
}

#[test]
fn retire_same_folder_back_registers_fresh_and_refuses_old_handles() {
    let mut account = Account::new();
    let stale = account.open("returning");
    fs::write(account.path("returning/note.md"), "kept").unwrap();
    let moved = away(&account, "returning");
    account.register_new();
    assert!(!account.live(&stale));
    fs::rename(&moved, account.path("returning")).unwrap();
    let fresh = Authority::open_in(&account.account, &account.path("returning")).unwrap();
    assert_ne!(fresh.binding.epoch, stale.binding.epoch);
    assert!(stale.admit().is_err());
    let _operation = fresh.operation().unwrap();
    assert!(
        stale.admit().is_err(),
        "an inherited lease at the same path is refused to a retired handle"
    );
    assert!(fresh.admit().is_ok(), "inheritance itself still works");
    assert_eq!(
        fs::read(account.path("returning/note.md")).unwrap(),
        b"kept"
    );
}

#[test]
fn retire_keeps_the_nested_child_fence_and_refuses_its_handles() {
    let mut account = Account::new();
    fs::create_dir_all(account.path("parent/child")).unwrap();
    let child = account.open("parent/child");
    fs::rename(account.path("parent/child"), account.path("child-away")).unwrap();
    account.register_new();
    assert!(!account.live(&child));
    fs::create_dir(account.path("parent/child")).unwrap();
    let error = Authority::open_in(&account.account, &account.path("parent")).unwrap_err();
    let replaced = replaced_root(&error);
    assert_eq!(
        replaced,
        Some(account.path("parent/child").canonicalize().unwrap()),
        "{error:#}"
    );
    // Retry re-attaches the canonical replaced root, as the Reader does.
    Authority::rebind_in(&account.account, &replaced.unwrap()).unwrap();
    let parent = Authority::open_in(&account.account, &account.path("parent")).unwrap();
    assert!(
        child.admit().is_err(),
        "the old child handle never writes through its parent"
    );
    let _operation = parent.operation().unwrap();
    assert!(child.admit().is_err(), "nor through an inherited lease");
    let promoted = Authority::open_in(&account.account, &account.path("parent/child")).unwrap();
    assert!(promoted.admit().is_ok());
}

#[test]
fn retire_keeps_scopes_whose_parent_is_missing_or_replaced() {
    // An unmounted volume: the mount point and below vanish, or a different
    // empty directory is left at the mount point.
    let mut account = Account::new();
    fs::create_dir_all(account.path("volume/mount/vault")).unwrap();
    let vault = account.open("volume/mount/vault");
    let away = account.path("unmounted");
    fs::rename(account.path("volume/mount"), &away).unwrap();
    account.register_new();
    assert!(account.live(&vault), "parent path missing");
    fs::create_dir(account.path("volume/mount")).unwrap();
    account.register_new();
    assert!(account.live(&vault), "a different parent directory");
    fs::remove_dir(account.path("volume/mount")).unwrap();
    fs::rename(&away, account.path("volume/mount")).unwrap();
    vault.operation().unwrap();
    #[cfg(unix)]
    {
        // A parent reached through a symlink is not the recorded parent path.
        fs::rename(account.path("volume/mount"), &away).unwrap();
        std::os::unix::fs::symlink(&away, account.path("volume/mount")).unwrap();
        fs::remove_dir(away.join("vault")).unwrap();
        account.register_new();
        assert!(account.live(&vault), "symlinked parent");
    }
}

#[test]
fn retire_keeps_durably_referenced_scopes() {
    let mut account = Account::new();
    let synced = account.open("synced");
    let binding = synced.durable_binding().unwrap();
    away(&account, "synced");
    account.register_new();
    assert!(account.live(&synced), "a durable reference pins the scope");
    drop(binding.admit_without_root().unwrap());
    // Sync's own missing-root admission pins a scope it holds too.
    let other = account.open("other-synced");
    let reference = DurableBinding {
        account: other.account.clone(),
        binding: other.binding.clone(),
    };
    away(&account, "other-synced");
    drop(reference.admit_without_root().unwrap());
    account.register_new();
    assert!(account.live(&other));
    drop(reference.admit_without_root().unwrap());
}

#[test]
fn retire_keeps_scopes_registered_without_the_marker() {
    let mut account = Account::new();
    let older = account.open("older");
    let _ = fs::remove_file(older.directory.join("retirable"));
    fs::remove_dir_all(account.path("older")).unwrap();
    account.register_new();
    assert!(account.live(&older), "scopes from before #3272 are kept");
}

#[test]
fn retire_keeps_a_held_physical_alias_fence() {
    let mut account = Account::new();
    let vault = account.open("held");
    let hold = vault.begin_drain("alias-fence").unwrap();
    let moved = account.path("held-moved");
    fs::rename(account.path("held"), &moved).unwrap();
    account.register_new();
    assert!(account.live(&vault));
    let error = Authority::open_in(&account.account, &moved).unwrap_err();
    assert!(
        error.to_string().contains("unfinished hold"),
        "the moved folder stays fenced: {error:#}"
    );
    fs::rename(&moved, account.path("held")).unwrap();
    let token = hold.token().clone();
    hold.release(&token).unwrap();
}
