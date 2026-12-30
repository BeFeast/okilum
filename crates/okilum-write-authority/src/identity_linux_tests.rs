use super::*;

fn fixture() -> (tempfile::TempDir, Authority) {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().join("vault");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("note.md"), b"Canonical bytes\r\n").unwrap();
    let authority = Authority::open_in(&temporary.path().join("account"), &root).unwrap();
    (temporary, authority)
}
fn identities(binding: &mut Binding) -> [&mut Identity; 5] {
    [
        &mut binding.root_identity,
        &mut binding.directory,
        &mut binding.admission,
        &mut binding.writers,
        &mut binding.owner,
    ]
}
fn legacy(authority: &Authority) -> Binding {
    let mut binding = authority.binding.clone();
    binding.schema = 1;
    for identity in identities(&mut binding) {
        identity.0 += 1024;
        identity.3 = None;
    }
    // Write the exact legacy three-element arrays, not a synthetic new format.
    let mut value = serde_json::to_value(&binding).unwrap();
    for key in [
        "root_identity",
        "directory",
        "admission",
        "writers",
        "owner",
    ] {
        value[key].as_array_mut().unwrap().truncate(3);
    }
    persist(&authority.binding_path, &value, false).unwrap();
    read(&authority.binding_path).unwrap()
}

#[test]
fn identity_2710_native_uuid_and_device_renumbering() {
    let (_temporary, authority) = fixture();
    let current = identity(authority.root()).unwrap();
    assert!(current.3.is_some_and(|uuid| uuid != [0; 16]));
    assert_eq!(current, identity(authority.root()).unwrap());
    let mut hint_changed = authority.binding.clone();
    for identity in identities(&mut hint_changed) {
        identity.0 += 1024;
    }
    persist(&authority.binding_path, &hint_changed, false).unwrap();
    let reopened = Authority::open_in(&authority.account, authority.root()).unwrap();
    reopened.operation().unwrap();
    authority.admit().unwrap(); // a changed diagnostic hint does not replace authority
    assert_eq!(
        fs::read(authority.root().join("note.md")).unwrap(),
        b"Canonical bytes\r\n"
    );
}

#[test]
fn identity_2710_legacy_binding_migrates_without_changing_state() {
    let (_temporary, authority) = fixture();
    let state_before = fs::read(authority.directory.join("state.json")).unwrap();
    let legacy_binding = legacy(&authority);
    let reopened = Authority::open_in(&authority.account, authority.root()).unwrap();
    assert_eq!(reopened.binding.schema, 2);
    assert_eq!(reopened.binding.epoch, legacy_binding.epoch);
    assert_eq!(
        fs::read(authority.directory.join("state.json")).unwrap(),
        state_before
    );
    assert!(reopened.binding.root_identity.3.is_some());
    reopened.operation().unwrap();
    let stale = Authority {
        binding: legacy_binding,
        ..authority.clone()
    };
    assert!(
        stale.admit().is_err(),
        "pre-migration authorities remain fenced"
    );
    assert_eq!(
        fs::read(authority.root().join("note.md")).unwrap(),
        b"Canonical bytes\r\n"
    );
}

#[test]
fn identity_2710_migration_preserves_unfinished_hold() {
    let (_temporary, authority) = fixture();
    let hold = authority.begin_drain("unfinished-operation").unwrap();
    drop(hold); // model a process exit; durable Draining must not become Open
    let state_before = fs::read(authority.directory.join("state.json")).unwrap();
    legacy(&authority);
    let reopened = Authority::open_in(&authority.account, authority.root()).unwrap();
    assert_eq!(
        fs::read(authority.directory.join("state.json")).unwrap(),
        state_before
    );
    assert!(reopened.admit().is_err());
    assert_eq!(reopened.state().unwrap().phase, Phase::Draining);
}

#[test]
fn identity_2710_migration_refuses_a_live_writer_then_retries() {
    let (_temporary, authority) = fixture();
    let lease = authority.admit().unwrap();
    let binding = legacy(&authority);
    assert!(Authority::open_in(&authority.account, authority.root()).is_err());
    assert_eq!(read::<Binding>(&authority.binding_path).unwrap(), binding);
    drop(lease);
    Authority::open_in(&authority.account, authority.root())
        .unwrap()
        .operation()
        .unwrap();
}

#[test]
fn identity_2710_real_root_or_authority_replacement_stays_refused() {
    let (temporary, authority) = fixture();
    let binding = legacy(&authority);
    fs::rename(authority.root(), temporary.path().join("previous-vault")).unwrap();
    fs::create_dir(authority.root()).unwrap();
    let error = Authority::open_in(&authority.account, authority.root()).unwrap_err();
    assert_eq!(replaced_root(&error).as_deref(), Some(authority.root()));
    assert_eq!(read::<Binding>(&authority.binding_path).unwrap(), binding);

    let (_temporary, authority) = fixture();
    let mut binding = legacy(&authority);
    binding.writers.1 += 1;
    persist(&authority.binding_path, &binding, false).unwrap();
    assert!(Authority::open_in(&authority.account, authority.root()).is_err());
    assert_eq!(read::<Binding>(&authority.binding_path).unwrap(), binding);
}

#[test]
fn identity_2710_other_volume_or_birth_identity_is_not_a_hint() {
    let (_temporary, authority) = fixture();
    let mut other = authority.binding.clone();
    other.root_identity.3.as_mut().unwrap()[0] ^= 1;
    persist(&authority.binding_path, &other, false).unwrap();
    assert!(Authority::open_in(&authority.account, authority.root()).is_err());
    let mut other = authority.binding.clone();
    other.root_identity.2 = Some(other.root_identity.2.unwrap() + 1);
    persist(&authority.binding_path, &other, false).unwrap();
    assert!(Authority::open_in(&authority.account, authority.root()).is_err());
}

#[test]
fn identity_2710_concurrent_migration_publishes_one_preserved_binding() {
    let (_temporary, authority) = fixture();
    let legacy_binding = legacy(&authority);
    let state_before = fs::read(authority.directory.join("state.json")).unwrap();
    let barrier = Arc::new(std::sync::Barrier::new(4));
    std::thread::scope(|scope| {
        for _ in 0..4 {
            let barrier = barrier.clone();
            let authority = &authority;
            scope.spawn(move || {
                barrier.wait();
                Authority::open_in(&authority.account, authority.root())
                    .unwrap()
                    .operation()
                    .unwrap();
            });
        }
    });
    let binding: Binding = read(&authority.binding_path).unwrap();
    assert_eq!(binding.schema, 2);
    assert_eq!(binding.epoch, legacy_binding.epoch);
    assert_eq!(
        fs::read(authority.directory.join("state.json")).unwrap(),
        state_before
    );
}

#[test]
fn identity_2710_reattach_same_root_after_all_device_hints_change() {
    let (_temporary, authority) = fixture();
    let mut changed = authority.binding.clone();
    for identity in identities(&mut changed) {
        identity.0 += 4096;
    }
    persist(&authority.binding_path, &changed, false).unwrap();
    Authority::rebind_in(&authority.account, authority.root())
        .unwrap()
        .operation()
        .unwrap();
}

#[test]
fn identity_2710_btrfs_snapshots_and_missing_birthtimes_stay_distinct() {
    // Snapshots can preserve inode and birthtime; the containing tree must differ.
    let a = Identity(60, 256, Some(123), Some([7; 16]), Some(257));
    let mut b = a.clone();
    b.0 = 64;
    assert_eq!(a, b);
    b.4 = Some(258);
    assert_ne!(a, b);
    b.4 = None;
    assert_ne!(a, b);

    let (_temporary, authority) = fixture();
    let mut binding = legacy(&authority);
    binding.root_identity.2 = None;
    persist(&authority.binding_path, &binding, false).unwrap();
    assert!(Authority::open_in(&authority.account, authority.root()).is_err());
    assert_eq!(read::<Binding>(&authority.binding_path).unwrap(), binding);
}

#[test]
fn identity_2710_filesystem_topology_must_survive_legacy_migration() {
    let old = Identity(60, 1, Some(1), None, None);
    let same_old_fs = Identity(60, 2, Some(2), None, None);
    let current = Identity(64, 1, Some(1), Some([7; 16]), Some(257));
    let other_fs = Identity(65, 2, Some(2), Some([8; 16]), Some(257));
    assert!(!identity_linux::legacy_filesystems_match(&[
        (&old, &current),
        (&same_old_fs, &other_fs)
    ]));
    let same_fs = Identity(64, 2, Some(2), Some([7; 16]), Some(257));
    assert!(identity_linux::legacy_filesystems_match(&[
        (&old, &current),
        (&same_old_fs, &same_fs)
    ]));
}

#[test]
fn identity_2710_promoted_legacy_child_migrates_when_it_returns() {
    let (temporary, parent) = fixture();
    let root = temporary.path().join("other-vault");
    let child = root.join("child");
    fs::create_dir_all(&child).unwrap();
    let authority = Authority::open_in(&parent.account, &child).unwrap();
    Authority::open_in(&parent.account, &root).unwrap();
    let old = legacy(&authority);
    let reopened = Authority::open_in(&parent.account, &child).unwrap();
    assert_eq!(reopened.root(), root);
    reopened.operation().unwrap();
    let upgraded = read::<Binding>(&authority.binding_path).unwrap();
    assert_eq!(upgraded.schema, BINDING_SCHEMA);
    assert_eq!(upgraded.epoch, old.epoch);
}

#[test]
fn identity_2710_deleted_legacy_folder_inside_a_promoted_child_does_not_block_it() {
    let (temporary, parent) = fixture();
    let root = temporary.path().join("other-vault");
    let child = root.join("child");
    let deep = child.join("deep");
    fs::create_dir_all(&deep).unwrap();
    let deep_authority = Authority::open_in(&parent.account, &deep).unwrap();
    let child_authority = Authority::open_in(&parent.account, &child).unwrap();
    assert_eq!(child_authority.root(), child);
    Authority::open_in(&parent.account, &root).unwrap();
    legacy(&child_authority);
    let deep_binding = legacy(&deep_authority);
    fs::remove_dir(&deep).unwrap();
    let reopened = Authority::open_in(&parent.account, &child).unwrap();
    reopened.operation().unwrap();
    assert_eq!(
        read::<Binding>(&child_authority.binding_path)
            .unwrap()
            .schema,
        BINDING_SCHEMA
    );
    // The deleted folder keeps its legacy record until it returns.
    assert_eq!(
        read::<Binding>(&deep_authority.binding_path).unwrap(),
        deep_binding
    );
}

const EXPORT: &str = "192.0.2.10:/srv/nfs/Vault";

/// Every identity on this thread comes from a simulated Linux mount-source volume until dropped.
struct SimulatedNetworkMount;
impl SimulatedNetworkMount {
    fn everywhere() -> Self {
        Self::mount("/".into(), "nfs4", EXPORT, None)
    }
    fn mount(
        prefix: PathBuf,
        fstype: &'static str,
        source: &'static str,
        backing: Option<PathBuf>,
    ) -> Self {
        identity_linux::SIMULATED_MOUNTS.with(|mounts| {
            mounts.borrow_mut().push(identity_linux::SimulatedMount {
                prefix,
                fstype,
                source,
                backing,
            })
        });
        Self
    }
}
impl Drop for SimulatedNetworkMount {
    fn drop(&mut self) {
        identity_linux::SIMULATED_MOUNTS.with(|mounts| mounts.borrow_mut().pop());
    }
}

#[test]
fn identity_3793_mount_source_admits_writers_across_remounts() {
    let _nfs = SimulatedNetworkMount::everywhere();
    let (_temporary, authority) = fixture();
    let current = identity(authority.root()).unwrap();
    assert!(current.is_mount_source());
    assert_eq!(current, identity(authority.root()).unwrap());
    authority.admit().unwrap();
    // Remounting an NFS export assigns a new st_dev; the mount source stays equal.
    let mut remounted = authority.binding.clone();
    for id in identities(&mut remounted) {
        id.0 += 1024;
    }
    persist(&authority.binding_path, &remounted, false).unwrap();
    let reopened = Authority::open_in(&authority.account, authority.root()).unwrap();
    {
        let _operation = reopened.operation().unwrap();
        fs::write(authority.root().join("note.md"), b"Edited on NFS\r\n").unwrap();
    }
    reopened.admit().unwrap();
    // Notes inside the vault resolve to the same scope.
    let nested = authority.root().join("folder");
    fs::create_dir(&nested).unwrap();
    let inside = Authority::open_in(&authority.account, &nested).unwrap();
    assert_eq!(inside.binding_path, authority.binding_path);
    assert_eq!(
        fs::read(authority.root().join("note.md")).unwrap(),
        b"Edited on NFS\r\n"
    );
}

#[test]
fn identity_3793_native_binding_does_not_accept_mount_source_volume() {
    let (_temporary, authority) = fixture();
    let _nfs = SimulatedNetworkMount::everywhere();
    assert!(Authority::open_in(&authority.account, authority.root()).is_err());
}

#[test]
fn identity_3793_second_mount_source_root_is_refused_while_one_is_registered() {
    let _nfs = SimulatedNetworkMount::everywhere();
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let export = base.join("by-ip");
    let vault = export.join("Vault");
    fs::create_dir_all(vault.join("Sub")).unwrap();
    fs::create_dir_all(export.join("Other")).unwrap();
    fs::write(vault.join("note.md"), b"Canonical bytes\r\n").unwrap();
    let account = base.join("account");
    let first = Authority::open_in(&account, &vault).unwrap();
    // The same export mounted again by hostname.
    let alias = base.join("by-hostname");
    fs::create_dir_all(alias.join("Vault").join("Sub")).unwrap();
    let _second_mount = SimulatedNetworkMount::mount(
        alias.clone(),
        "nfs4",
        "nas.example.test:/srv/nfs/Vault",
        Some(export.clone()),
    );
    let refused = |root: &Path| {
        let error = Authority::open_in(&account, root).unwrap_err();
        assert!(
            format!("{error:#}").contains("without a volume UUID"),
            "{}: {error:#}",
            root.display()
        );
        assert!(
            !account.join(format!("{}.json", key(root))).exists(),
            "{}: no second authority",
            root.display()
        );
    };
    refused(&alias.join("Vault")); // alias spelling of the same root
    refused(&alias.join("Vault").join("Sub")); // child through the alias
    refused(&export); // parent through the first mount
    refused(&export.join("Other")); // unrelated folder on the export
                                    // Same-path reopen still works.
    Authority::open_in(&account, &vault)
        .unwrap()
        .operation()
        .unwrap();
    // The first mount is gone: its binding still stands.
    fs::rename(&vault, base.join("unmounted")).unwrap();
    refused(&export.join("Other"));
    drop(first);
}
