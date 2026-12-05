//! Tests for the state table in `draft_shortcut_hyprland`'s module doc.

use super::*;
use ::core::prelude::v1::test;
use std::collections::BTreeMap;

const CMD: &str = "okilum --new-draft";
const NEW_CMD: &str = "'/opt/o k/okilum' --new-draft";
/// A portable AppImage renamed to a name Hyprlang would cut at `#`.
const HASH_CMD: &str = "'/home/u/Okilum #2.AppImage' --new-draft";

fn shortcut(text: &str) -> Shortcut {
    Shortcut::parse(text).unwrap()
}

fn key_n() -> Shortcut {
    shortcut("Ctrl+Alt+N")
}

fn key_m() -> Shortcut {
    shortcut("Super+Shift+M")
}

/// Main config states (module doc, `M`). `M1` is the user's config, `M2`
/// adds Okilum's block and `M2Indented` the same block reindented; the
/// others are the `MX` cases.
#[allow(clippy::enum_variant_names)]
#[derive(Clone, Copy, Debug, PartialEq)]
enum M {
    M0,
    M1,
    M2,
    M2Indented,
    MExtra,
    MOther,
    MDamaged,
    MTwice,
    /// Okilum's include line without its markers.
    MStray,
    /// The markers reworded by more than whitespace, the include between them.
    MReworded,
}

/// Binding file states (module doc, `B`). `B1*` are files Okilum generated;
/// `BUser`, `BLatin1`, `BDangling` and `BLink` are `BF`; `BEdited`,
/// `BAppended` and `BOldHeader` are `BT`.
#[allow(clippy::enum_variant_names)]
#[derive(Clone, Copy, Debug, PartialEq)]
enum B {
    B0,
    B1,
    B1KeyM,
    B1NewCmd,
    B1HashCmd,
    BUser,
    BLatin1,
    BDangling,
    BLink,
    BEdited,
    BAppended,
    BOldHeader,
}

const MX: [M; 6] = [
    M::MExtra,
    M::MOther,
    M::MDamaged,
    M::MTwice,
    M::MStray,
    M::MReworded,
];
const FOREIGN: [B; 4] = [B::BUser, B::BLatin1, B::BDangling, B::BLink];
const TAMPERED: [B; 3] = [B::BEdited, B::BAppended, B::BOldHeader];

#[derive(Debug, PartialEq)]
enum Entry {
    File(Vec<u8>),
    Link(PathBuf),
}

/// A user's main config, with a Latin-1 byte: not UTF-8.
fn user_config(syntax: Syntax) -> Vec<u8> {
    match syntax {
        Syntax::Lua => b"-- my config, caf\xe9 (Latin-1)\nrequire(\"hypr.bindings\")\n".to_vec(),
        Syntax::Conf => b"# my config, caf\xe9 (Latin-1)\nbind = SUPER, Q, exec, kitty\n".to_vec(),
    }
}

fn user_bind(syntax: Syntax) -> &'static str {
    match syntax {
        Syntax::Lua => "hl.bind(\"SUPER + E\", hl.dsp.exec_cmd(\"nautilus\"))\n",
        Syntax::Conf => "bind = SUPER, E, exec, nautilus\n",
    }
}

fn main_bytes(m: M, syntax: Syntax, dir: &Path) -> Option<Vec<u8>> {
    let binding = dir.join(syntax.binding_name());
    let c = syntax.comment();
    let include = include_line(syntax, &binding).unwrap();
    let block = include_block(syntax, &binding).unwrap();
    let other = match syntax {
        Syntax::Lua => "pcall(dofile, \"/elsewhere/mine.lua\")",
        Syntax::Conf => "source = /elsewhere/mine.conf",
    };
    let tail = match m {
        M::M0 => return None,
        M::M1 => String::new(),
        M::M2 => block,
        // Review 105597 finding 1: a formatter indents the block.
        M::M2Indented => format!("  {c} {BEGIN}  \n\t{include}\t\n    {c} {END} \r\n"),
        M::MExtra => format!("{c} {BEGIN}\n{include}\n{}{c} {END}\n", user_bind(syntax)),
        M::MOther => format!("{c} {BEGIN}\n{other}\n{c} {END}\n"),
        M::MDamaged => format!("{c} {BEGIN}\n{include}\n"),
        M::MTwice => format!("{block}{block}"),
        M::MStray => format!("  {include}\n"),
        M::MReworded => format!("{c}{BEGIN}\n{include}\n{c}{END}\n"),
    };
    let mut bytes = user_config(syntax);
    bytes.extend(tail.as_bytes());
    Some(bytes)
}

fn binding_entries(b: B, syntax: Syntax, dir: &Path) -> Vec<(String, Entry)> {
    let name = syntax.binding_name().to_owned();
    let ours = binding_file(syntax, key_n(), CMD);
    let file = |text: String| vec![(name.clone(), Entry::File(text.into_bytes()))];
    match b {
        B::B0 => Vec::new(),
        B::B1 => file(ours),
        B::B1KeyM => file(binding_file(syntax, key_m(), CMD)),
        B::B1NewCmd => file(binding_file(syntax, key_n(), NEW_CMD)),
        B::B1HashCmd => file(binding_file(syntax, key_n(), HASH_CMD)),
        B::BUser => file(user_bind(syntax).to_owned()),
        B::BLatin1 => {
            let mut bytes = format!("{} caf", syntax.comment()).into_bytes();
            bytes.extend(b"\xe9\n");
            bytes.extend(user_bind(syntax).as_bytes());
            vec![(name, Entry::File(bytes))]
        }
        B::BDangling => vec![(name, Entry::Link(dir.join("missing-target")))],
        B::BLink => {
            let target = format!("dotfiles-{name}");
            vec![
                (name, Entry::Link(dir.join(&target))),
                (target, Entry::File(ours.into_bytes())),
            ]
        }
        // A user changes only the command and keeps the header (review
        // 105451, finding 1).
        B::BEdited => {
            assert!(ours.contains(CMD));
            file(ours.replace(CMD, "kitty"))
        }
        B::BAppended => file(format!("{ours}{}", user_bind(syntax))),
        // What earlier heads of #3567 wrote: a header without a digest.
        B::BOldHeader => file(format!(
            "{} {OWNED}\n{}",
            syntax.comment(),
            binding_body(syntax, key_n(), CMD)
        )),
    }
}

type State = ((M, B), (M, B));

fn expected(dir: &Path, (lua, conf): State) -> BTreeMap<String, Entry> {
    let mut entries = BTreeMap::new();
    for (syntax, (m, b)) in [(Syntax::Lua, lua), (Syntax::Conf, conf)] {
        if let Some(bytes) = main_bytes(m, syntax, dir) {
            entries.insert(syntax.main_name().to_owned(), Entry::File(bytes));
        }
        entries.extend(binding_entries(b, syntax, dir));
    }
    entries
}

fn build(dir: &Path, state: State) {
    for (name, entry) in expected(dir, state) {
        match entry {
            Entry::File(bytes) => fs::write(dir.join(name), bytes).unwrap(),
            Entry::Link(target) => std::os::unix::fs::symlink(target, dir.join(name)).unwrap(),
        }
    }
}

/// Every entry in `dir` except a test socket, so a stray staged file also
/// shows up.
fn snapshot(dir: &Path) -> BTreeMap<String, Entry> {
    use std::os::unix::fs::FileTypeExt as _;
    fs::read_dir(dir)
        .unwrap()
        .map(Result::unwrap)
        .filter(|entry| !entry.file_type().unwrap().is_socket())
        .map(|entry| {
            let path = entry.path();
            let value = if fs::symlink_metadata(&path).unwrap().is_symlink() {
                Entry::Link(fs::read_link(&path).unwrap())
            } else {
                Entry::File(fs::read(&path).unwrap())
            };
            (entry.file_name().into_string().unwrap(), value)
        })
        .collect()
}

#[derive(Clone, Copy, Debug)]
enum Op {
    Enable,
    ChangeKey,
    Refresh,
    /// Refresh after the AppImage was renamed to a name with `#`.
    RefreshHash,
    Disable,
    Uninstall,
}

/// The reload-pending record lives in Okilum's state folder, not beside the
/// Hyprland config, so the table's snapshots never see it.
fn run(op: Op, dir: &Path, pending: Pending) -> anyhow::Result<()> {
    match op {
        Op::Enable => enable(dir, key_n(), CMD, None, pending),
        Op::ChangeKey => enable(dir, key_m(), CMD, None, pending),
        Op::Refresh => refresh_in(dir, || Ok(NEW_CMD.to_owned()), None, pending),
        Op::RefreshHash => refresh_in(dir, || Ok(HASH_CMD.to_owned()), None, pending),
        Op::Disable => disable(dir, None, Some(pending)).map(drop),
        Op::Uninstall => {
            let mut listed = owned(dir)?;
            let mut changed = disable(dir, None, None)?;
            listed.sort();
            changed.sort();
            ensure!(listed == changed, "owned {listed:?} != removed {changed:?}");
            Ok(())
        }
    }
}

struct Row {
    tag: String,
    op: Op,
    before: State,
    /// `None`: refused, every byte stays.
    after: Option<State>,
    /// The reload-pending record (module doc, "Reload pending") before and
    /// after. The table runs without Hyprland's IPC.
    flag: [bool; 2],
    /// The files end as `after`, but the result reports the pending reload
    /// instead of success.
    reports_pending: bool,
}

impl Row {
    /// Without IPC, enable and refresh record a pending reload when they
    /// change a file. A successful disable also records it, since the old
    /// binding may still be live even when the files are already gone.
    fn new(tag: String, op: Op, before: State, after: Option<State>, flagged: bool) -> Self {
        let changes = matches!(
            op,
            Op::Enable | Op::ChangeKey | Op::Refresh | Op::RefreshHash
        );
        let disables = matches!(op, Op::Disable) && after.is_some();
        let pending =
            flagged || disables || (changes && after.is_some_and(|after| after != before));
        // Without a main config refresh has nothing to keep current.
        let installed = |(m, _): (M, B)| m != M::M0;
        let read = if installed(before.0) {
            before.0
        } else {
            before.1
        };
        Self {
            tag,
            op,
            before,
            after,
            flag: [flagged, pending],
            reports_pending: disables || (changes && after.is_some() && pending && installed(read)),
        }
    }
}

/// One row per syntax, the other syntax absent.
fn one(rows: &mut Vec<Row>, tag: &str, ops: &[Op], before: (M, B), after: Option<(M, B)>) {
    one_flagged(rows, tag, ops, before, after, false);
}

/// [`one`] with the reload-pending record set (`flagged`) before the run.
fn one_flagged(
    rows: &mut Vec<Row>,
    tag: &str,
    ops: &[Op],
    before: (M, B),
    after: Option<(M, B)>,
    flagged: bool,
) {
    let none = (M::M0, B::B0);
    for &op in ops {
        rows.push(Row::new(
            format!("{tag} [lua]"),
            op,
            (before, none),
            after.map(|after| (after, none)),
            flagged,
        ));
        rows.push(Row::new(
            format!("{tag} [conf]"),
            op,
            (none, before),
            after.map(|after| (none, after)),
            flagged,
        ));
    }
}

fn table() -> Vec<Row> {
    use {Op::*, B::*, M::*};
    let mut rows = Vec::new();
    let r = &mut rows;
    let removal = [Disable, Uninstall];

    // Enable.
    one(
        r,
        "enable M1 B0: create B, add block",
        &[Enable],
        (M1, B0),
        Some((M2, B1)),
    );
    one(
        r,
        "enable M1 B1: add block",
        &[Enable],
        (M1, B1),
        Some((M2, B1)),
    );
    one(
        r,
        "enable M2 B0: repair B",
        &[Enable],
        (M2, B0),
        Some((M2, B1)),
    );
    one(
        r,
        "enable M2 B1: no change",
        &[Enable],
        (M2, B1),
        Some((M2, B1)),
    );
    one(r, "enable M0 B0: no config", &[Enable], (M0, B0), None);
    one(r, "enable M0 B1: no config", &[Enable], (M0, B1), None);
    for m in [M1, M2] {
        for b in FOREIGN {
            // BDangling: review 105451 finding 2 (a dangling symlink read as absent).
            one(
                r,
                &format!("enable {m:?} BF {b:?}"),
                &[Enable],
                (m, b),
                None,
            );
        }
        for b in TAMPERED {
            // BEdited: review 105451 finding 1.
            one(
                r,
                &format!("enable {m:?} BT {b:?}"),
                &[Enable],
                (m, b),
                None,
            );
        }
    }
    for m in MX {
        for b in [B0, B1] {
            one(
                r,
                &format!("enable MX {m:?} {b:?}"),
                &[Enable],
                (m, b),
                None,
            );
        }
    }

    // Key change.
    one(
        r,
        "key change M2 B1: replace B",
        &[ChangeKey],
        (M2, B1),
        Some((M2, B1KeyM)),
    );
    one(
        r,
        "key change M1 B0",
        &[ChangeKey],
        (M1, B0),
        Some((M2, B1KeyM)),
    );
    for b in TAMPERED {
        // BEdited: review 105451 finding 1 (a key change overwrote it).
        one(
            r,
            &format!("key change M2 BT {b:?}"),
            &[ChangeKey],
            (M2, b),
            None,
        );
    }
    one(
        r,
        "key change M2 BDangling",
        &[ChangeKey],
        (M2, BDangling),
        None,
    );

    // Refresh.
    one(
        r,
        "refresh M2 B1: new command",
        &[Refresh],
        (M2, B1),
        Some((M2, B1NewCmd)),
    );
    one(
        r,
        "refresh M2 B1: current",
        &[Refresh],
        (M2, B1NewCmd),
        Some((M2, B1NewCmd)),
    );
    one(
        r,
        "refresh M0 B0: nothing",
        &[Refresh],
        (M0, B0),
        Some((M0, B0)),
    );
    one(
        r,
        "refresh M0 B1: nothing",
        &[Refresh],
        (M0, B1),
        Some((M0, B1)),
    );
    // Review 105451 finding 3: refresh returned success on a missing binding.
    one(r, "refresh M2 B0: B missing", &[Refresh], (M2, B0), None);
    one(
        r,
        "refresh M1 B1: block missing",
        &[Refresh],
        (M1, B1),
        None,
    );
    one(
        r,
        "refresh M1 B0: not installed",
        &[Refresh],
        (M1, B0),
        None,
    );
    for b in FOREIGN.into_iter().chain(TAMPERED) {
        // BEdited: review 105451 finding 1 (refresh overwrote it).
        one(r, &format!("refresh M2 {b:?}"), &[Refresh], (M2, b), None);
    }
    for m in MX {
        one(r, &format!("refresh MX {m:?}"), &[Refresh], (m, B1), None);
    }
    // Review 105597 finding 3: M0 wins over BT for refresh.
    for b in TAMPERED {
        one(
            r,
            &format!("refresh M0 BT {b:?}: nothing"),
            &[Refresh],
            (M0, b),
            Some((M0, b)),
        );
    }
    // Review 105597 finding 2: Hyprlang would run the command cut at `#`.
    rows.push(Row::new(
        "refresh M2 B1: conf cannot run the new command".to_owned(),
        RefreshHash,
        ((M0, B0), (M2, B1)),
        None,
        false,
    ));
    rows.push(Row::new(
        "refresh M2 B1: lua runs the new command".to_owned(),
        RefreshHash,
        ((M2, B1), (M0, B0)),
        Some(((M2, B1HashCmd), (M0, B0))),
        false,
    ));
    let r = &mut rows;

    // Review 105648: a rewrite nobody reloaded (no IPC at that launch) stays
    // pending. Without IPC refresh reports it, also once the file is current;
    // the fake-IPC test covers the launch that finally reloads.
    one_flagged(
        r,
        "refresh M2 B1, reload pending, still no IPC: reports pending",
        &[Refresh],
        (M2, B1NewCmd),
        Some((M2, B1NewCmd)),
        true,
    );
    one_flagged(
        r,
        "refresh M2 B1: new command, reload already pending",
        &[Refresh],
        (M2, B1),
        Some((M2, B1NewCmd)),
        true,
    );
    one_flagged(
        r,
        "refresh M2 B0, reload pending: B missing",
        &[Refresh],
        (M2, B0),
        None,
        true,
    );
    one_flagged(
        r,
        "refresh M0 B1, reload pending: nothing",
        &[Refresh],
        (M0, B1),
        Some((M0, B1)),
        true,
    );
    // Review 105767 finding 1: saving the same combination changes no file
    // and must not clear a reload nobody checked; without IPC it reports the
    // pending reload. The fake-IPC test covers the reload that is checked.
    one_flagged(
        r,
        "enable M2 B1, reload pending: no change, stays pending",
        &[Enable],
        (M2, B1),
        Some((M2, B1)),
        true,
    );
    one_flagged(
        r,
        "enable M2 B1: same key, new command, reload pending",
        &[Enable],
        (M2, B1NewCmd),
        Some((M2, B1)),
        true,
    );
    // Review 105767 finding 2: a key change without IPC leaves the new key
    // in B and reports the pending reload, so the app stores the new key and
    // keeps the record instead of showing a key the binding does not have.
    one_flagged(
        r,
        "key change M2 B1, reload pending: replace B, stays pending",
        &[ChangeKey],
        (M2, B1),
        Some((M2, B1KeyM)),
        true,
    );
    one_flagged(
        r,
        "key change M2 BT, reload pending: refused, stays pending",
        &[ChangeKey],
        (M2, BEdited),
        None,
        true,
    );
    // Only a checked reload clears the record; a disable without IPC has
    // none, also when there is nothing to remove.
    one_flagged(
        r,
        "remove M2 B1, reload pending, no IPC: record stays",
        &removal,
        (M2, B1),
        Some((M1, B0)),
        true,
    );
    one_flagged(
        r,
        "remove M1 B0, reload pending, no IPC: nothing, record stays",
        &removal,
        (M1, B0),
        Some((M1, B0)),
        true,
    );

    // Disable and uninstall.
    one(r, "remove M2 B1", &removal, (M2, B1), Some((M1, B0)));
    one(r, "remove M1 B1", &removal, (M1, B1), Some((M1, B0)));
    one(r, "remove M2 B0", &removal, (M2, B0), Some((M1, B0)));
    one(
        r,
        "remove M0 B1 (config renamed)",
        &removal,
        (M0, B1),
        Some((M0, B0)),
    );
    one(
        r,
        "remove M1 B0: nothing",
        &removal,
        (M1, B0),
        Some((M1, B0)),
    );
    one(
        r,
        "remove M0 B0: nothing",
        &removal,
        (M0, B0),
        Some((M0, B0)),
    );

    // Review 105597 finding 1: an indented block is still Okilum's, and its
    // whole lines go, indentation included.
    one(
        r,
        "remove M2Indented B1",
        &removal,
        (M2Indented, B1),
        Some((M1, B0)),
    );
    one(
        r,
        "remove M2Indented B0",
        &removal,
        (M2Indented, B0),
        Some((M1, B0)),
    );
    for b in FOREIGN {
        one(
            r,
            &format!("remove M2Indented BF {b:?}: block includes it"),
            &removal,
            (M2Indented, b),
            None,
        );
    }
    one(
        r,
        "enable M2Indented B1: no change",
        &[Enable],
        (M2Indented, B1),
        Some((M2Indented, B1)),
    );
    one(
        r,
        "enable M2Indented B0: repair B",
        &[Enable],
        (M2Indented, B0),
        Some((M2Indented, B1)),
    );
    one(
        r,
        "refresh M2Indented B1: new command",
        &[Refresh],
        (M2Indented, B1),
        Some((M2Indented, B1NewCmd)),
    );
    for b in FOREIGN {
        // BLatin1: review 105451 finding 4 (non-UTF-8 foreign file).
        for m in [M0, M1] {
            one(
                r,
                &format!("remove {m:?} BF {b:?}: left alone"),
                &removal,
                (m, b),
                Some((m, b)),
            );
        }
        one(
            r,
            &format!("remove M2 BF {b:?}: block includes it"),
            &removal,
            (M2, b),
            None,
        );
    }
    for b in TAMPERED {
        // BEdited: review 105451 finding 1 (deleted on disable and uninstall).
        for m in [M0, M1, M2] {
            one(r, &format!("remove {m:?} BT {b:?}"), &removal, (m, b), None);
        }
    }
    for m in MX {
        for b in [B0, B1] {
            one(r, &format!("remove MX {m:?} {b:?}"), &removal, (m, b), None);
        }
    }

    // Both syntaxes.
    let two = |tag: &str, op, before, after| Row::new(tag.to_owned(), op, before, after, false);
    rows.push(two(
        "enable prefers hyprland.lua",
        Enable,
        ((M1, B0), (M1, B0)),
        Some(((M2, B1), (M1, B0))),
    ));
    rows.push(two(
        "refresh reads hyprland.lua, not the conf left behind",
        Refresh,
        ((M1, B0), (M2, B1)),
        None,
    ));
    for op in removal {
        rows.push(two(
            "remove also cleans the conf migrated from",
            op,
            ((M1, B0), (M2, B1)),
            Some(((M1, B0), (M1, B0))),
        ));
        rows.push(two(
            "remove a conf binding whose config was renamed",
            op,
            ((M1, B0), (M0, B1)),
            Some(((M1, B0), (M0, B0))),
        ));
        rows.push(two(
            "remove both",
            op,
            ((M2, B1), (M2, B1)),
            Some(((M1, B0), (M1, B0))),
        ));
        rows.push(two(
            "one refused syntax stops both",
            op,
            ((M2, B1), (M2, BEdited)),
            None,
        ));
    }
    rows
}

#[test]
fn hyprland_state_table() {
    let mut failures = Vec::new();
    let rows = table();
    for row in &rows {
        let directory = tempfile::tempdir().unwrap();
        let dir = directory.path();
        let state = tempfile::tempdir().unwrap();
        let flag = state.path().join("reload-pending");
        build(dir, row.before);
        if row.flag[0] {
            Pending(&flag).set().unwrap();
        }
        let before = snapshot(dir);
        let result = run(row.op, dir, Pending(&flag));
        let after = snapshot(dir);
        let flagged = flag.exists();
        let problem = match (&row.after, result) {
            (None, Ok(())) => Some("expected a refusal, got success".to_owned()),
            (None, Err(_)) if after != before => Some(format!(
                "refused but changed files: {before:?} -> {after:?}"
            )),
            (Some(_), Ok(())) if row.reports_pending => {
                Some("expected the pending reload to be reported, got success".to_owned())
            }
            (Some(_), Err(error)) if !row.reports_pending || !is_reload_pending(&error) => {
                Some(format!("expected success, got: {error:#}"))
            }
            (Some(state), _) if after != expected(dir, *state) => Some(format!(
                "wrong result: {after:?}, expected {:?}",
                expected(dir, *state)
            )),
            _ if flagged != row.flag[1] => Some(format!(
                "reload pending is {flagged}, expected {}",
                row.flag[1]
            )),
            _ => None,
        };
        if let Some(problem) = problem {
            failures.push(format!("{:?} {}: {problem}", row.op, row.tag));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} rows failed:\n{}",
        failures.len(),
        rows.len(),
        failures.join("\n")
    );
}

/// A reload-pending record in its own folder, like Okilum's state folder.
struct Record {
    _folder: tempfile::TempDir,
    path: PathBuf,
}

impl Record {
    fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("draft-shortcut-hyprland-reload-pending");
        Self {
            _folder: folder,
            path,
        }
    }

    fn get(&self) -> Pending<'_> {
        Pending(&self.path)
    }

    fn is_set(&self) -> bool {
        self.path.exists()
    }
}

fn is_reload_pending(error: &anyhow::Error) -> bool {
    reload_is_pending(error)
        && error
            .to_string()
            .contains("will apply after Hyprland reloads its config")
}

/// An enable without IPC: the files changed and the reload is pending.
fn applied(result: anyhow::Result<()>) {
    if let Err(error) = result {
        assert!(is_reload_pending(&error), "{error:#}");
    }
}

#[test]
fn hyprland_lua_binding_is_written_as_documented() {
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    build(dir, ((M::M1, B::B0), (M::M0, B::B0)));
    applied(enable(dir, key_n(), NEW_CMD, None, Record::new().get()));
    let binding = fs::read_to_string(dir.join("okilum-new-draft.lua")).unwrap();
    assert!(
        binding.starts_with(&format!("-- {OWNED} sha256=")),
        "{binding}"
    );
    assert!(binding.contains(
        r#"hl.bind("CTRL + ALT + N", hl.dsp.exec_cmd("'/opt/o k/okilum' --new-draft"), { description = "Okilum: New draft" })"#
    ), "{binding}");
    assert_eq!(generated(binding.as_bytes(), Syntax::Lua), Some(key_n()));
    let config = fs::read(dir.join("hyprland.lua")).unwrap();
    let include = format!(
        "pcall(dofile, {})",
        lua_string(dir.join("okilum-new-draft.lua").to_str().unwrap())
    );
    assert!(String::from_utf8_lossy(&config).contains(&include));
}

#[test]
fn hyprland_conf_binding_uses_source_and_bind() {
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    build(dir, ((M::M0, B::B0), (M::M1, B::B0)));
    applied(enable(dir, key_n(), CMD, None, Record::new().get()));
    let binding = fs::read_to_string(dir.join("okilum-new-draft.conf")).unwrap();
    assert!(
        binding.ends_with("bindd = CTRL ALT, N, Okilum: New draft, exec, okilum --new-draft\n"),
        "{binding}"
    );
    let config = fs::read(dir.join("hyprland.conf")).unwrap();
    let source = format!(
        "\nsource = {}\n",
        dir.join("okilum-new-draft.conf").display()
    );
    assert!(String::from_utf8_lossy(&config).contains(&source));
}

#[test]
fn hyprland_config_through_symlink_stays_a_symlink() {
    let directory = tempfile::tempdir().unwrap();
    let dotfiles = directory.path().join("dotfiles.lua");
    fs::write(&dotfiles, "-- mine").unwrap();
    fs::set_permissions(&dotfiles, fs::Permissions::from_mode(0o640)).unwrap();
    std::os::unix::fs::symlink(&dotfiles, directory.path().join("hyprland.lua")).unwrap();
    applied(enable(
        directory.path(),
        key_n(),
        CMD,
        None,
        Record::new().get(),
    ));
    assert!(fs::symlink_metadata(directory.path().join("hyprland.lua"))
        .unwrap()
        .file_type()
        .is_symlink());
    assert_eq!(
        fs::metadata(&dotfiles).unwrap().permissions().mode() & 0o777,
        0o640
    );
    disable(directory.path(), None, None).unwrap();
    // A file without a final newline gets one; nothing else changes.
    assert_eq!(fs::read_to_string(&dotfiles).unwrap(), "-- mine\n");
}

#[test]
fn hyprland_conflicts_match_modmask_and_key() {
    let binds: Vec<Bind> = serde_json::from_str(
        r#"[{"modmask":12,"key":"n","submap":"","description":"Notes"},
            {"modmask":12,"key":"N","submap":"resize","description":""},
            {"modmask":76,"key":"N","submap":"","description":""}]"#,
    )
    .unwrap();
    let taken = bound(&binds, key_n());
    assert_eq!(taken.len(), 1);
    assert_eq!(taken[0].description, "Notes");
    assert!(bound(&binds, shortcut("Ctrl+Alt+M")).is_empty());
}

type Action = Box<dyn FnOnce() + Send>;
type Script = Vec<(&'static str, &'static str, Option<Action>)>;

/// A fake Hyprland socket answering `script` in order, one request per
/// connection. An action runs after the request arrives, before the reply.
fn compositor_with(socket: &Path, script: Script) -> std::thread::JoinHandle<()> {
    let listener = std::os::unix::net::UnixListener::bind(socket).unwrap();
    std::thread::spawn(move || {
        for (request, reply, action) in script {
            let (mut connection, _) = listener.accept().unwrap();
            let mut message = vec![0; request.len()];
            connection.read_exact(&mut message).unwrap();
            assert_eq!(String::from_utf8_lossy(&message), request);
            if let Some(action) = action {
                action();
            }
            connection.write_all(reply.as_bytes()).unwrap();
        }
    })
}

fn compositor(
    socket: &Path,
    script: Vec<(&'static str, &'static str)>,
) -> std::thread::JoinHandle<()> {
    compositor_with(
        socket,
        script
            .into_iter()
            .map(|(request, reply)| (request, reply, None))
            .collect(),
    )
}

const LIVE: &str = r#"[{"modmask":12,"key":"N","submap":"","description":"Okilum: New draft"}]"#;

#[test]
fn hyprland_failed_reload_restores_the_original_config() {
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    let state = ((M::M1, B::B0), (M::M0, B::B0));
    build(dir, state);
    let socket = dir.join("test.sock");
    let fake = compositor(
        &socket,
        vec![
            ("j/binds", "[]"),
            ("reload config-only", "ok"),
            ("j/binds", "[]"),
            ("reload config-only", "ok"),
        ],
    );
    let record = Record::new();
    let error = enable(dir, key_n(), CMD, Some(&socket), record.get()).unwrap_err();
    fake.join().unwrap();
    assert!(
        error
            .to_string()
            .contains("has not loaded the New draft shortcut"),
        "{error:#}"
    );
    assert!(!rollback_incomplete(&error));
    assert_eq!(snapshot(dir), expected(dir, state));
    // Hyprland may have loaded the files before they were undone; only a
    // checked reload clears the record.
    assert!(record.is_set());
}

#[test]
fn hyprland_disable_waits_until_the_compositor_drops_the_bind() {
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    let installed = ((M::M2, B::B1), (M::M0, B::B0));
    build(dir, installed);
    let socket = dir.join("test.sock");

    // Hyprland 0.55 answers `ok` but keeps the old binds after a Lua syntax
    // error elsewhere in the config.
    let fake = compositor(
        &socket,
        vec![
            ("reload config-only", "ok"),
            ("j/binds", LIVE),
            ("reload config-only", "ok"),
        ],
    );
    let error = disable(dir, Some(&socket), None).unwrap_err();
    fake.join().unwrap();
    assert!(
        error.to_string().contains("kept the Okilum shortcut"),
        "{error:#}"
    );
    assert!(!rollback_incomplete(&error));
    // The files are back, so the retry below changes them and reloads.
    assert_eq!(snapshot(dir), expected(dir, installed));
    fs::remove_file(&socket).unwrap();

    // The IPC fails after the files are removed: they are put back too.
    let fake = compositor(
        &socket,
        vec![
            ("reload config-only", "error: busy"),
            ("reload config-only", "ok"),
        ],
    );
    assert!(disable(dir, Some(&socket), None).is_err());
    fake.join().unwrap();
    assert_eq!(snapshot(dir), expected(dir, installed));
    fs::remove_file(&socket).unwrap();

    // A clean disable, then a retry with nothing left on disk while the
    // compositor still has the bind (files removed by hand).
    let fake = compositor(
        &socket,
        vec![
            ("reload config-only", "ok"),
            ("j/binds", "[]"),
            ("j/binds", LIVE),
            ("reload config-only", "ok"),
            ("j/binds", "[]"),
        ],
    );
    let mut changed = disable(dir, Some(&socket), None).unwrap();
    changed.sort();
    let mut want = vec![
        fs::canonicalize(dir.join("hyprland.lua")).unwrap(),
        dir.join("okilum-new-draft.lua"),
    ];
    want.sort();
    assert_eq!(changed, want);
    assert_eq!(
        snapshot(dir),
        expected(dir, ((M::M1, B::B0), (M::M0, B::B0)))
    );
    assert!(disable(dir, Some(&socket), None).unwrap().is_empty());
    fake.join().unwrap();
}

/// Runs `action` once, right before Okilum changes `target`.
fn race_once(target: PathBuf, action: impl FnOnce() + 'static) {
    let mut action = Some(action);
    RACE.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move |path: &Path| {
            if path == target {
                if let Some(action) = action.take() {
                    action();
                }
            }
        }));
    });
}

fn no_race() {
    RACE.with(|hook| *hook.borrow_mut() = None);
}

/// Review 105451 finding 2: a dotfile manager replaces a path between
/// Okilum's check and its change. The replacement stays, nothing else
/// changes, and no staged file is left behind.
#[test]
fn hyprland_keeps_a_file_replaced_at_the_moment_of_the_change() {
    for syntax in SYNTAXES {
        let place = |state: (M, B)| match syntax {
            Syntax::Lua => (state, (M::M0, B::B0)),
            Syntax::Conf => ((M::M0, B::B0), state),
        };
        let replacement = format!("{} replaced by a dotfile manager\n", syntax.comment());
        let cases: [(&str, (M, B), bool, Op); 4] = [
            ("remove the binding", (M::M2, B::B1), false, Op::Disable),
            ("replace the binding", (M::M2, B::B1), false, Op::ChangeKey),
            ("create the binding", (M::M1, B::B0), false, Op::Enable),
            ("replace the main config", (M::M1, B::B0), true, Op::Enable),
        ];
        for (case, state, main, op) in cases {
            let directory = tempfile::tempdir().unwrap();
            let dir = directory.path();
            build(dir, place(state));
            let target = if main {
                fs::canonicalize(dir.join(syntax.main_name())).unwrap()
            } else {
                dir.join(syntax.binding_name())
            };
            let mut want = expected(dir, place(state));
            let name = target.file_name().unwrap().to_str().unwrap().to_owned();
            want.insert(name, Entry::File(replacement.clone().into_bytes()));
            let (path, text) = (target.clone(), replacement.clone());
            race_once(target, move || fs::write(path, text).unwrap());
            let record = Record::new();
            let result = run(op, dir, record.get());
            no_race();
            assert!(result.is_err(), "{syntax:?} {case}: succeeded");
            assert_eq!(snapshot(dir), want, "{syntax:?} {case}");
            // Hyprland could have picked up a change before rollback.
            // Keep the record until a checked reload.
            assert!(record.is_set(), "{syntax:?} {case}: reload pending");
        }

        // A dangling symlink appears where the binding is about to be created.
        let directory = tempfile::tempdir().unwrap();
        let dir = directory.path();
        build(dir, place((M::M1, B::B0)));
        let binding = dir.join(syntax.binding_name());
        let link = binding.clone();
        race_once(binding, move || {
            std::os::unix::fs::symlink("/nowhere", link).unwrap();
        });
        let result = run(Op::Enable, dir, Record::new().get());
        no_race();
        assert!(result.is_err(), "{syntax:?} dangling: succeeded");
        assert_eq!(
            snapshot(dir),
            expected(dir, place((M::M1, B::BDangling)))
                .into_iter()
                .map(|(name, entry)| match entry {
                    Entry::Link(_) => (name, Entry::Link(PathBuf::from("/nowhere"))),
                    entry => (name, entry),
                })
                .collect(),
            "{syntax:?} dangling"
        );
    }
}

/// Review 105451 finding 3: a conflict while undoing a failed disable. The
/// binding goes back before its include, the include is not reattached to a
/// file that is not Okilum's, and the error says the undo is incomplete.
#[test]
fn hyprland_disable_rollback_restores_the_binding_before_its_include() {
    // The compositor check fails and a dotfile manager has edited the main
    // config: the binding is still restored.
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path().to_owned();
    build(&dir, ((M::M2, B::B1), (M::M0, B::B0)));
    let socket = dir.join("test.sock");
    let main = dir.join("hyprland.lua");
    let mut edited = user_config(Syntax::Lua);
    edited.extend(b"-- edited by a dotfile manager\n");
    let write = (main.clone(), edited.clone());
    let fake = compositor_with(
        &socket,
        vec![
            ("reload config-only", "ok", None),
            (
                "j/binds",
                "not json",
                Some(Box::new(move || fs::write(write.0, write.1).unwrap())),
            ),
            ("reload config-only", "ok", None),
        ],
    );
    let error = disable(&dir, Some(&socket), None).unwrap_err();
    fake.join().unwrap();
    assert!(rollback_incomplete(&error), "{error:#}");
    let message = error.to_string();
    assert!(
        message.contains("Could not read Hyprland's key bindings"),
        "{message}"
    );
    let mut want = expected(&dir, ((M::M1, B::B1), (M::M0, B::B0)));
    want.insert("hyprland.lua".to_owned(), Entry::File(edited));
    assert_eq!(snapshot(&dir), want);
    fs::remove_file(&socket).unwrap();

    // A foreign file appears where the removed binding was: it stays, and
    // the include is not put back to point at it.
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path().to_owned();
    build(&dir, ((M::M2, B::B1), (M::M0, B::B0)));
    let socket = dir.join("test.sock");
    let binding = dir.join("okilum-new-draft.lua");
    let fake = compositor_with(
        &socket,
        vec![
            ("reload config-only", "ok", None),
            (
                "j/binds",
                LIVE,
                Some(Box::new(move || {
                    fs::write(binding, user_bind(Syntax::Lua)).unwrap()
                })),
            ),
            ("reload config-only", "ok", None),
        ],
    );
    let error = disable(&dir, Some(&socket), None).unwrap_err();
    fake.join().unwrap();
    assert!(rollback_incomplete(&error), "{error:#}");
    assert!(
        error.to_string().contains("kept the Okilum shortcut"),
        "{error:#}"
    );
    assert_eq!(
        snapshot(&dir),
        expected(&dir, ((M::M1, B::BUser), (M::M0, B::B0)))
    );
}

/// The enable side of finding 3: when the include cannot be taken out again,
/// the binding it points at stays.
#[test]
fn hyprland_enable_rollback_keeps_the_binding_an_include_still_needs() {
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path().to_owned();
    build(&dir, ((M::M1, B::B0), (M::M0, B::B0)));
    let socket = dir.join("test.sock");
    let main = dir.join("hyprland.lua");
    let mut edited = main_bytes(M::M2, Syntax::Lua, &dir).unwrap();
    edited.extend(b"-- edited by a dotfile manager\n");
    let write = (main.clone(), edited.clone());
    let fake = compositor_with(
        &socket,
        vec![
            ("j/binds", "[]", None),
            (
                "reload config-only",
                "error: busy",
                Some(Box::new(move || fs::write(write.0, write.1).unwrap())),
            ),
            ("reload config-only", "ok", None),
        ],
    );
    let record = Record::new();
    let error = enable(&dir, key_n(), CMD, Some(&socket), record.get()).unwrap_err();
    fake.join().unwrap();
    assert!(rollback_incomplete(&error), "{error:#}");
    // The binding Okilum wrote stays, and Hyprland has not loaded it.
    assert!(record.is_set());
    assert!(error.to_string().contains("could not reload"), "{error:#}");
    let mut want = expected(&dir, ((M::M1, B::B1), (M::M0, B::B0)));
    want.insert("hyprland.lua".to_owned(), Entry::File(edited));
    assert_eq!(snapshot(&dir), want);
}

const CONF_OLD: &str = r#"[{"modmask":12,"key":"N","submap":"","description":"Okilum: New draft","dispatcher":"exec","arg":"okilum --new-draft"}]"#;
const CONF_NEW: &str = r#"[{"modmask":12,"key":"N","submap":"","description":"Okilum: New draft","dispatcher":"exec","arg":"'/opt/o k/okilum' --new-draft"}]"#;
const LUA_LIVE: &str = r#"[{"modmask":12,"key":"N","submap":"","description":"Okilum: New draft","dispatcher":"__lua","arg":"7"}]"#;
const LUA_ERROR: &str = r#"["hyprland.lua:3: unexpected symbol near ')'"]"#;
/// What Hyprland answers when the config has no errors.
const NO_ERRORS: &str = "[\n\t\"\"\n]\n";

/// Review 105597 finding 2: Hyprland answers `ok` to `reload` but keeps the
/// old launch command. Refresh reports it, keeps the rewritten binding, and
/// reloads again at the next launch, when the file no longer changes.
#[test]
fn hyprland_refresh_checks_the_compositor_runs_the_current_command() {
    let refresh = |dir: &Path, socket: &Path, record: &Record| {
        refresh_in(dir, || Ok(NEW_CMD.to_owned()), Some(socket), record.get())
    };
    let moved = |syntax| match syntax {
        Syntax::Lua => ((M::M2, B::B1NewCmd), (M::M0, B::B0)),
        Syntax::Conf => ((M::M0, B::B0), (M::M2, B::B1NewCmd)),
    };

    // hyprland.conf: the IPC shows the bind's command.
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    let record = Record::new();
    build(dir, ((M::M0, B::B0), (M::M2, B::B1)));
    let socket = dir.join("test.sock");
    let fake = compositor(
        &socket,
        vec![("reload config-only", "ok"), ("j/binds", CONF_OLD)],
    );
    let error = refresh(dir, &socket, &record).unwrap_err();
    fake.join().unwrap();
    assert!(
        error
            .to_string()
            .contains("still runs `okilum --new-draft`"),
        "{error:#}"
    );
    assert_eq!(snapshot(dir), expected(dir, moved(Syntax::Conf)));
    assert!(record.is_set());
    fs::remove_file(&socket).unwrap();
    // The next launch: the file is current, the reload still pending.
    let fake = compositor(
        &socket,
        vec![("reload config-only", "ok"), ("j/binds", CONF_NEW)],
    );
    refresh(dir, &socket, &record).unwrap();
    fake.join().unwrap();
    assert!(!record.is_set());
    fs::remove_file(&socket).unwrap();
    // Everything current: no reload.
    let fake = compositor(&socket, vec![("j/binds", CONF_NEW)]);
    refresh(dir, &socket, &record).unwrap();
    fake.join().unwrap();
    fs::remove_file(&socket).unwrap();
    // No record, but the compositor runs an old command (the user reverted
    // it by hand, or the record was lost): the check at every launch still
    // catches it.
    let fake = compositor(
        &socket,
        vec![
            ("j/binds", CONF_OLD),
            ("reload config-only", "ok"),
            ("j/binds", CONF_NEW),
        ],
    );
    refresh(dir, &socket, &record).unwrap();
    fake.join().unwrap();
    assert_eq!(snapshot(dir), expected(dir, moved(Syntax::Conf)));
    assert!(!record.is_set());

    // hyprland.lua: a syntax error elsewhere keeps the old binds, and the
    // IPC cannot show a Lua bind's command, so the config errors decide.
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    let record = Record::new();
    build(dir, ((M::M2, B::B1), (M::M0, B::B0)));
    let socket = dir.join("test.sock");
    let fake = compositor(
        &socket,
        vec![
            ("reload config-only", "ok"),
            ("j/binds", LUA_LIVE),
            ("j/configerrors", LUA_ERROR),
        ],
    );
    let error = refresh(dir, &socket, &record).unwrap_err();
    fake.join().unwrap();
    assert!(error.to_string().contains("unexpected symbol"), "{error:#}");
    assert_eq!(snapshot(dir), expected(dir, moved(Syntax::Lua)));
    assert!(record.is_set());
    fs::remove_file(&socket).unwrap();
    // The next launch, after the user fixed the error.
    let fake = compositor(
        &socket,
        vec![
            ("reload config-only", "ok"),
            ("j/binds", LUA_LIVE),
            ("j/configerrors", NO_ERRORS),
        ],
    );
    refresh(dir, &socket, &record).unwrap();
    fake.join().unwrap();
    assert_eq!(snapshot(dir), expected(dir, moved(Syntax::Lua)));
    assert!(!record.is_set());
}

/// Review 105648: the moved AppImage first starts without Hyprland's IPC
/// (`env -u HYPRLAND_INSTANCE_SIGNATURE`). Refresh rewrites `B`, which
/// Hyprland does not watch, so the compositor keeps the old path. That launch
/// and every later one without IPC report the pending reload; the first
/// launch with IPC reloads although the file is already current (for Lua the
/// old bind and `j/configerrors` look exactly like the new ones), checks, and
/// only then counts the shortcut as current.
#[test]
fn hyprland_refresh_without_ipc_reloads_at_the_next_launch_with_ipc() {
    for syntax in SYNTAXES {
        let (installed, moved, live) = match syntax {
            Syntax::Lua => (
                ((M::M2, B::B1), (M::M0, B::B0)),
                ((M::M2, B::B1NewCmd), (M::M0, B::B0)),
                LUA_LIVE,
            ),
            Syntax::Conf => (
                ((M::M0, B::B0), (M::M2, B::B1)),
                ((M::M0, B::B0), (M::M2, B::B1NewCmd)),
                CONF_NEW,
            ),
        };
        let checks = |reload: bool| {
            let mut script = Vec::new();
            if reload {
                script.push(("reload config-only", "ok"));
            }
            script.push(("j/binds", live));
            if syntax == Syntax::Lua {
                script.push(("j/configerrors", NO_ERRORS));
            }
            script
        };
        let directory = tempfile::tempdir().unwrap();
        let dir = directory.path();
        let record = Record::new();
        build(dir, installed);
        let refresh = |socket: Option<&Path>| {
            refresh_in(dir, || Ok(NEW_CMD.to_owned()), socket, record.get())
        };

        // Launch 1, no IPC: B is rewritten, the reload is pending.
        let error = refresh(None).unwrap_err();
        assert!(is_reload_pending(&error), "{syntax:?}: {error:#}");
        assert_eq!(snapshot(dir), expected(dir, moved), "{syntax:?}");
        assert!(record.is_set(), "{syntax:?}");
        // Launch 2, still no IPC: the file is current, still pending.
        let error = refresh(None).unwrap_err();
        assert!(is_reload_pending(&error), "{syntax:?}: {error:#}");
        assert!(record.is_set(), "{syntax:?}");

        // Launch 3, IPC back: reload first, then check.
        let socket = dir.join("test.sock");
        let fake = compositor(&socket, checks(true));
        refresh(Some(&socket)).unwrap();
        fake.join().unwrap();
        assert!(!record.is_set(), "{syntax:?}");
        fs::remove_file(&socket).unwrap();
        // Launch 4: confirmed, so only the check.
        let fake = compositor(&socket, checks(false));
        refresh(Some(&socket)).unwrap();
        fake.join().unwrap();
        fs::remove_file(&socket).unwrap();
        // Launch 5, no IPC: nothing pending, so nothing to report.
        refresh(None).unwrap();
        assert_eq!(snapshot(dir), expected(dir, moved), "{syntax:?}");
    }
}

/// Review 105648, the interruption: Okilum stops after rewriting `B` and
/// before the reload, or the reload fails. The record stays, and the next
/// launch reloads.
#[test]
fn hyprland_refresh_keeps_the_reload_pending_when_the_reload_fails() {
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    let record = Record::new();
    build(dir, ((M::M2, B::B1), (M::M0, B::B0)));
    let socket = dir.join("test.sock");
    let refresh = || refresh_in(dir, || Ok(NEW_CMD.to_owned()), Some(&socket), record.get());
    let fake = compositor(&socket, vec![("reload config-only", "error: busy")]);
    let error = refresh().unwrap_err();
    fake.join().unwrap();
    assert!(error.to_string().contains("could not reload"), "{error:#}");
    assert!(record.is_set());
    fs::remove_file(&socket).unwrap();
    let fake = compositor(
        &socket,
        vec![
            ("reload config-only", "ok"),
            ("j/binds", LUA_LIVE),
            ("j/configerrors", NO_ERRORS),
        ],
    );
    refresh().unwrap();
    fake.join().unwrap();
    assert!(!record.is_set());
    assert_eq!(
        snapshot(dir),
        expected(dir, ((M::M2, B::B1NewCmd), (M::M0, B::B0)))
    );
}

/// Review 105767 finding 1: a startup refresh without a working reload left
/// the new path in `B` and the record set (here: a Lua syntax error outside
/// the block, so Hyprland keeps the old bind). Saving the same combination
/// changes no file; Hyprland answers `ok` to `reload` and still lists the old
/// bind with Okilum's key and description. Enable must run the refresh check
/// (`j/configerrors` on Lua, the bind's command on conf) before it clears the
/// record, and the next launch without IPC still reports the pending reload.
#[test]
fn hyprland_same_key_save_keeps_an_unchecked_reload_pending() {
    for syntax in SYNTAXES {
        let (moved, live, stale) = match syntax {
            Syntax::Lua => (
                ((M::M2, B::B1NewCmd), (M::M0, B::B0)),
                LUA_LIVE,
                vec![("j/configerrors", LUA_ERROR)],
            ),
            Syntax::Conf => (((M::M0, B::B0), (M::M2, B::B1NewCmd)), CONF_OLD, Vec::new()),
        };
        let directory = tempfile::tempdir().unwrap();
        let dir = directory.path();
        let record = Record::new();
        build(dir, moved);
        record.get().set().unwrap();
        let socket = dir.join("test.sock");
        let save = |socket: &Path| enable(dir, key_n(), NEW_CMD, Some(socket), record.get());

        // The old bind is still loaded: the save fails and the record stays.
        let mut script = vec![
            ("j/binds", live),
            ("reload config-only", "ok"),
            ("j/binds", live),
        ];
        script.extend(stale);
        let fake = compositor(&socket, script);
        let error = save(&socket).unwrap_err();
        fake.join().unwrap();
        assert!(!rollback_incomplete(&error), "{syntax:?}: {error:#}");
        assert!(record.is_set(), "{syntax:?}: the save cleared the record");
        assert_eq!(snapshot(dir), expected(dir, moved), "{syntax:?}");
        fs::remove_file(&socket).unwrap();
        let error = refresh_in(dir, || Ok(NEW_CMD.to_owned()), None, record.get()).unwrap_err();
        assert!(is_reload_pending(&error), "{syntax:?}: {error:#}");

        // Fixed: the reload is checked, and only then the record goes.
        let current = match syntax {
            Syntax::Lua => vec![
                ("j/binds", LUA_LIVE),
                ("reload config-only", "ok"),
                ("j/binds", LUA_LIVE),
                ("j/configerrors", NO_ERRORS),
            ],
            Syntax::Conf => vec![
                ("j/binds", CONF_OLD),
                ("reload config-only", "ok"),
                ("j/binds", CONF_NEW),
            ],
        };
        let fake = compositor(&socket, current);
        save(&socket).unwrap();
        fake.join().unwrap();
        assert!(!record.is_set(), "{syntax:?}");
        assert_eq!(snapshot(dir), expected(dir, moved), "{syntax:?}");
    }
}

#[test]
fn hyprland_disable_without_ipc_retries_a_verified_binding() {
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    let record = Record::new();
    let socket = dir.join("test.sock");
    let main = dir.join(Syntax::Lua.main_name());
    fs::write(&main, "-- user config\n").unwrap();

    let fake = compositor(
        &socket,
        vec![
            ("j/binds", "[]"),
            ("reload config-only", "ok"),
            ("j/binds", LIVE),
            ("j/configerrors", "[]"),
        ],
    );
    enable(dir, key_n(), CMD, Some(&socket), record.get()).unwrap();
    fake.join().unwrap();
    assert!(!record.is_set());
    fs::remove_file(&socket).unwrap();

    let mut config = fs::read_to_string(&main).unwrap();
    config.push_str("local broken =\n");
    fs::write(&main, config).unwrap();
    let result = disable(dir, None, Some(record.get()));
    assert_eq!(
        fs::read_to_string(&main).unwrap(),
        "-- user config\nlocal broken =\n"
    );
    assert!(!dir.join(Syntax::Lua.binding_name()).exists());
    assert!(
        record.is_set(),
        "unchecked removal must record a pending reload"
    );
    assert!(is_reload_pending(&result.unwrap_err()));

    let fake = compositor(
        &socket,
        vec![("reload config-only", "ok"), ("j/binds", LIVE)],
    );
    assert!(disable(dir, Some(&socket), Some(record.get())).is_err());
    fake.join().unwrap();
    assert!(record.is_set());
    fs::remove_file(&socket).unwrap();

    fs::write(&main, "-- user config\n").unwrap();
    let fake = compositor(
        &socket,
        vec![("reload config-only", "ok"), ("j/binds", "[]")],
    );
    assert!(disable(dir, Some(&socket), Some(record.get()))
        .unwrap()
        .is_empty());
    fake.join().unwrap();
    assert!(!record.is_set());
}

/// Disable with IPC: a pending record forces a reload even when no file
/// changed and the compositor shows no Okilum bind, and the record goes only
/// after the check; a failed check keeps it.
#[test]
fn hyprland_disable_clears_the_record_only_after_a_checked_reload() {
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    let installed = ((M::M2, B::B1), (M::M0, B::B0));
    build(dir, installed);
    let record = Record::new();
    record.get().set().unwrap();
    let socket = dir.join("test.sock");
    let fake = compositor(
        &socket,
        vec![
            ("reload config-only", "ok"),
            ("j/binds", LIVE),
            ("reload config-only", "ok"),
        ],
    );
    assert!(disable(dir, Some(&socket), Some(record.get())).is_err());
    fake.join().unwrap();
    assert!(record.is_set());
    assert_eq!(snapshot(dir), expected(dir, installed));
    fs::remove_file(&socket).unwrap();

    // Nothing left on disk and no bind listed: the record still reloads.
    let empty = ((M::M1, B::B0), (M::M0, B::B0));
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    build(dir, empty);
    let socket = dir.join("test.sock");
    let fake = compositor(
        &socket,
        vec![("reload config-only", "ok"), ("j/binds", "[]")],
    );
    assert!(disable(dir, Some(&socket), Some(record.get()))
        .unwrap()
        .is_empty());
    fake.join().unwrap();
    assert!(!record.is_set());
}

/// Review 105767 finding 2: the key the app reconciles its stored setting
/// with is the key of the installed `M2 B1` binding, and nothing else.
#[test]
fn hyprland_installed_names_the_key_of_the_installed_binding() {
    let cases = [
        ((M::M2, B::B1KeyM), Some(key_m())),
        ((M::M2Indented, B::B1), Some(key_n())),
        ((M::M2, B::B1NewCmd), Some(key_n())),
        ((M::M1, B::B1KeyM), None),
        ((M::M2, B::B0), None),
        ((M::M2, B::BEdited), None),
        ((M::MExtra, B::B1), None),
        ((M::M0, B::B1), None),
    ];
    for (state, want) in cases {
        for syntax in SYNTAXES {
            let directory = tempfile::tempdir().unwrap();
            let dir = directory.path();
            build(
                dir,
                match syntax {
                    Syntax::Lua => (state, (M::M0, B::B0)),
                    Syntax::Conf => ((M::M0, B::B0), state),
                },
            );
            assert_eq!(installed_in(dir), want, "{syntax:?} {state:?}");
        }
    }
}

/// `draft-shortcut.json` adopts an installed key through `label`, so it must
/// read back as the same key and match the app's Settings text.
#[test]
fn draft_shortcut_label_round_trips_as_settings_text() {
    assert_eq!(shortcut("option + control + n").label(), "Ctrl+Alt+N");
    assert_eq!(
        shortcut("SUPER+SHIFT+CTRL+ALT+7").label(),
        "Ctrl+Alt+Shift+Super+7"
    );
    for text in ["Ctrl+Alt+N", "Super+M", "Alt+Shift+0"] {
        assert_eq!(shortcut(text).label(), text);
        assert_eq!(shortcut(&shortcut(text).label()), shortcut(text));
    }
}
