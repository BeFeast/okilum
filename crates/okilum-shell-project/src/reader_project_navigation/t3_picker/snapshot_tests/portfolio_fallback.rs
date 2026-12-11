//! Rule A4 (#3593, `docs/projects-picker-fallback.md`): a workspace on this
//! machine binds to the one goal whose folder contains it. One case per row
//! of the note; every entry is built by `path_work`, as the picker does.
use super::*;
use okilum_t3::projects::portfolio::Cadence;

#[derive(Clone, Copy, Debug)]
enum From {
    ThisMachine,
    DirectRemote,
    Linked,
}

struct Row {
    id: &'static str,
    /// `{vault}` and `{outside}` expand to the fixture directories.
    path: &'static str,
    from: From,
    /// The goal the row binds to, or `None` for its ordinary section.
    goal: Option<&'static str>,
}

struct Case {
    name: &'static str,
    /// Goal key and its YAML fields; each also gets `cadence: hot` and the
    /// title `@key`.
    goals: &'static [(&'static str, &'static str)],
    rows: &'static [Row],
    /// Goals whose folder-only row must stay visible.
    shown: &'static [&'static str],
    /// A file-system change between the first snapshot and the second one,
    /// which reuses the first snapshot's cached path work.
    after_snapshot: Option<Change>,
    /// A file-system change after the second snapshot, before projection:
    /// projection and Manager resolution use the snapshot's evidence.
    before_projection: Option<Change>,
}

/// A change to the fixture: `(vault, outside)`.
type Change = fn(&Path, &Path);

const fn local(id: &'static str, path: &'static str, goal: Option<&'static str>) -> Row {
    Row {
        id,
        path,
        from: From::ThisMachine,
        goal,
    }
}

const ORCHARD: (&str, &str) = ("orchard", "vault: state/dev/orchard");
const STUDIO: (&str, &str) = ("studio", "vault: state/dev/studio");

const CASES: &[Case] = &[
    Case {
        name: "inside one goal folder",
        goals: &[ORCHARD, STUDIO],
        rows: &[local(
            "w",
            "{vault}/state/dev/orchard/checkout",
            Some("orchard"),
        )],
        shown: &["studio"],
        after_snapshot: None,
        before_projection: None,
    },
    Case {
        name: "equal to the goal folder",
        goals: &[ORCHARD, STUDIO],
        rows: &[local("w", "{vault}/state/dev/studio", Some("studio"))],
        shown: &["orchard"],
        after_snapshot: None,
        before_projection: None,
    },
    Case {
        name: "two workspaces in one goal folder both bind",
        goals: &[ORCHARD],
        rows: &[
            local("a", "{vault}/state/dev/orchard/checkout", Some("orchard")),
            local("b", "{vault}/state/dev/orchard/inner/work", Some("orchard")),
        ],
        shown: &[],
        after_snapshot: None,
        before_projection: None,
    },
    Case {
        name: "nested goal folders tie",
        goals: &[ORCHARD, ("inner", "vault: state/dev/orchard/inner")],
        rows: &[
            local("tied", "{vault}/state/dev/orchard/inner/work", None),
            local(
                "outer",
                "{vault}/state/dev/orchard/checkout",
                Some("orchard"),
            ),
        ],
        shown: &["inner"],
        after_snapshot: None,
        before_projection: None,
    },
    Case {
        name: "symlink inside the goal pointing outside the vault",
        goals: &[ORCHARD],
        rows: &[local("w", "{vault}/state/dev/orchard/escape", None)],
        shown: &["orchard"],
        after_snapshot: None,
        before_projection: None,
    },
    Case {
        name: "symlink outside the vault pointing into the goal",
        goals: &[ORCHARD],
        rows: &[local("w", "{outside}/into-orchard", Some("orchard"))],
        shown: &[],
        after_snapshot: None,
        before_projection: None,
    },
    Case {
        name: "scratch folder inside the goal",
        goals: &[ORCHARD],
        rows: &[local(
            "w",
            "{vault}/state/dev/orchard/qa-evidence/run",
            None,
        )],
        shown: &["orchard"],
        after_snapshot: None,
        before_projection: None,
    },
    Case {
        name: "symlink to a scratch folder inside the goal",
        goals: &[ORCHARD],
        rows: &[local("w", "{vault}/state/dev/orchard/run-link", None)],
        shown: &["orchard"],
        after_snapshot: None,
        before_projection: None,
    },
    Case {
        name: "archived folder inside the goal",
        goals: &[ORCHARD],
        rows: &[local("w", "{vault}/state/dev/orchard/old/work", None)],
        shown: &["orchard"],
        after_snapshot: None,
        before_projection: None,
    },
    Case {
        name: "workspace missing on this machine",
        goals: &[ORCHARD],
        rows: &[local("w", "{vault}/state/dev/orchard/gone", None)],
        shown: &["orchard"],
        after_snapshot: None,
        before_projection: None,
    },
    Case {
        name: "relative workspace path",
        goals: &[ORCHARD],
        rows: &[local("w", "state/dev/orchard/checkout", None)],
        shown: &["orchard"],
        after_snapshot: None,
        before_projection: None,
    },
    Case {
        name: "checkout outside the vault named like the goal",
        goals: &[ORCHARD],
        rows: &[local("w", "{outside}/orchard", None)],
        shown: &["orchard"],
        after_snapshot: None,
        before_projection: None,
    },
    Case {
        name: "goal with its own t3 list collects nothing else",
        goals: &[("orchard", "vault: state/dev/orchard, t3: [other]")],
        rows: &[local("w", "{vault}/state/dev/orchard/checkout", None)],
        shown: &["orchard"],
        after_snapshot: None,
        before_projection: None,
    },
    Case {
        name: "explicit listing by another goal wins",
        goals: &[ORCHARD, ("studio", "vault: state/dev/studio, t3: [w]")],
        rows: &[local(
            "w",
            "{vault}/state/dev/orchard/checkout",
            Some("studio"),
        )],
        shown: &["orchard"],
        after_snapshot: None,
        before_projection: None,
    },
    Case {
        name: "explicit tie does not fall through to containment",
        goals: &[
            ORCHARD,
            ("studio", "vault: state/dev/studio, t3: [w]"),
            ("fruit", "vault: state/dev/fruit, t3: [w]"),
        ],
        rows: &[local("w", "{vault}/state/dev/orchard/checkout", None)],
        shown: &["orchard", "studio", "fruit"],
        after_snapshot: None,
        before_projection: None,
    },
    Case {
        name: "goal scoped to another environment",
        goals: &[("orchard", "vault: state/dev/orchard, env: elsewhere")],
        rows: &[local("w", "{vault}/state/dev/orchard/checkout", None)],
        shown: &["orchard"],
        after_snapshot: None,
        before_projection: None,
    },
    Case {
        name: "goal scoped to this environment",
        goals: &[("orchard", "vault: state/dev/orchard, env: local")],
        rows: &[local(
            "w",
            "{vault}/state/dev/orchard/checkout",
            Some("orchard"),
        )],
        shown: &[],
        after_snapshot: None,
        before_projection: None,
    },
    Case {
        name: "goal folder reached through a symlink",
        goals: &[("alias", "vault: state/dev/alias")],
        rows: &[local("w", "{vault}/state/dev/studio/app", Some("alias"))],
        shown: &[],
        after_snapshot: None,
        before_projection: None,
    },
    Case {
        name: "scratch goal",
        goals: &[("scratch", "vault: state/dev/orchard/qa-evidence")],
        rows: &[local(
            "w",
            "{vault}/state/dev/orchard/qa-evidence/run",
            None,
        )],
        shown: &[],
        after_snapshot: None,
        before_projection: None,
    },
    Case {
        name: "missing goal folder",
        goals: &[("ghost", "vault: state/dev/orchard/gone")],
        rows: &[local("w", "{vault}/state/dev/orchard/checkout", None)],
        shown: &[],
        after_snapshot: None,
        before_projection: None,
    },
    Case {
        name: "direct remote server at the same path",
        goals: &[ORCHARD],
        rows: &[Row {
            id: "w",
            path: "{vault}/state/dev/orchard/checkout",
            from: From::DirectRemote,
            goal: None,
        }],
        shown: &["orchard"],
        after_snapshot: None,
        before_projection: None,
    },
    Case {
        name: "linked machine at the same path",
        goals: &[ORCHARD],
        rows: &[Row {
            id: "w",
            path: "{vault}/state/dev/orchard/checkout",
            from: From::Linked,
            goal: None,
        }],
        shown: &["orchard"],
        after_snapshot: None,
        before_projection: None,
    },
    Case {
        name: "goal folder is a symlink to a scratch folder",
        goals: &[("lab", "vault: state/dev/lab")],
        rows: &[local("w", "{vault}/state/dev/lab/run", None)],
        shown: &[],
        after_snapshot: None,
        before_projection: None,
    },
    Case {
        name: "workspace removed after the first snapshot",
        goals: &[ORCHARD],
        rows: &[local("w", "{vault}/state/dev/orchard/transient", None)],
        shown: &["orchard"],
        after_snapshot: Some(|vault, _| {
            std::fs::remove_dir(vault.join("state/dev/orchard/transient")).unwrap();
        }),
        before_projection: None,
    },
    Case {
        name: "workspace symlink retargeted outside the vault after the first snapshot",
        goals: &[ORCHARD],
        rows: &[local("w", "{vault}/state/dev/orchard/moving", None)],
        shown: &["orchard"],
        after_snapshot: Some(|vault, outside| {
            let link = vault.join("state/dev/orchard/moving");
            remove_link(&link);
            symlink(&outside.join("plain"), &link);
        }),
        before_projection: None,
    },
    Case {
        name: "projection reads no lifecycle file",
        goals: &[ORCHARD],
        rows: &[local(
            "w",
            "{vault}/state/dev/orchard/later/work",
            Some("orchard"),
        )],
        shown: &[],
        after_snapshot: None,
        // Archived only after the snapshot: the next snapshot sees it (see
        // the control in the test), projection on the UI thread does not.
        before_projection: Some(|vault, _| archive(&vault.join("state/dev/orchard/later"))),
    },
];

fn archive(folder: &Path) {
    let descriptor = okilum_core::vault_descriptor::path(folder);
    std::fs::create_dir_all(descriptor.parent().unwrap()).unwrap();
    std::fs::write(&descriptor, r#"{"lifecycle":{"state":"archive"}}"#).unwrap();
}

fn remove_link(link: &Path) {
    #[cfg(unix)]
    std::fs::remove_file(link).unwrap();
    #[cfg(windows)]
    std::fs::remove_dir(link).unwrap();
}

fn symlink(target: &Path, link: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    std::os::windows::fs::symlink_dir(target, link).unwrap();
}

/// The fixture layout every case shares.
fn layout(root: &Path) -> (PathBuf, PathBuf) {
    let vault = root.join("vault");
    let outside = root.join("outside");
    for dir in [
        ".okilum",
        "state/dev/portfolio",
        "state/dev/orchard/checkout",
        "state/dev/orchard/inner/work",
        "state/dev/orchard/qa-evidence/run",
        "state/dev/orchard/old/work",
        "state/dev/studio/app",
        "state/dev/fruit",
        "state/dev/orchard/transient",
        "state/dev/orchard/later/work",
    ] {
        std::fs::create_dir_all(vault.join(dir)).unwrap();
    }
    for dir in ["plain", "orchard"] {
        std::fs::create_dir_all(outside.join(dir)).unwrap();
    }
    archive(&vault.join("state/dev/orchard/old"));
    let orchard = vault.join("state/dev/orchard");
    symlink(&orchard.join("checkout"), &orchard.join("moving"));
    symlink(&orchard.join("qa-evidence"), &vault.join("state/dev/lab"));
    symlink(&orchard.join("qa-evidence/run"), &orchard.join("run-link"));
    symlink(&outside.join("plain"), &orchard.join("escape"));
    symlink(&orchard.join("checkout"), &outside.join("into-orchard"));
    symlink(
        &vault.join("state/dev/studio"),
        &vault.join("state/dev/alias"),
    );
    (vault, outside)
}

fn project(row: &Row, path: &str) -> okilum_t3::Project {
    okilum_t3::Project {
        id: row.id.into(),
        title: row.id.into(),
        workspace_root: path.into(),
        ..Default::default()
    }
}

fn origin(row: &Row, this_machine: bool) -> RowOrigin {
    match row.from {
        From::Linked => RowOrigin::Linked(okilum_t3::ServerIdentity {
            environment_id: "peer".into(),
            label: "Peer".into(),
        }),
        From::ThisMachine | From::DirectRemote => RowOrigin::Primary { this_machine },
    }
}

/// A cold snapshot's path work for `row`.
fn first(vault: &Path, row: &Row, path: &str, this_machine: bool) -> PathWork {
    path_work(
        vault,
        &[vault.to_path_buf()],
        Some("local"),
        &origin(row, this_machine),
        &project(row, path),
    )
}

fn work(vault: &Path, row: &Row, path: &str, this_machine: bool) -> T3Entry {
    first(vault, row, path, this_machine).entry
}

/// The next snapshot of the unchanged row, reusing `cached` as the picker's
/// [`PathCache`] does.
fn again(vault: &Path, row: &Row, path: &str, cached: PathWork) -> T3Entry {
    let project = project(row, path);
    reuse_or_redo(
        Some((project.clone(), cached)),
        vault,
        &[vault.to_path_buf()],
        Some("local"),
        &origin(row, matches!(row.from, From::ThisMachine)),
        &project,
    )
    .entry
}

fn check(vault: &Path, outside: &Path, case: &Case) {
    let goals: String = case
        .goals
        .iter()
        .map(|(key, spec)| format!("  {key}: {{{spec}, cadence: hot, title: '@{key}'}}\n"))
        .collect();
    std::fs::write(
        vault.join("state/dev/portfolio/goals.yaml"),
        format!("projects:\n{goals}"),
    )
    .unwrap();
    let portfolio = Portfolio::load(vault).unwrap();
    let expand = |path: &str| {
        path.replace("{vault}", &vault.to_string_lossy())
            .replace("{outside}", &outside.to_string_lossy())
    };
    let mut cached = Vec::new();
    for row in case.rows {
        let path = expand(row.path);
        let this_machine = matches!(row.from, From::ThisMachine);
        let work = first(vault, row, &path, this_machine);
        // A4 changes no display field: the same row from a direct remote
        // server differs only in its matching evidence (review 106436).
        if !matches!(row.from, From::Linked) {
            let mut other = self::work(vault, row, &path, !this_machine);
            other
                .local_workspace
                .clone_from(&work.entry.local_workspace);
            assert_eq!(other, work.entry, "{}: display depends on origin", row.id);
        }
        cached.push((row, path, work));
    }
    if let Some(change) = case.after_snapshot {
        change(vault, outside);
    }
    let entries: Vec<_> = cached
        .into_iter()
        .map(|(row, path, work)| again(vault, row, &path, work))
        .collect();
    if let Some(change) = case.before_projection {
        change(vault, outside);
    }
    // Input order never decides.
    for reverse in [false, true] {
        let mut input = entries.clone();
        if reverse {
            input.reverse();
        }
        let output = portfolio.project(vault, Some("local"), input.clone());
        for (index, original) in input.iter().enumerate() {
            let entry = &output[index];
            let row = case
                .rows
                .iter()
                .find(|row| original.project.name == row.id)
                .unwrap();
            let context = format!("{} / {} (reverse {reverse})", case.name, row.id);
            match row.goal {
                Some(key) => {
                    assert_eq!(entry.project.name, format!("@{key}"), "{context}");
                    assert_eq!(entry.cadence, Some(Cadence::Hot), "{context}");
                    assert_eq!(entry.vault_folder, original.vault_folder, "{context}");
                    assert_eq!(
                        portfolio.manager_goal(entry, Some("local")),
                        Ok(Some((key, None))),
                        "{context}: the Manager resolves the same goal"
                    );
                    let folder_row = format!("portfolio-folder/{key}");
                    assert!(
                        output.iter().all(|entry| entry.id != folder_row),
                        "{context}: bound goal keeps no folder row"
                    );
                }
                None => {
                    assert_eq!(entry.project.name, row.id, "{context}");
                    assert_eq!(entry.cadence, Some(Cadence::Weekly), "{context}");
                    assert_eq!(entry.vault_folder, original.vault_folder, "{context}");
                }
            }
        }
        for key in case.shown {
            let id = format!("portfolio-folder/{key}");
            let row = output.iter().find(|entry| entry.id == id);
            assert!(
                row.is_some_and(|row| !row.archived_in_picker()),
                "{} (reverse {reverse}): folder row {key} stays visible",
                case.name
            );
        }
    }
}

#[test]
fn automatic_matching_rule_table() {
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path().canonicalize().unwrap();
    let (vault, outside) = layout(&root);
    // Positive control: the fixture workspace really resolves on this machine.
    let control = work(
        &vault,
        &CASES[0].rows[0],
        &CASES[0].rows[0]
            .path
            .replace("{vault}", &vault.to_string_lossy()),
        true,
    );
    assert_eq!(
        control.local_workspace.map(|workspace| workspace.path),
        Some(vault.join("state/dev/orchard/checkout"))
    );
    // Every case runs, so a regression names all the rows it breaks.
    let failed: Vec<_> = CASES
        .iter()
        .filter(|case| {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                check(&vault, &outside, case)
            }))
            .is_err()
        })
        .map(|case| case.name)
        .collect();
    assert!(failed.is_empty(), "failing cases: {failed:#?}");
    // Control for "projection reads no lifecycle file": the folder archived
    // there is seen by the next cold snapshot, which then binds nothing.
    let later = vault.join("state/dev/orchard/later/work");
    let fresh = work(
        &vault,
        &local("w", "", None),
        &later.to_string_lossy(),
        true,
    );
    assert_eq!(
        fresh.local_workspace.map(|workspace| workspace.excluded),
        Some(vec![vault.join("state/dev/orchard/later")])
    );
}
