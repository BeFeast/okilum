//! `okilum-cored control-plane`: print the fold of the overseer's item logs and
//! the rollup for checks (#3577). Read-only; nothing in the vault is written.

use std::path::PathBuf;

use okilum_core::control_plane::{self, Kind, Status};
use serde_json::json;

use crate::program::{print_and_exit_with, Usage};

const USAGE: Usage = Usage::new(
    "\
okilum-cored control-plane - fold control-plane-items/v1 logs for checks

USAGE:
    okilum-cored control-plane --vault <PATH> [--project <SLUG>] [--format json]

    Reads <project folder>/ops/items/YYYY-MM.jsonl anywhere in the vault and
    @views/out/control-plane.json, folds the last revision of each item into
    projects -> topics -> items, and prints one JSON document. Bad lines are
    listed under `problems` with file and line; they do not fail the command.
    --project keeps one project (the item's `project` key).
    --vault may also be given as OKILUM_VAULT. Exit 0 on success, 2 on usage.
",
);

pub fn run_cli(args: &[String]) -> i32 {
    let mut vault = std::env::var_os("OKILUM_VAULT").map(PathBuf::from);
    let mut project = None;
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        let value = |rest: &mut std::slice::Iter<'_, String>| match rest.next() {
            Some(value) if !value.starts_with('-') => Some(value.clone()),
            _ => None,
        };
        match arg.as_str() {
            "--vault" => match value(&mut rest) {
                Some(path) => vault = Some(PathBuf::from(path)),
                None => return usage("missing value for --vault"),
            },
            "--project" => match value(&mut rest) {
                Some(slug) => project = Some(slug),
                None => return usage("missing value for --project"),
            },
            "--format" => match value(&mut rest).as_deref() {
                Some("json") => {}
                _ => return usage("--format supports only json"),
            },
            "-h" | "--help" => {
                return print_and_exit_with(USAGE, 0);
            }
            other => return usage(&format!("unknown argument: {other}")),
        }
    }
    let Some(vault) = vault else {
        return usage("--vault is required (or set OKILUM_VAULT)");
    };
    if !vault.is_dir() {
        eprintln!("not a directory: {}", vault.display());
        return 1;
    }
    let plane = control_plane::load(&vault, project.as_deref());
    let (mut items, mut open, mut open_blocking, mut open_questions) = (0, 0, 0, 0);
    for folded in plane.fold.items() {
        items += 1;
        if folded.item.status == Status::Open {
            open += 1;
            open_blocking += usize::from(folded.item.blocking);
            open_questions += usize::from(folded.item.kind == Kind::Question);
        }
    }
    let summary = json!({
        "projects": plane.fold.projects.len(),
        "topics": plane.fold.projects.iter().map(|p| p.topics.len()).sum::<usize>(),
        "items": items,
        "open": open,
        "open_blocking": open_blocking,
        "open_questions": open_questions,
        "files": plane.fold.files.len(),
        "lines": plane.fold.files.iter().map(|f| f.lines).sum::<usize>(),
        "problems": plane.fold.problems.len(),
    });
    let out = json!({
        "schema": "okilum-control-plane-fold/v1",
        "project": project,
        "summary": summary,
        "files": plane.fold.files,
        "problems": plane.fold.problems,
        "projects": plane.fold.projects,
        "rollup": plane.rollup,
    });
    match serde_json::to_string_pretty(&out) {
        Ok(text) => print_and_exit_with(format_args!("{text}\n"), 0),
        Err(error) => {
            eprintln!("{error}");
            1
        }
    }
}

fn usage(message: &str) -> i32 {
    eprintln!("{message}\n{USAGE}");
    2
}
