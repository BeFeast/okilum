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
}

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
    },
    Case {
        name: "equal to the goal folder",
        goals: &[ORCHARD, STUDIO],
        rows: &[local("w", "{vault}/state/dev/studio", Some("studio"))],
        shown: &["orchard"],
    },
    Case {
        name: "two workspaces in one goal folder both bind",
        goals: &[ORCHARD],
        rows: &[
            local("a", "{vault}/state/dev/orchard/checkout", Some("orchard")),
            local("b", "{vault}/state/dev/orchard/inner/work", Some("orchard")),
        ],
        shown: &[],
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
    },
    Case {
        name: "symlink inside the goal pointing outside the vault",
        goals: &[ORCHARD],
        rows: &[local("w", "{vault}/state/dev/orchard/escape", None)],
        shown: &["orchard"],
    },
    Case {
        name: "symlink outside the vault pointing into the goal",
        goals: &[ORCHARD],
        rows: &[local("w", "{outside}/into-orchard", Some("orchard"))],
        shown: &[],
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
    },
    Case {
        name: "symlink to a scratch folder inside the goal",
        goals: &[ORCHARD],
        rows: &[local("w", "{vault}/state/dev/orchard/run-link", None)],
        shown: &["orchard"],
    },
    Case {
        name: "archived folder inside the goal",
        goals: &[ORCHARD],
        rows: &[local("w", "{vault}/state/dev/orchard/old/work", None)],
        shown: &["orchard"],
    },
    Case {
        name: "workspace missing on this machine",
        goals: &[ORCHARD],
        rows: &[local("w", "{vault}/state/dev/orchard/gone", None)],
        shown: &["orchard"],
    },
    Case {
        name: "relative workspace path",
        goals: &[ORCHARD],
        rows: &[local("w", "state/dev/orchard/checkout", None)],
        shown: &["orchard"],
    },
    Case {
        name: "checkout outside the vault named like the goal",
        goals: &[ORCHARD],
        rows: &[local("w", "{outside}/orchard", None)],
        shown: &["orchard"],
    },
    Case {
        name: "goal with its own t3 list collects nothing else",
        goals: &[("orchard", "vault: state/dev/orchard, t3: [other]")],
        rows: &[local("w", "{vault}/state/dev/orchard/checkout", None)],
        shown: &["orchard"],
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
    },
    Case {
        name: "goal scoped to another environment",
        goals: &[("orchard", "vault: state/dev/orchard, env: elsewhere")],
        rows: &[local("w", "{vault}/state/dev/orchard/checkout", None)],
        shown: &["orchard"],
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
    },
    Case {
        name: "goal folder reached through a symlink",
        goals: &[("alias", "vault: state/dev/alias")],
        rows: &[local("w", "{vault}/state/dev/studio/app", Some("alias"))],
        shown: &[],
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
    },
    Case {
        name: "missing goal folder",
        goals: &[("ghost", "vault: state/dev/orchard/gone")],
        rows: &[local("w", "{vault}/state/dev/orchard/checkout", None)],
        shown: &[],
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
    },
];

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
    ] {
        std::fs::create_dir_all(vault.join(dir)).unwrap();
    }
    for dir in ["plain", "orchard"] {
        std::fs::create_dir_all(outside.join(dir)).unwrap();
    }
    let descriptor = okilum_core::vault_descriptor::path(&vault.join("state/dev/orchard/old"));
    std::fs::create_dir_all(descriptor.parent().unwrap()).unwrap();
    std::fs::write(&descriptor, r#"{"lifecycle":{"state":"archive"}}"#).unwrap();
    let orchard = vault.join("state/dev/orchard");
    symlink(&orchard.join("qa-evidence/run"), &orchard.join("run-link"));
    symlink(&outside.join("plain"), &orchard.join("escape"));
    symlink(&orchard.join("checkout"), &outside.join("into-orchard"));
    symlink(
        &vault.join("state/dev/studio"),
        &vault.join("state/dev/alias"),
    );
    (vault, outside)
}

fn work(vault: &Path, row: &Row, path: &str, this_machine: bool) -> T3Entry {
    let project = okilum_t3::Project {
        id: row.id.into(),
        title: row.id.into(),
        workspace_root: path.into(),
        ..Default::default()
    };
    let origin = match row.from {
        From::Linked => RowOrigin::Linked(okilum_t3::ServerIdentity {
            environment_id: "peer".into(),
            label: "Peer".into(),
        }),
        From::ThisMachine | From::DirectRemote => RowOrigin::Primary { this_machine },
    };
    path_work(
        vault,
        &[vault.to_path_buf()],
        Some("local"),
        &origin,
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
    let mut entries = Vec::new();
    for row in case.rows {
        let path = expand(row.path);
        let this_machine = matches!(row.from, From::ThisMachine);
        let entry = work(vault, row, &path, this_machine);
        // A4 changes no display field: the same row from a direct remote
        // server differs only in its matching evidence (review 106436).
        if !matches!(row.from, From::Linked) {
            let mut other = work(vault, row, &path, !this_machine);
            other.local_workspace.clone_from(&entry.local_workspace);
            assert_eq!(other, entry, "{}: display depends on origin", row.id);
        }
        entries.push(entry);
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
        control.local_workspace,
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
}
