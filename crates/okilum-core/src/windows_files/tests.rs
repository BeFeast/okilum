use super::*;
use std::fs;

fn fixture() -> (tempfile::TempDir, Directory) {
    let temp = tempfile::tempdir().unwrap();
    let directory = Directory::open(temp.path()).unwrap();
    (temp, directory)
}

#[test]
fn windows_network_vault_refusal_explains_read_only_and_what_works() {
    // Positive control: a local NTFS temp directory still opens for editing.
    let (_temp, _directory) = fixture();
    for share in [r"\\server\share\vault", r"\\?\UNC\server\share\vault"] {
        let Err(error) = Directory::open(Path::new(share)) else {
            panic!("{share} must be refused");
        };
        assert_eq!(
            error.downcast_ref::<UnsupportedLocation>(),
            Some(&UnsupportedLocation::Network),
            "{share}"
        );
        let text = error.to_string();
        assert!(
            text.contains("network drive") && text.contains("read-only"),
            "{text}"
        );
        assert!(text.contains("Open with default app"), "{text}");
        assert!(
            !text.contains("NTFS editing backend") && !text.contains("os error"),
            "{text}"
        );
    }
}

#[test]
fn windows_save_lossless_utf8_and_retained_preimage() {
    let (temp, directory) = fixture();
    for (n, source) in [
        "\u{feff}---\r\ntitle: Привет\r\n---\r\nשלום 🧠\r\n",
        "English without newline",
    ]
    .into_iter()
    .enumerate()
    {
        let name = format!("note-{n}.md");
        directory
            .create(OsStr::new(&name), source.as_bytes())
            .unwrap();
        let proposed = format!("{source}תוספת / added\r\n");
        let Replacement::Saved { preimage } = directory
            .replace(OsStr::new(&name), source.as_bytes(), proposed.as_bytes())
            .unwrap()
        else {
            panic!("expected an acknowledged native replacement");
        };
        assert_eq!(
            fs::read(temp.path().join(name)).unwrap(),
            proposed.as_bytes()
        );
        assert_eq!(fs::read(preimage).unwrap(), source.as_bytes());
    }
}

#[test]
fn windows_save_external_change_and_replacement_race_are_conflicts() {
    let (temp, directory) = fixture();
    let path = temp.path().join("note.md");
    directory.create(OsStr::new("note.md"), b"base").unwrap();
    fs::write(&path, b"external").unwrap();
    assert!(matches!(
        directory
            .replace(OsStr::new("note.md"), b"base", b"mine")
            .unwrap(),
        Replacement::Conflict
    ));
    assert_eq!(fs::read(&path).unwrap(), b"external");
    fs::write(&path, b"base").unwrap();
    let result = directory
        .replace_before(OsStr::new("note.md"), b"base", b"mine", || {
            // A competing atomic publisher can replace the name, even while the
            // checked inode denies in-place writes. Exercise that reachable race.
            fs::rename(&path, temp.path().join("external-old.md")).unwrap();
            fs::write(&path, [0xff, 0xfe]).unwrap();
        })
        .unwrap();
    let Replacement::ConflictAfterRestore { recovery } = result else {
        panic!("expected restored conflicting note and its proposal recovery path");
    };
    assert_eq!(fs::read(recovery).unwrap(), b"mine");
    assert_eq!(fs::read(&path).unwrap(), [0xff, 0xfe]);
    assert!(
        fs::read_dir(temp.path())
            .unwrap()
            .any(|entry| fs::read(entry.unwrap().path()).is_ok_and(|bytes| bytes == b"mine")),
        "the proposed version remains recoverable"
    );
}

#[test]
fn windows_save_sharing_violation_keeps_source_and_proposed_bytes() {
    let (temp, directory) = fixture();
    let path = temp.path().join("note.md");
    directory.create(OsStr::new("note.md"), b"base").unwrap();
    let blocker = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(&path)
        .unwrap();
    let started = std::time::Instant::now();
    assert!(directory
        .replace(OsStr::new("note.md"), b"base", b"mine")
        .is_err());
    assert!(
        started.elapsed() >= Duration::from_millis(300),
        "sharing retry positive control"
    );
    assert_eq!(fs::read(&path).unwrap(), b"base");
    assert!(fs::read_dir(temp.path())
        .unwrap()
        .any(|entry| fs::read(entry.unwrap().path()).is_ok_and(|bytes| bytes == b"mine")));
    drop(blocker);
    assert!(matches!(
        directory
            .replace(OsStr::new("note.md"), b"base", b"mine")
            .unwrap(),
        Replacement::Saved { .. }
    ));
}

#[test]
fn windows_save_crash_before_acknowledgement_retains_draft_and_preimage() {
    let (temp, directory) = fixture();
    directory.create(OsStr::new("note.md"), b"base").unwrap();
    // The shared editor will own this journal. Here the native primitives
    // establish its persistence before publication and preserve the old note.
    directory
        .create(
            OsStr::new("draft.json"),
            br#"{"base":"base","text":"mine"}"#,
        )
        .unwrap();
    let Replacement::Saved { preimage } = directory
        .replace(OsStr::new("note.md"), b"base", b"mine")
        .unwrap()
    else {
        panic!("save");
    };
    drop(directory);
    let reopened = Directory::open(temp.path()).unwrap();
    assert_eq!(fs::read(temp.path().join("note.md")).unwrap(), b"mine");
    assert_eq!(
        fs::read(temp.path().join("draft.json")).unwrap(),
        br#"{"base":"base","text":"mine"}"#
    );
    assert_eq!(fs::read(preimage).unwrap(), b"base");
    drop(reopened);
}

#[test]
fn windows_save_create_and_rename_never_overwrite() {
    let (temp, directory) = fixture();
    directory.create(OsStr::new("a.md"), b"A").unwrap();
    directory.create(OsStr::new("b.md"), b"B").unwrap();
    assert!(directory
        .create(OsStr::new("b.md"), b"replacement")
        .is_err());
    assert!(directory
        .rename(OsStr::new("a.md"), &directory, OsStr::new("b.md"), b"A")
        .is_err());
    assert_eq!(fs::read(temp.path().join("a.md")).unwrap(), b"A");
    assert_eq!(fs::read(temp.path().join("b.md")).unwrap(), b"B");
    directory
        .rename(OsStr::new("a.md"), &directory, OsStr::new("שלום.md"), b"A")
        .unwrap();
    assert_eq!(fs::read(temp.path().join("שלום.md")).unwrap(), b"A");
    for name in [
        "CON.md",
        "note.md:stream",
        "note.md.",
        "LPT¹.md",
        "../escape.md",
    ] {
        assert!(
            directory.create(OsStr::new(name), b"unsafe").is_err(),
            "{name}"
        );
    }
}

#[test]
fn windows_save_parent_identity_hardlinks_and_readonly_fail_closed() {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().join("parent");
    let folder = parent.join("folder");
    fs::create_dir_all(&folder).unwrap();
    let directory = Directory::open(&folder).unwrap();
    for ancestor in [&folder, &parent] {
        let error = fs::rename(ancestor, temp.path().join("moved")).unwrap_err();
        assert_eq!(
            error.raw_os_error(),
            Some(ERROR_SHARING_VIOLATION as i32),
            "ancestor handle excludes parent rename: {error}"
        );
        let error = OpenOptions::new()
            .access_mode(DELETE)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(ancestor)
            .unwrap_err();
        assert_eq!(
            error.raw_os_error(),
            Some(ERROR_SHARING_VIOLATION as i32),
            "ancestor handle excludes delete access: {error}"
        );
        // Publication needs a writable parent handle in this same process.
        // The guard must deny DELETE sharing, while allowing this open.
        let writer = OpenOptions::new()
            .write(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(ancestor)
            .expect("ancestor guard must allow our writable parent open");
        drop(writer);
    }
    directory.create(OsStr::new("note.md"), b"base").unwrap();
    let path = folder.join("note.md");
    match fs::hard_link(&path, folder.join("alias.md")) {
        Ok(()) => {
            assert!(directory
                .replace(OsStr::new("note.md"), b"base", b"mine")
                .is_err());
            fs::remove_file(folder.join("alias.md")).unwrap();
        }
        Err(error) if directory.refs && matches!(error.raw_os_error(), Some(1 | 50)) => {
            diagnostic_error!("SKIP hardlink capability only: this ReFS version does not support hardlinks: {error}");
        }
        Err(error) => panic!("hardlink capability failed: {error}"),
    }
    let original = fs::metadata(&path).unwrap().permissions();
    let mut permissions = original.clone();
    permissions.set_readonly(true);
    fs::set_permissions(&path, permissions.clone()).unwrap();
    assert!(directory
        .replace(OsStr::new("note.md"), b"base", b"mine")
        .is_err());
    assert_eq!(fs::read(&path).unwrap(), b"base");
    fs::set_permissions(&path, original).unwrap();
    drop(directory);
    fs::rename(&parent, temp.path().join("moved")).unwrap();
    assert_eq!(
        fs::read(temp.path().join("moved/folder/note.md")).unwrap(),
        b"base",
        "rename succeeds after releasing the ancestor guard"
    );
}

#[test]
fn windows_save_preserves_hidden_attributes() {
    let (temp, directory) = fixture();
    directory.create(OsStr::new("note.md"), b"base").unwrap();
    let path = temp.path().join("note.md");
    let text = wide(&path).unwrap();
    assert_ne!(
        unsafe {
            SetFileAttributesW(
                text.as_ptr(),
                FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_ARCHIVE,
            )
        },
        0
    );
    assert!(matches!(
        directory
            .replace(OsStr::new("note.md"), b"base", b"mine")
            .unwrap(),
        Replacement::Saved { .. }
    ));
    assert_ne!(
        unsafe { GetFileAttributesW(text.as_ptr()) } & FILE_ATTRIBUTE_HIDDEN,
        0
    );
}

#[derive(Debug, PartialEq, Eq)]
struct Permissions {
    owner: Vec<u8>,
    group: Vec<u8>,
    dacl_present: bool,
    dacl_protected: bool,
    // None distinguishes a null DACL (unrestricted) from an empty DACL.
    // ACE order, masks, flags and SIDs all affect access and must match.
    aces: Option<Vec<Vec<u8>>>,
}

fn permissions(path: &Path) -> Permissions {
    use windows_sys::Win32::Security::{
        GetAce, GetFileSecurityW, GetLengthSid, GetSecurityDescriptorControl,
        GetSecurityDescriptorDacl, GetSecurityDescriptorGroup, GetSecurityDescriptorOwner,
        IsValidSid, ACE_HEADER, DACL_SECURITY_INFORMATION, GROUP_SECURITY_INFORMATION,
        OWNER_SECURITY_INFORMATION, SE_DACL_PROTECTED,
    };
    let requested =
        DACL_SECURITY_INFORMATION | OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION;
    let text = wide(path).unwrap();
    let mut size = 0;
    unsafe {
        GetFileSecurityW(text.as_ptr(), requested, std::ptr::null_mut(), 0, &mut size);
    }
    assert!(size > 0, "DACL size positive control");
    let mut bytes = vec![0; size as usize];
    assert_ne!(
        unsafe {
            GetFileSecurityW(
                text.as_ptr(),
                requested,
                bytes.as_mut_ptr().cast(),
                size,
                &mut size,
            )
        },
        0
    );
    let descriptor = bytes.as_mut_ptr().cast();
    let mut owner = std::ptr::null_mut();
    let mut group = std::ptr::null_mut();
    let mut defaulted = 0;
    let mut present = 0;
    let mut control = 0;
    let mut revision = 0;
    let mut acl = std::ptr::null_mut();
    unsafe {
        assert_ne!(
            GetSecurityDescriptorOwner(descriptor, &mut owner, &mut defaulted),
            0
        );
        assert_ne!(
            GetSecurityDescriptorGroup(descriptor, &mut group, &mut defaulted),
            0
        );
        assert_ne!(
            GetSecurityDescriptorControl(descriptor, &mut control, &mut revision),
            0
        );
        assert_ne!(
            GetSecurityDescriptorDacl(descriptor, &mut present, &mut acl, &mut defaulted),
            0
        );
        assert_ne!(IsValidSid(owner), 0);
        assert_ne!(IsValidSid(group), 0);
        let aces = if acl.is_null() {
            None
        } else {
            let mut aces = Vec::new();
            for index in 0..u32::from((*acl).AceCount) {
                let mut ace = std::ptr::null_mut();
                assert_ne!(GetAce(acl, index, &mut ace), 0);
                let size = usize::from((*ace.cast::<ACE_HEADER>()).AceSize);
                assert!(size >= std::mem::size_of::<ACE_HEADER>());
                aces.push(std::slice::from_raw_parts(ace.cast::<u8>(), size).to_vec());
            }
            Some(aces)
        };
        Permissions {
            owner: std::slice::from_raw_parts(owner.cast::<u8>(), GetLengthSid(owner) as usize)
                .to_vec(),
            group: std::slice::from_raw_parts(group.cast::<u8>(), GetLengthSid(group) as usize)
                .to_vec(),
            dacl_present: present != 0,
            dacl_protected: control & SE_DACL_PROTECTED != 0,
            // SE_DACL_AUTO_INHERITED records Windows inheritance processing,
            // not a grant or the protected/unprotected inheritance policy.
            aces,
        }
    }
}

#[test]
fn windows_save_preserves_custom_dacl_in_source_and_recovery() {
    use windows_sys::Win32::Security::{
        Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW, SetFileSecurityW,
        PROTECTED_DACL_SECURITY_INFORMATION,
    };
    let (temp, directory) = fixture();
    directory.create(OsStr::new("note.md"), b"base").unwrap();
    let path = temp.path().join("note.md");
    // Owner Rights gets full access; System only read access. This protected
    // DACL deliberately differs from the test directory's inherited grants.
    let text: Vec<_> = "D:P(A;;FA;;;OW)(A;;FR;;;SY)"
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let mut raw = std::ptr::null_mut();
    assert_ne!(
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                text.as_ptr(),
                1,
                &mut raw,
                std::ptr::null_mut(),
            )
        },
        0
    );
    // The converter allocated raw with LocalAlloc; the Descriptor owns it now.
    let descriptor = unsafe { Descriptor::from_raw(raw) };
    let name = wide(&path).unwrap();
    assert_ne!(
        unsafe {
            SetFileSecurityW(
                name.as_ptr(),
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                descriptor.as_ptr(),
            )
        },
        0
    );
    let before = permissions(&path);
    assert!(before.dacl_protected, "protected DACL positive control");
    assert_ne!(
        before,
        permissions(temp.path()),
        "custom ACL positive control"
    );
    let plan = directory
        .prepare_replace(OsStr::new("note.md"), b"base", b"mine")
        .unwrap()
        .unwrap();
    assert_eq!(
        permissions(plan.prepared_path()),
        before,
        "proposed bytes retain the source permissions before publication"
    );
    let Replacement::Saved { preimage } = plan.commit().unwrap() else {
        panic!("native save");
    };
    assert_eq!(permissions(&path), before);
    assert_eq!(permissions(&preimage), before);
}

#[test]
fn windows_save_reparse_source_and_parent_are_refused() {
    let temp = tempfile::tempdir().unwrap();
    let outside = temp.path().join("outside");
    let vault = temp.path().join("vault");
    fs::create_dir(&outside).unwrap();
    fs::create_dir(&vault).unwrap();
    fs::write(outside.join("original.md"), b"outside").unwrap();
    let junction = temp.path().join("junction");
    let status = std::process::Command::new("cmd.exe")
        .args(["/C", "mklink", "/J"])
        .arg(&junction)
        .arg(&outside)
        .status()
        .unwrap();
    assert!(status.success(), "native junction positive control");
    assert!(Directory::open(&junction).is_err());
    let directory = Directory::open(&vault).unwrap();
    std::os::windows::fs::symlink_file(outside.join("original.md"), vault.join("link.md")).expect(
        "native symbolic-link positive control requires Windows developer/admin privileges",
    );
    assert!(directory
        .replace(OsStr::new("link.md"), b"outside", b"mine")
        .is_err());
    assert_eq!(fs::read(outside.join("original.md")).unwrap(), b"outside");
    fs::remove_dir(&junction).unwrap();
}

#[test]
fn windows_save_cloud_tags_allow_resident_files_without_path_redirection() {
    for variant in 0..=15 {
        let tag = IO_REPARSE_TAG_CLOUD | (variant << 12);
        assert!(resident_cloud(tag, FILE_ATTRIBUTE_REPARSE_POINT, false));
        for unavailable in [
            FILE_ATTRIBUTE_OFFLINE,
            FILE_ATTRIBUTE_RECALL_ON_OPEN,
            FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
        ] {
            assert!(!resident_cloud(
                tag,
                FILE_ATTRIBUTE_REPARSE_POINT | unavailable,
                false
            ));
            assert!(resident_cloud(
                tag,
                FILE_ATTRIBUTE_REPARSE_POINT | unavailable,
                true
            ));
        }
    }
    // Name-surrogate tags and unknown non-surrogate tags fail closed.
    assert!(!resident_cloud(
        0xA000000C,
        FILE_ATTRIBUTE_REPARSE_POINT,
        false
    ));
    assert!(!resident_cloud(
        0xA0000003,
        FILE_ATTRIBUTE_REPARSE_POINT,
        true
    ));
    assert!(!resident_cloud(
        0x80000021,
        FILE_ATTRIBUTE_REPARSE_POINT,
        false
    ));
}

#[test]
fn windows_vault_mutation_admits_resident_cloud_folders_and_refuses_redirection() {
    // OneDrive/iCloud folders inside a vault carry CLOUD tags, also when
    // their contents are not downloaded; structural changes must accept them.
    for variant in 0..=15 {
        let tag = IO_REPARSE_TAG_CLOUD | (variant << 12);
        for state in [
            0,
            FILE_ATTRIBUTE_OFFLINE,
            FILE_ATTRIBUTE_RECALL_ON_OPEN,
            FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
        ] {
            assert!(real_directory(
                FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT | state,
                tag
            ));
        }
    }
    assert!(real_directory(FILE_ATTRIBUTE_DIRECTORY, 0));
    // Symbolic links, junctions and unknown tags stay refused.
    for tag in [0xA000000C, 0xA0000003, 0x80000021] {
        assert!(!real_directory(
            FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT,
            tag
        ));
    }

    // Native controls through the mutation preflight: a plain folder passes,
    // a junction (no privilege needed) is still refused with the folder text.
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let outside = root.join("outside");
    let vault = root.join("vault");
    fs::create_dir_all(vault.join("Plain")).unwrap();
    fs::create_dir(&outside).unwrap();
    // Join per component: cmd.exe reads a "/Junction" suffix as a switch.
    let status = std::process::Command::new("cmd.exe")
        .args(["/C", "mklink", "/J"])
        .arg(vault.join("Junction"))
        .arg(&outside)
        .status()
        .unwrap();
    assert!(status.success(), "native junction positive control");
    assert!(is_real_directory(&vault.join("Plain")).unwrap());
    assert!(!is_real_directory(&vault.join("Junction")).unwrap());
    crate::vault_mutation::validate_directories(&vault, Path::new("Plain"), false).unwrap();
    let error =
        crate::vault_mutation::validate_directories(&vault, Path::new("Junction/New"), true)
            .unwrap_err();
    assert!(
        error.to_string().contains("Choose a real folder"),
        "{error:#}"
    );
    fs::remove_dir(vault.join("Junction")).unwrap();
}

#[test]
fn windows_save_last_moment_symlink_cannot_modify_its_target() {
    let (temp, directory) = fixture();
    let path = temp.path().join("note.md");
    let outside = temp.path().join("outside.md");
    fs::write(&outside, b"outside").unwrap();
    directory.create(OsStr::new("note.md"), b"base").unwrap();
    let result = directory.replace_before(OsStr::new("note.md"), b"base", b"mine", || {
        fs::rename(&path, temp.path().join("old.md")).unwrap();
        std::os::windows::fs::symlink_file(&outside, &path)
            .expect("native symbolic-link positive control");
    });
    assert!(!matches!(result, Ok(Replacement::Saved { .. })));
    assert_eq!(fs::read(&outside).unwrap(), b"outside");
    assert_eq!(fs::read(temp.path().join("old.md")).unwrap(), b"base");
}

#[path = "tests/owner.rs"]
mod owner;

#[test]
fn windows_sync_create_preserving_keeps_captured_bytes_dacl_and_a_racing_destination() {
    use windows_sys::Win32::Security::{
        Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW, SetFileSecurityW,
        PROTECTED_DACL_SECURITY_INFORMATION,
    };
    let (temp, directory) = fixture();
    let captured = OsStr::new(".okilum-save-first-sync-original");
    directory.create(captured, &[0, 255, 42]).unwrap();
    let retained = directory.child(captured).unwrap();
    let text: Vec<_> = "D:P(A;;FA;;;OW)(A;;FR;;;SY)"
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let mut raw = std::ptr::null_mut();
    assert_ne!(
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                text.as_ptr(),
                1,
                &mut raw,
                std::ptr::null_mut(),
            )
        },
        0
    );
    // The converter allocated raw with LocalAlloc; the Descriptor owns it now.
    let descriptor = unsafe { Descriptor::from_raw(raw) };
    assert_ne!(
        unsafe {
            SetFileSecurityW(
                wide(&retained).unwrap().as_ptr(),
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                descriptor.as_ptr(),
            )
        },
        0
    );
    let original_security = permissions(&retained);
    assert!(original_security.dacl_protected);
    assert_ne!(original_security, permissions(temp.path()));
    let canonical = OsStr::new("different.md");
    directory
        .create_preserving(canonical, b"other version\r\n", Some(captured))
        .unwrap();
    let path = directory.child(canonical).unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"other version\r\n");
    assert_eq!(permissions(&path), original_security);
    assert_eq!(fs::read(&retained).unwrap(), [0, 255, 42]);
    assert_eq!(permissions(&retained), original_security);
    assert!(directory
        .create_preserving(canonical, b"must not replace", Some(captured))
        .is_err());
    assert_eq!(fs::read(&path).unwrap(), b"other version\r\n");
    assert_eq!(fs::read(&retained).unwrap(), [0, 255, 42]);
}

#[test]
fn windows_save_named_streams_and_refs_integrity_policy_survive_replacement() {
    let (temp, directory) = fixture();
    directory.create(OsStr::new("note.md"), b"base").unwrap();
    let note = temp.path().join("note.md");
    let stream = temp.path().join("note.md:qa-stream");
    fs::write(&stream, b"retained stream").unwrap();
    if directory.refs {
        // Per-file policy deliberately differs from the parent/default.
        let handle = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&note)
            .unwrap();
        set_integrity(&handle, 0, 0).unwrap();
    }
    let policy = directory
        .refs
        .then(|| integrity(&File::open(&note).unwrap()).unwrap());
    let Replacement::Saved { preimage } = directory
        .replace(OsStr::new("note.md"), b"base", b"mine")
        .unwrap()
    else {
        panic!("save")
    };
    assert_eq!(fs::read(&stream).unwrap(), b"retained stream");
    assert_eq!(fs::read(&preimage).unwrap(), b"base");
    if let Some(before) = policy {
        for path in [&note, &preimage] {
            let after = integrity(&File::open(path).unwrap()).unwrap();
            assert_eq!(
                (before.ChecksumAlgorithm, before.Flags),
                (after.ChecksumAlgorithm, after.Flags)
            );
        }
    }
}

#[test]
fn windows_full_identity_does_not_alias_the_high_64_bits_or_legacy_records() {
    let a = Identity::Full {
        volume: 1,
        file: [0; 16],
    };
    let mut file = [0; 16];
    file[15] = 1;
    let b = Identity::Full { volume: 1, file };
    assert_ne!(a, b);
    assert_ne!(a, Identity::Legacy((1, 0)));
    assert_eq!(
        serde_json::from_slice::<Identity>(&serde_json::to_vec(&b).unwrap()).unwrap(),
        b
    );
    assert_eq!(
        serde_json::from_str::<Identity>("[1,0]").unwrap(),
        Identity::Legacy((1, 0))
    );
}

#[test]
fn windows_read_only_inventory_does_not_require_mutation_identity() {
    // The native lane also runs this with TEMP on a real exFAT VHDX. The
    // unmodified scan fails there while attempting FileIdInfo registration.
    let root = tempfile::tempdir().unwrap();
    let note = root.path().join("note.md");
    fs::write(&note, "# Read-only inventory\r\n").unwrap();
    let admission = Directory::open(root.path());
    let vault = crate::vault::Vault::scan_metadata(root.path()).unwrap();
    assert_eq!(vault.notes.len(), 1);
    assert_eq!(vault.notes[0].path, "note.md");
    assert_eq!(fs::read(&note).unwrap(), b"# Read-only inventory\r\n");
    if let Err(error) = admission {
        assert!(error.downcast_ref::<UnsupportedLocation>().is_some());
        assert!(okilum_write_authority::Authority::for_root(root.path()).is_err());
    }
}

#[test]
fn windows_inventory_reads_root_alias_without_relaxing_mutation_admission() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("target");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("note.md"), b"# Readable alias\r\n").unwrap();
    let alias = temp.path().join("alias");
    std::os::windows::fs::symlink_dir(&root, &alias).unwrap();
    assert!(Directory::open(&alias).is_err());
    let vault = crate::vault::Vault::scan_metadata(&alias).unwrap();
    assert_eq!(vault.notes.len(), 1);
    assert_eq!(vault.notes[0].path, "note.md");
    assert_eq!(
        fs::read(root.join("note.md")).unwrap(),
        b"# Readable alias\r\n"
    );
    assert!(Directory::open(&alias).is_err());
}

/// #2817: a readable note whose DACL denies writing (read-only attribute
/// unset) is not replaceable; the probe writes nothing.
#[test]
fn windows_can_replace_follows_the_dacl_not_only_the_attribute() {
    use windows_sys::Win32::Security::{
        Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW, SetFileSecurityW,
        PROTECTED_DACL_SECURITY_INFORMATION,
    };
    let (temp, directory) = fixture();
    directory.create(OsStr::new("note.md"), b"base").unwrap();
    directory.create(OsStr::new("open.md"), b"open").unwrap();
    let path = temp.path().join("note.md");
    assert!(
        can_replace(&temp.path().join("open.md")).unwrap(),
        "positive control"
    );
    // Owner Rights and System may only read the note.
    let text: Vec<_> = "D:P(A;;FR;;;OW)(A;;FR;;;SY)"
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let mut raw = std::ptr::null_mut();
    assert_ne!(
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                text.as_ptr(),
                1,
                &mut raw,
                std::ptr::null_mut(),
            )
        },
        0
    );
    // The converter allocated raw with LocalAlloc; the Descriptor owns it now.
    let descriptor = unsafe { Descriptor::from_raw(raw) };
    let name = wide(&path).unwrap();
    assert_ne!(
        unsafe {
            SetFileSecurityW(
                name.as_ptr(),
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                descriptor.as_ptr(),
            )
        },
        0
    );
    assert!(!fs::metadata(&path).unwrap().permissions().readonly());
    assert_eq!(fs::read(&path).unwrap(), b"base", "still readable");
    assert!(!can_replace(&path).unwrap(), "the DACL refuses replacement");
    assert_eq!(fs::read(&path).unwrap(), b"base");
}
