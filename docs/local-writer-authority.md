# Local writer admission (#2507)

`okilum-write-authority` is the dependency-free-from-product shared boundary for
core, Reader, Project/Board and Sync consumers. It coordinates **cooperating local
Okilum writers only**. It is not a Syncthing quiescence receipt, an external-editor
lock, or an `ExclusiveSession`. #2508 supplies managed transport quiescence;
#2504 must compose both proofs before granting exclusive apply ownership.
Non-empty direct attachment remains refused.

## Location and identity

The account state resolver uses `$XDG_STATE_HOME/okilum/local-writers-v1` (or
`~/.local/state/okilum/local-writers-v1`) on Linux, the application support
directory on macOS and LocalAppData on Windows. Reader's QA `OKILUM_STATE_DIR`,
per-window drafts, indexes and Sync profiles cannot choose another authority.
Account state must be outside the canonical root. Unix authority directories
require account ownership and mode 0700; final symlinks are refused. Windows uses
the account LocalAppData ACL boundary and native file identities.

A root's canonical native path selects its immutable binding. That binding records
its filesystem identity (including creation time when available), a random epoch, and the identities of the authority
directory and all three lock files. Directory replacement, a substituted root,
a missing/corrupt state, or a changed epoch refuses writes rather than creating
fresh authority. Durable state is operational data: deleting an index does not
clear it, and deleting authority is not a supported recovery/reset procedure.
Complete destruction/replacement of all private account state by its owner is
outside the cooperative fencing guarantee.

On macOS (#2692), schema 2 identifies a filesystem object by its full native
volume UUID, inode and creation time. `fgetattrlist(ATTR_VOL_UUID)` and metadata
come from the same no-follow file handle. Raw `st_dev` is a diagnostic hint:
APFS can renumber the Data volume after a reboot or OS update. Windows retains
schema 1 and its existing identity rules.

Network and FUSE volumes (NFS, SMB, macFUSE) answer `ATTR_VOL_UUID` with
`EINVAL`/`ENOTSUP`/`ENOATTR` or a zero UUID (#3202). Their `st_dev` and `f_fsid`
are assigned per mount, so the UUID slot holds a domain-separated SHA-256 prefix
of the filesystem type and mount source (`host:/export`, `//user@host/share`)
from `fstatfs` on the same handle. A remount of the same source keeps the
binding; the same folder seen first through a native UUID is a different
volume and fails closed. Other attribute errors stay errors. One export can be
mounted under two source spellings (an IP address and a hostname), so a
mount-source identity cannot prove two roots disjoint. While any UUID-less
binding is registered, readable or not, a different UUID-less root (another
spelling, a child or parent outside its path, another folder on the export) is
refused; same-path reopen and folders inside the vault resolve to that scope.
Several UUID-less roots are tracked separately (#3204).

On Linux (#2710), schema 2 likewise treats `st_dev` as diagnostic only. One
no-follow descriptor supplies inode, birthtime and `fstatfs` filesystem ID. On
btrfs, unprivileged `BTRFS_IOC_FS_INFO` supplies the full filesystem UUID and
`BTRFS_IOC_INO_LOOKUP` supplies the containing subvolume tree ID. Snapshots can
preserve both inode and birthtime, so their different tree IDs must remain
separate identities. Other Linux filesystems use the native `f_fsid` qualified
by filesystem type; no libblkid, device access or mount-table lookup is needed.
Linux kernel network mounts whose `fstatfs` `f_fsid` is zero (`nfs`, `nfs4`,
`cifs`, `smb3`) fall back to an fd-scoped `/proc/self/fdinfo/<fd>` `mnt_id`
lookup in `/proc/self/mountinfo` and hash `(fstype, mount_source)` with the
same `OKmt` mount-source marker and single UUID-less scope guard as macOS
(#3546, #3793). Other zero-`f_fsid` filesystems, including FUSE (`fuse.*`,
which often reassigns inodes across remounts), are excluded from this fallback
and fail closed.

Mount-source identities (macOS and Linux) carry two inherent userspace limits
(#3793):
- **Replaced export behind the same source:** If a server replaces the exported
  filesystem behind the same mount source spelling and the new root keeps the
  same inode with no birthtime (common on NFS, where an export root is often
  inode 2 with no birthtime), userspace cannot distinguish the replacement from
  a remount. The existing binding — including any unfinished hold — stays
  attached until explicit recovery or re-attach.
- **Same folder opened both locally and via a self-mounted network export:**
  Opening one physical folder through its native local filesystem and also
  through a loopback/self-mounted NFS or SMB export produces two different
  volume identities (native UUID vs. mount-source digest) and is not detected
  by the single-mount-source guard. Cooperating local writers must not open the
  same physical folder through both paths at once.

`okilum-sync-controller` reads the same `filesystem_identity::from_file`
witness for attached replicas. With FUSE excluded by the Linux allowlist,
NFS/SMB replicas fail closed on mount-source spelling or inode changes, and
write operations still acquire `Authority::for_root`, which enforces the
single-mount-source writer guard.

Existing Mac and Linux schema-1 bindings migrate automatically under registry, admission,
exclusive writer and owner locks. The canonical root and every recorded authority
directory/lock inode and nonmissing creation time must match. The migration only
adds the observed stable filesystem identities and updates private binding metadata; it leaves
canonical files, epoch and the complete state/hold record unchanged. A busy old
writer must finish first. Old schema-1 handles remain stale after publication;
an unfinished hold still refuses admission. Replaced roots/lock files, unknown
birth identities and corrupt state fail closed. This is format migration, never
an automatic Re-attach. Subsequent UUID or inode/creation changes are replacements
even if the raw device hint stayed equal. Schema 1 never recorded a UUID, so
its one-time continuity proof is inode plus nonmissing birthtime, as on macOS;
Linux additionally preserves the recorded same-filesystem relationships across
the root, authority directory and three lock files. The historical UUID cannot
be recovered from a schema-1 record.

Linux Sync attached replicas store the same stable witness alongside their raw
`(dev, ino)` descriptor guard. The stable witness controls persisted binding
comparisons; same-boot descriptor checks retain the raw pair. Legacy Sync records
stored only `(dev, ino)`, without birthtime or filesystem ID: a same-boot refresh
can persist the new witness, while a renumbered legacy pair requires explicit
fresh attachment consent with the same authenticated daemon, folder ID, path
and inode. It cannot silently infer continuity from an inode alone. New stable
witnesses reject filesystem, subvolume, inode or birthtime changes, including on
explicit attachment. Neither migration changes Syncthing configuration or notes.

A vault folder re-created at the same canonical path (for example re-received by
Sync) stays refused until the user re-attaches it: Reader's failed preparation
offers **Re-attach folder** in place of Retry (#2589). That click calls
`Authority::rebind_replaced_root`, which only rewrites the recorded root identity,
under the registry and admission locks, and only for a plain folder at its own
canonical path owned by this account (no symlink, junction or symlinked parent),
with no running hold owner, no live writer lease and no other binding owning that
physical folder. The epoch, revision and any unfinished hold are kept: a durable
hold still closes admission and goes through normal recovery, and authorities or
leases minted for the old folder stay refused. Fresh lookups never re-attach.

Vault discovery registers the actual root before nested editors. A standalone
file uses its containing folder. Nested publishers reuse an existing enclosing
root. Discovery promotes idle smaller scopes into the actual vault root under
registry and child admission/writer locks. Existing editor handles follow the
published enclosing scope on their next admission, including nested rollback.
A live lease or unfinished child hold prevents promotion until it finishes or is
explicitly released/recovered; discovery surfaces that refusal. Publishing the
parent binding is the atomic promotion point; old bindings remain durable.
The parent controls admission, while any registered child still binds the
physical identity of its path. A child publication holds a shared lock on that
child as well as the controlling scope. Delayed and inherited publications
preserve these fences until their leases are released.
A registered child whose folder is gone does not block its parent: creating,
restoring or pasting into that path is admitted through the parent, as before
the child fence. The folder is created through
`create_folders_in_operation` inside the entered operation; when that create
brings the folder back, the child record is rebound to it through the same
checks as Retry (a refusal leaves the record unchanged). The decision follows
the identity read from a handle to the prepared folder before atomic exclusive
publication. A folder that another process publishes first or swaps in later
keeps the old binding and still needs Retry. Unix filesystems without exclusive
rename can still create a directory with exclusive `mkdirat`. They supply no
creation identity, so the old binding also stays in place for Retry. A deleted
legacy folder inside a requested one keeps its schema-1 record and migrates
when it returns.

Registration keeps account records and their lock directories even while a
root is absent (#3272). Schema-2 clients can issue durable references without
writing an eligibility marker, so a registration cannot infer that an absent
scope is unreferenced. Keeping the live record also preserves the path binding
for older versions. The registration scan reads the bounded record contents
on every new root, with no persisted cache.

Interrupted initialization without a published binding can resume under the
registry lock, but an unfinished durable hold is never reset.
Root registration serializes a short metadata transaction on the opening worker.
Ordinary admission serializes bounded metadata work on admission.lock, so normal
concurrent writers do not fail due to transient contention. It never waits for
drain, transport, a peer or another canonical writer's publication.

## Lease and hold protocol

1. `Authority::operation` briefly serializes admission metadata, validates the
   authority once, reads durable Open state and takes a shared writers lock.
   It enters the synchronous scope without repeating validation. `admit` plus
   checked `enter` remain available for delayed work; resuming publication on
   another worker revalidates the retained lease.
2. A `WriterLease` spans the complete operation and any rollback. Synchronous
   nested publishers inherit it through a thread-confined `OperationGuard`.
   A delayed job retains a cloned lease and calls `enter` on its own worker.
   `PreparedCopy`, image import results and rich-paste results retain admission
   through later publication/acknowledgement/cleanup. Editor sessions themselves
   do not hold writer leases while the user types or reviews a preview.
3. `begin_drain(operation_id)` holds the owner lock and durably records Draining
   with an incremented revision **before** inspecting any existing writers.
   New writers refuse immediately and retain their proposals. Already-admitted
   operations can finish and call nested helpers even after admission closes.
4. On a background worker, `Hold::try_hold(expected_token)` performs a single
   nonblocking drain attempt. False means try later; it never grants ownership
   while a lease remains. Success durably records Held and advances the token.
   This means only local Okilum writers have drained.
5. `release(expected_token)` is explicit, checks epoch/revision/operation, verifies
   no admitted writer remains, durably records Open and advances the revision.
   The consuming caller must first reconcile its own operation. No timeout,
   cancellation, window close or `Drop` releases durable state.

Every transition rejects stale/replayed tokens. A restarted caller observes
Draining/Held as closed; `snapshot` records RecoveryPending after detecting the
owner lock is gone. `recover(exact_observed_snapshot)` requires that old owner to
be absent and creates a new revision. Recovery still has to drain and explicitly
release; opening a Reader or Sync process never does so automatically. An existing
live holder prevents another caller from adopting recovery. Errors retain the
closed state and must be surfaced to the caller.

## Production publisher audit

| Entrance | Admission lifetime / retained state |
| --- | --- |
| `FileEditor::save_before_exchange`, history restore | Dirty draft is durable before admission with one pre-publication journal flush; clean navigation needs no admission. One scope covers save/history/rollback. Protected drafts permit closing/quit after a save access refusal. |
| Task/reminder apply/Undo, virtual-log criteria | Admit before generating a temporary dirty draft, so certain hold refusal leaves retry/reopen usable. Canonical conflicts and unconfirmed errors still preserve recovery. |
| Windows creation Undo, prepared/preimage startup cleanup | Native `windows_files::undo_created` admits before unlink; ordinary save cleanup inherits the current lease. Startup warnings retain files for retry after release. |
| Rich paste while held | Data images and bounded local payloads remain inline in the text draft; unreadable/oversized local images retain file references. Both immediate and background results explain the paused write. |
| Explicit raw byte repair/history replacement | Whole raw transaction, including rollback, inherits one admission; existing exact history/recovery remains authoritative. |
| `SourceStore::write_base_with_hook` | Durable intent and preimage before admission; source replacement and receipt under one lease. |
| `note_files` create/attachment create | Whole create-only publication and cleanup. |
| `PreparedCopy` | Lease retained from preparation through delayed publish or cancellation cleanup. |
| File/directory `MovePlan::commit` (Unix/Windows) | Preview pins authority; commit admits once and retains through verification/durability. |
| Link rewrite apply/revert | Outer scope spans every rewritten file, move and rollback. |
| Capture and capture attachments | Checkpoints remain possible while held; aggregate publication shares admission across assets and note. |
| Unix Trash / Windows Recycle Bin and restore | Whole system/fallback/Undo transaction. |
| Paste attachment/file writers, image conversion and remote image results | Admission before directory creation; delayed cleanup retains original lease. |
| Missing explicit CLI note | Admission before create-new. |
| Project create/link, manifest replace, Board/local Board create/edit/Undo, Manager registry start | Outer operation inherited by nested writers; UI drafts retained on error. |
| Vault display-name metadata, `.stignore` update | Explicit local write respects the same root authority. |
| Exact archive/download destinations | Destination publication respects an enclosing registered vault. |
| Interrupted-save missing-source restoration | Admission before create-only recovery publication; refused recovery keeps original artifacts. |

Reader/MCP remain read-only. Drafts, source/capture intents, chat/outbox records,
source-history archives and recovery journals outside the vault remain writable
under a hold. Derived cache/index writes and external code-block scratch files
are not canonical publishers. Transport configuration, service launch and autonomous restart admission are
integrated by #2582; see [Linux managed launch](sync-managed-launch.md). Scoped
transport drain receipts remain #2508; neither slice manufactures a
transport-exclusive claim from local locks.

## Verification

`scripts/ci/local-writer-admission.sh` explicitly selects authority, real
FileEditor process, core production publisher, shell Trash/attachment and Board
regression groups. Each command must print a non-zero passing count; an empty
filter fails CI. Child ready markers are written only after reaching the real
admission/publication boundary. Parent fixtures kill and reap children on every
exit. After-release controls prove the same writers can publish again. The normal
full core and shell suites remain required alongside these groups.
