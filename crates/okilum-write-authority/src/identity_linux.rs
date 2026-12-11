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
    from_file(&handle)
}

/// Stable persisted identity; callers retain their own descriptor/path guards.
pub fn from_file(handle: &File) -> Result<Identity> {
    let meta = handle.metadata()?;
    let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstatfs(handle.as_raw_fd(), &mut stat) } != 0 {
        return Err(std::io::Error::last_os_error())
            .context("Cannot read writer filesystem identity");
    }
    // Linux fsid_t is two native 32-bit words. Encode explicitly for durable JSON.
    let fsid: [i32; 2] = unsafe { std::mem::transmute(stat.f_fsid) };
    let mut filesystem = if fsid != [0; 2] {
        let mut filesystem = [0; 16];
        #[allow(clippy::unnecessary_cast)] // f_type is 32-bit on 32-bit Linux.
        let filesystem_type = stat.f_type as i64;
        filesystem[..8].copy_from_slice(&filesystem_type.to_le_bytes());
        filesystem[8..12].copy_from_slice(&fsid[0].to_le_bytes());
        filesystem[12..].copy_from_slice(&fsid[1].to_le_bytes());
        filesystem
    } else {
        // Linux kernel NFS/NFSv4 mounts report a zero `f_fsid`. Identify them by
        // their fd-scoped mountinfo `(fstype, mount_source)`, matching macOS (#3202).
        mount_source_identity(handle)?
    };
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

fn parse_mountinfo_source(mountinfo: &str, target_mnt_id: u64) -> Option<(&str, &str)> {
    mountinfo.lines().find_map(|line| {
        let mut head = line.split_whitespace();
        let mnt_id: u64 = head.next()?.parse().ok()?;
        if mnt_id != target_mnt_id {
            return None;
        }
        let (_, after_sep) = line.split_once(" - ")?;
        let mut tail = after_sep.split_whitespace();
        let fstype = tail.next()?;
        let source = tail.next()?;
        Some((fstype, source))
    })
}

fn mount_source_digest(filesystem: &[u8], source: &[u8]) -> Result<[u8; 16]> {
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
