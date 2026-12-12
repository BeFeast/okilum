//! Linux device numbers (notably btrfs anonymous devices) are boot-local hints.
//! Read filesystem identity and inode/birthtime from the same no-follow handle.
use super::*;
use std::os::{
    fd::AsRawFd,
    unix::fs::{MetadataExt, OpenOptionsExt},
};

#[derive(Clone, Debug, Serialize, Deserialize, Eq)]
pub struct Identity(
    pub(super) u64,
    pub(super) u64,
    #[serde(default)] pub(super) Option<u64>,
    #[serde(default)] pub(super) Option<[u8; 16]>,
    #[serde(default)] pub(super) Option<u64>, // btrfs subvolume tree ID
);
impl PartialEq for Identity {
    fn eq(&self, other: &Self) -> bool {
        match (self.3, other.3) {
            (Some(a), Some(b)) => (a, self.1, self.2, self.4) == (b, other.1, other.2, other.4),
            _ => {
                (self.0, self.1, self.2, self.3, self.4)
                    == (other.0, other.1, other.2, other.3, other.4)
            }
        }
    }
}
impl Identity {
    pub(super) fn legacy_matches(&self, current: &Self) -> bool {
        self.3.is_none()
            && current.3.is_some()
            && self.1 == current.1
            && self.2.is_some()
            && self.2 == current.2
    }
    /// A mount-source identity from a volume whose `f_fsid` is zero (e.g. Linux NFSv4).
    pub(super) fn is_mount_source(&self) -> bool {
        self.3.is_some_and(|uuid| uuid[..4] == MOUNT_SOURCE_MARKER)
    }
}

/// First four bytes of a mount-source volume digest (matches macOS #3202).
const MOUNT_SOURCE_MARKER: [u8; 4] = *b"OKmt";

// Schema 1 did not store a filesystem UUID. Besides the inode/birthtime proof,
// retain its same-filesystem relationships across all five independent objects.
// Once migrated, UUID/subvolume equality is mandatory on every validation.
pub(super) fn legacy_filesystems_match(pairs: &[(&Identity, &Identity)]) -> bool {
    pairs.iter().all(|(old, current)| {
        pairs.iter().all(|(other_old, other_current)| {
            old.0 != other_old.0 || (current.3, current.4) == (other_current.3, other_current.4)
        })
    })
}

pub(super) fn read(path: &Path) -> Result<Identity> {
    let handle = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)?;
    #[cfg(test)]
    if let Some((backing, fstype, source)) = simulated_mount(path) {
        let handle = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(backing)?;
        return from_file_with(&handle, |_| {
            mount_source_digest(fstype.as_bytes(), source.as_bytes())
        });
    }
    from_file(&handle)
}

/// Test-only network mounts on this thread: identities of paths under `prefix`
/// carry a mount-source digest instead of a native `f_fsid`. With `backing`,
/// the prefix is another spelling of that directory, as a second mount of the
/// same export would be; identities then read the backing object.
#[cfg(test)]
pub(super) struct SimulatedMount {
    pub prefix: PathBuf,
    pub fstype: &'static str,
    pub source: &'static str,
    pub backing: Option<PathBuf>,
}
#[cfg(test)]
thread_local! {
    pub(super) static SIMULATED_MOUNTS: std::cell::RefCell<Vec<SimulatedMount>> =
        const { std::cell::RefCell::new(Vec::new()) };
}
#[cfg(test)]
fn simulated_mount(path: &Path) -> Option<(PathBuf, &'static str, &'static str)> {
    SIMULATED_MOUNTS.with(|mounts| {
        let mounts = mounts.borrow();
        let mount = mounts
            .iter()
            .filter(|mount| path.starts_with(&mount.prefix))
            .max_by_key(|mount| mount.prefix.as_os_str().len())?;
        let backing = match &mount.backing {
            Some(backing) => backing.join(path.strip_prefix(&mount.prefix).ok()?),
            None => path.to_path_buf(),
        };
        Some((backing, mount.fstype, mount.source))
    })
}

/// Stable persisted identity; callers retain their own descriptor/path guards.
pub fn from_file(handle: &File) -> Result<Identity> {
    let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstatfs(handle.as_raw_fd(), &mut stat) } != 0 {
        return Err(std::io::Error::last_os_error())
            .context("Cannot read writer filesystem identity");
    }
    // Linux fsid_t is two native 32-bit words. Encode explicitly for durable JSON.
    let fsid: [i32; 2] = unsafe { std::mem::transmute(stat.f_fsid) };
    if fsid == [0; 2] {
        // Linux kernel NFS/SMB mounts can report a zero `f_fsid`. Identify
        // allowlisted network filesystems by their fd-scoped mountinfo
        // `(fstype, mount_source)`, matching macOS (#3202).
        return from_file_with(handle, mount_source_identity);
    }
    let meta = handle.metadata()?;
    let mut filesystem = [0; 16];
    #[allow(clippy::unnecessary_cast)] // f_type is 32-bit on 32-bit Linux.
    let filesystem_type = stat.f_type as i64;
    filesystem[..8].copy_from_slice(&filesystem_type.to_le_bytes());
    filesystem[8..12].copy_from_slice(&fsid[0].to_le_bytes());
    filesystem[12..].copy_from_slice(&fsid[1].to_le_bytes());
    let subvolume = if stat.f_type == 0x9123683e {
        // Full btrfs filesystem UUID and subvolume ID: snapshots can share inode
        // numbers AND birthtimes. Both queries are unprivileged and fd-scoped.
        #[repr(C)]
        struct FsInfo {
            max_id: u64,
            num_devices: u64,
            fsid: [u8; 16],
            remaining: [u8; 992],
        }
        #[repr(C)]
        struct Lookup {
            treeid: u64,
            objectid: u64,
            name: [u8; 4080],
        }
        let mut info: FsInfo = unsafe { std::mem::zeroed() };
        let mut lookup: Lookup = unsafe { std::mem::zeroed() };
        // BTRFS_FIRST_FREE_OBJECTID requests only the containing subvolume ID,
        // without a privileged path lookup (linux/btrfs.h).
        lookup.objectid = 256;
        let fs_info = rustix::ioctl::opcode::read::<FsInfo>(0x94, 31);
        let ino_lookup = rustix::ioctl::opcode::read_write::<Lookup>(0x94, 18);
        if unsafe { libc::ioctl(handle.as_raw_fd(), fs_info as _, &mut info) } != 0
            || unsafe { libc::ioctl(handle.as_raw_fd(), ino_lookup as _, &mut lookup) } != 0
        {
            return Err(std::io::Error::last_os_error())
                .context("Cannot read stable btrfs filesystem/subvolume identity");
        }
        ensure!(
            info.fsid != [0; 16] && lookup.treeid != 0,
            "Invalid btrfs identity"
        );
        filesystem = info.fsid;
        Some(lookup.treeid)
    } else {
        None
    };
    Ok(Identity(
        meta.dev(),
        meta.ino(),
        meta.created()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .and_then(|time| u64::try_from(time.as_nanos()).ok()),
        Some(filesystem),
        subvolume,
    ))
}

fn from_file_with(
    handle: &File,
    mount_source: impl FnOnce(&File) -> Result<[u8; 16]>,
) -> Result<Identity> {
    let meta = handle.metadata()?;
    let filesystem = mount_source(handle)?;
    Ok(Identity(
        meta.dev(),
        meta.ino(),
        meta.created()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .and_then(|time| u64::try_from(time.as_nanos()).ok()),
        Some(filesystem),
        None,
    ))
}

fn mount_source_identity(handle: &File) -> Result<[u8; 16]> {
    let fdinfo = std::fs::read_to_string(format!("/proc/self/fdinfo/{}", handle.as_raw_fd()))
        .context("Stable writer filesystem identity is unavailable")?;
    let mnt_id =
        parse_fdinfo_mnt_id(&fdinfo).context("Stable writer filesystem identity is unavailable")?;
    let mountinfo = std::fs::read_to_string("/proc/self/mountinfo")
        .context("Stable writer filesystem identity is unavailable")?;
    let (fstype, source) = parse_mountinfo_source(&mountinfo, mnt_id)
        .context("Stable writer filesystem identity is unavailable")?;
    mount_source_digest(fstype.as_bytes(), source.as_bytes())
}

fn parse_fdinfo_mnt_id(fdinfo: &str) -> Option<u64> {
    fdinfo.lines().find_map(|line| {
        line.strip_prefix("mnt_id:")
            .and_then(|rest| rest.trim().parse::<u64>().ok())
    })
}

/// Restrict the zero-`f_fsid` mount-source fallback to Linux kernel NFS/SMB
/// mounts. FUSE filesystems (sshfs, rclone, gvfs, gocryptfs) also report a
/// zero `f_fsid` but often reassign inodes across remounts, so they stay
/// refused rather than entering the mount-source path (#3793).
fn is_supported_mount_source_fstype(fstype: &str) -> bool {
    matches!(fstype, "nfs" | "nfs4" | "cifs" | "smb3")
}

fn parse_mountinfo_source(mountinfo: &str, target_mnt_id: u64) -> Option<(&str, &str)> {
    mountinfo.lines().find_map(|line| {
        let mut fields = line.split_ascii_whitespace();
        let mnt_id: u64 = fields.next()?.parse().ok()?;
        if mnt_id != target_mnt_id {
            return None;
        }
        // Skip parent_id, major:minor, root, mount_point, mount_options (fields 2..=6).
        // Paths in mountinfo escape spaces as `\040`, so each field is one token.
        for _ in 0..5 {
            fields.next()?;
        }
        // Skip zero or more optional fields up to the single `-` separator.
        fields.find(|&field| field == "-")?;
        let fstype = fields.next()?;
        if !is_supported_mount_source_fstype(fstype) {
            return None;
        }
        let source = fields.next()?;
        Some((fstype, source))
    })
}

pub(super) fn mount_source_digest(filesystem: &[u8], source: &[u8]) -> Result<[u8; 16]> {
    ensure!(
        !filesystem.is_empty() && !source.is_empty(),
        "Stable writer filesystem identity is unavailable"
    );
    let digest = |parts: &[&[u8]]| {
        let mut digest = Sha256::new();
        digest.update(b"okilum-writer-mount-source-v1\0");
        for part in parts {
            digest.update(part);
            digest.update(b"\0");
        }
        digest.finalize()
    };
    let mut volume = [0; 16];
    volume[..4].copy_from_slice(&MOUNT_SOURCE_MARKER);
    volume[4..8].copy_from_slice(&digest(&[filesystem])[..4]);
    volume[8..].copy_from_slice(&digest(&[filesystem, source])[..8]);
    Ok(volume)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_fdinfo_mnt_id_and_mountinfo_nfs4_source() {
        let fdinfo = "pos:\t0\nflags:\t02100000\nmnt_id:\t412\nino:\t1\n";
        let mnt_id = parse_fdinfo_mnt_id(fdinfo).unwrap();
        assert_eq!(mnt_id, 412);
        let mountinfo = "\
22 1 8:2 / / rw,relatime shared:1 - ext4 /dev/sda2 rw
412 22 0:61 / /home/god/work/mnt-nfs rw,relatime shared:240 - nfs4 127.0.0.1:/export rw,vers=4.2
";
        assert_eq!(
            parse_mountinfo_source(mountinfo, mnt_id),
            Some(("nfs4", "127.0.0.1:/export"))
        );
        assert_eq!(parse_mountinfo_source(mountinfo, 999), None);
    }

    #[test]
    fn mountinfo_parser_restricts_fstype_and_handles_escapes_and_optional_fields() {
        let mountinfo = "\
22 1 8:2 / / rw,relatime shared:1 - ext4 /dev/sda2 rw
412 22 0:61 / /mnt/My\\040Share rw,relatime shared:240 master:12 propagate_from:3 - nfs4 127.0.0.1:/export/My\\040Vault rw,vers=4.2
413 22 0:62 / /mnt/plain rw,relatime - nfs 192.0.2.1:/srv/notes rw,vers=3
414 22 0:63 / /mnt/smb-share rw,relatime shared:241 unbindable - cifs //192.0.2.2/Team\\040Vault rw
415 22 0:64 / /mnt/smb3-share rw,relatime - smb3 //192.0.2.2/Vault rw
416 22 0:65 / /mnt/sshfs rw,relatime shared:242 - fuse.sshfs user@host:/vault rw
417 22 0:66 / /mnt/rclone rw,relatime - fuse.rclone remote:vault rw
418 22 0:67 / /mnt/gvfs rw,relatime - fuse.gvfsd-fuse gvfsd-fuse rw
419 22 0:68 / /mnt/gocryptfs rw,relatime - fuse.gocryptfs /var/cipher rw
420 22 0:69 / /mnt/raw-fuse rw,relatime - fuse /dev/fuse rw
";
        assert_eq!(
            parse_mountinfo_source(mountinfo, 412),
            Some(("nfs4", "127.0.0.1:/export/My\\040Vault"))
        );
        assert_eq!(
            parse_mountinfo_source(mountinfo, 413),
            Some(("nfs", "192.0.2.1:/srv/notes"))
        );
        assert_eq!(
            parse_mountinfo_source(mountinfo, 414),
            Some(("cifs", "//192.0.2.2/Team\\040Vault"))
        );
        assert_eq!(
            parse_mountinfo_source(mountinfo, 415),
            Some(("smb3", "//192.0.2.2/Vault"))
        );
        // Local and FUSE filesystems must not enter the mount-source fallback.
        for rejected in [22, 416, 417, 418, 419, 420] {
            assert_eq!(
                parse_mountinfo_source(mountinfo, rejected),
                None,
                "mnt_id {rejected} must be rejected"
            );
        }
    }

    #[test]
    fn mount_source_digest_marks_identity_and_distinguishes_exports() {
        let a = mount_source_digest(b"nfs4", b"127.0.0.1:/export").unwrap();
        let b = mount_source_digest(b"nfs4", b"127.0.0.1:/other").unwrap();
        let c = mount_source_digest(b"cifs", b"127.0.0.1:/export").unwrap();
        assert_ne!(a, b);
        assert_ne!(a, c);
        assert!(Identity(1, 2, None, Some(a), None).is_mount_source());
        assert!(!Identity(1, 2, None, Some([1; 16]), None).is_mount_source());
        assert!(mount_source_digest(b"nfs4", b"").is_err());
    }
}
