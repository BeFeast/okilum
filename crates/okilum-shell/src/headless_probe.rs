//! `okilum probe …`: read-only headless checks for release and showstopper QA (#3771).
//!
//! `okilum probe vault <PATH>` opens a vault the way the Reader scans it and
//! `okilum probe search <PATH> <QUERY>` also runs one query through the search
//! palette's engine and inventory scope. Both exit before the updater,
//! single-instance handoff, AppImage re-exec, application state or GPUI
//! initialization: no window, no recent history, no search cache on disk.
//! The search index is built in memory, like the Reader's in-memory fallback.
//!
//! Each run prints one JSON line on stdout and exits with a stable code:
//! 0 `ok`, 1 `error` (including `timeout`), 2 usage, 3 `missing_vault`,
//! 4 `search_miss`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};

const USAGE: &str = "\
Usage: okilum probe vault <PATH> [--timeout <SECONDS>]
       okilum probe search <PATH> <QUERY> [--expect <NOTE>] [--timeout <SECONDS>]

Read-only headless checks. No window opens and nothing is written: no recent
history, no app state, no search cache, nothing inside the vault.

  vault    Open the folder as a vault and count its notes.
  search   Also run QUERY through the search palette's engine.
  --expect NOTE      Vault-relative note that must be among the hits.
  --timeout SECONDS  Give up after this long (default 120).

Prints one JSON line. Exit codes: 0 ok, 1 error or timeout, 2 usage,
3 missing vault, 4 search miss.
";

pub(crate) const EXIT_OK: i32 = 0;
pub(crate) const EXIT_ERROR: i32 = 1;
pub(crate) const EXIT_USAGE: i32 = 2;
pub(crate) const EXIT_MISSING_VAULT: i32 = 3;
pub(crate) const EXIT_SEARCH_MISS: i32 = 4;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(120);
/// Hit paths echoed in the report; the match itself uses every palette hit.
const REPORTED_HITS: usize = 10;

#[derive(Debug, PartialEq)]
enum Probe {
    Vault,
    Search {
        query: String,
        expect: Option<String>,
    },
}

#[derive(Debug, PartialEq)]
struct Request {
    probe: Probe,
    vault: PathBuf,
    timeout: Duration,
}

/// The finished check: exit code plus its JSON line.
#[derive(Debug)]
struct Outcome {
    code: i32,
    report: Value,
}

impl Outcome {
    fn new(code: i32, status: &str, mut fields: Value) -> Self {
        fields["status"] = status.into();
        Self {
            code,
            report: fields,
        }
    }
}

/// `Some(exit code)` for `okilum probe vault|search …`; `None` leaves every
/// other command line (including a folder named `probe`) to the launcher.
pub(crate) fn entry() -> Option<i32> {
    let arguments: Vec<_> = std::env::args_os().skip(1).collect();
    entry_with(&arguments)
}

fn entry_with(arguments: &[std::ffi::OsString]) -> Option<i32> {
    if !is_probe(arguments) {
        return None;
    }
    let Some(arguments) = arguments[1..]
        .iter()
        .map(|a| a.to_str().map(str::to_owned))
        .collect::<Option<Vec<_>>>()
    else {
        diagnostic_error!("okilum probe: arguments must be UTF-8");
        return Some(EXIT_USAGE);
    };
    if arguments.iter().any(|a| a == "-h" || a == "--help") {
        print!("{USAGE}");
        return Some(EXIT_OK);
    }
    let request = match parse(&arguments) {
        Ok(request) => request,
        Err(error) => {
            diagnostic_error!("okilum probe: {error:#}\n\n{USAGE}");
            return Some(EXIT_USAGE);
        }
    };
    let outcome = run(request);
    diagnostic_println!("{}", outcome.report);
    Some(outcome.code)
}

fn is_probe(arguments: &[std::ffi::OsString]) -> bool {
    arguments.first().and_then(|a| a.to_str()) == Some("probe")
        && matches!(
            arguments.get(1).and_then(|a| a.to_str()),
            Some("vault" | "search" | "-h" | "--help")
        )
}

fn parse(arguments: &[String]) -> Result<Request> {
    let mut iter = arguments.iter();
    let kind = iter
        .next()
        .context("name a probe: vault or search")?
        .clone();
    let mut positional = Vec::new();
    let mut expect = None;
    let mut timeout = DEFAULT_TIMEOUT;
    let mut literal = false;
    while let Some(argument) = iter.next() {
        if !literal && argument == "--" {
            literal = true;
            continue;
        }
        if !literal && argument.starts_with("--") {
            let mut value = || {
                iter.next()
                    .cloned()
                    .with_context(|| format!("{argument} needs a value"))
            };
            match argument.as_str() {
                "--expect" if kind == "search" => {
                    let note = value()?;
                    expect = Some(
                        okilum_core::vault::note_path(Path::new(&note))
                            .trim_start_matches("./")
                            .to_owned(),
                    );
                }
                "--timeout" => {
                    let seconds: f64 = value()?.parse().context("--timeout takes seconds")?;
                    ensure!(
                        seconds.is_finite() && seconds > 0.0 && seconds <= 86_400.0,
                        "--timeout must be more than 0 and at most 86400 seconds"
                    );
                    timeout = Duration::from_secs_f64(seconds);
                }
                other => bail!("unknown option {other}"),
            }
            continue;
        }
        positional.push(argument.clone());
    }
    let probe = match (kind.as_str(), positional.as_slice()) {
        ("vault", [_]) => Probe::Vault,
        ("search", [_, query]) => {
            ensure!(!query.trim().is_empty(), "the query is empty");
            Probe::Search {
                query: query.clone(),
                expect,
            }
        }
        ("vault", _) => bail!("vault takes one vault path"),
        ("search", _) => bail!("search takes a vault path and a query"),
        (other, _) => bail!("unknown probe {other}"),
    };
    Ok(Request {
        probe,
        vault: PathBuf::from(&positional[0]),
        timeout,
    })
}

fn run(request: Request) -> Outcome {
    let started = Instant::now();
    let probe_name = match request.probe {
        Probe::Vault => "vault",
        Probe::Search { .. } => "search",
    };
    let timeout = request.timeout;
    let mut outcome = bounded(timeout, move |cancel| check(&request, cancel));
    outcome.report["probe"] = probe_name.into();
    outcome.report["elapsed_ms"] = (started.elapsed().as_millis() as u64).into();
    outcome
}

/// Run `work` on its own thread and stop waiting at the deadline. The worker
/// sees `cancel` at every scan/index checkpoint; the process exits either way.
fn bounded(
    timeout: Duration,
    work: impl FnOnce(&AtomicBool) -> Outcome + Send + 'static,
) -> Outcome {
    let cancel = Arc::new(AtomicBool::new(false));
    let (send, receive) = std::sync::mpsc::channel();
    let worker_cancel = cancel.clone();
    let spawned = std::thread::Builder::new()
        .name("okilum-probe".into())
        .spawn(move || {
            let _ = send.send(work(&worker_cancel));
        });
    if let Err(error) = spawned {
        return failure("start", &error.into());
    }
    match receive.recv_timeout(timeout) {
        Ok(outcome) => outcome,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            cancel.store(true, Ordering::Relaxed);
            Outcome::new(
                EXIT_ERROR,
                "error",
                json!({
                    "reason": "timeout",
                    "message": format!("No result within {:.3} s", timeout.as_secs_f64()),
                }),
            )
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Outcome::new(
            EXIT_ERROR,
            "error",
            json!({ "reason": "panic", "message": "The probe stopped unexpectedly" }),
        ),
    }
}

fn failure(reason: &str, error: &anyhow::Error) -> Outcome {
    Outcome::new(
        EXIT_ERROR,
        "error",
        json!({ "reason": reason, "message": format!("{error:#}") }),
    )
}

fn check(request: &Request, cancel: &AtomicBool) -> Outcome {
    let root = match vault_root(&request.vault) {
        Ok(root) => root,
        Err(outcome) => return outcome,
    };
    let checkpoint = || -> Result<()> {
        if cancel.load(Ordering::Relaxed) {
            bail!("Probe timed out");
        }
        Ok(())
    };
    // The Reader's cold scan (metadata, every note's bytes once, backlinks)
    // without registering a local writer scope in account state.
    let (vault, sources) =
        match okilum_core::vault::Vault::scan_snapshot_read_only_with(&root, &mut |_, _| {
            checkpoint()
        }) {
            Ok(scanned) => scanned,
            Err(error) => return failure("scan", &error),
        };
    let mut fields = json!({
        "vault": root.to_string_lossy(),
        "notes": vault.notes.len(),
        "unreadable": vault.unreadable.len(),
        "cloud_pending": vault.cloud_placeholders.len(),
    });
    let Probe::Search { query, expect } = &request.probe else {
        return Outcome::new(EXIT_OK, "ok", fields);
    };
    fields["query"] = query.as_str().into();
    if let Some(expect) = expect {
        fields["expect"] = expect.as_str().into();
    }
    // The same documents the Reader indexes (`Snapshot::search_documents`).
    let documents: Vec<_> = vault
        .notes
        .iter()
        .filter_map(|note| {
            let (text, _) =
                okilum_core::text_encoding::decode_note(sources.get(&note.path)?).ok()?;
            Some(okilum_core::search::SearchDocument {
                path: note.path.clone(),
                title: note.title.clone(),
                text: text.into_owned(),
            })
        })
        .collect();
    let searcher = match okilum_core::search::Searcher::build_snapshot_in_memory(
        &vault,
        &documents,
        &mut |_, _| checkpoint(),
    ) {
        Ok(searcher) => searcher,
        Err(error) => return failure("index", &error),
    };
    if let Err(error) = checkpoint() {
        return failure("index", &error);
    }
    // The palette's full-text query: default file filter, current inventory.
    let inventory = okilum_shell_kit::quick_open::eligible_paths(&vault);
    let hits = match super::reader_agent_search::AgentSearch::default().search(
        &searcher,
        inventory.iter().map(String::as_str),
        query,
        okilum_shell_kit::quick_open::QUERY_LIMIT,
    ) {
        Ok(hits) => hits,
        Err(error) => return failure("query", &error),
    };
    fields["hits"] = hits.len().into();
    fields["paths"] = hits
        .iter()
        .take(REPORTED_HITS)
        .map(|hit| hit.path.as_str())
        .collect::<Vec<_>>()
        .into();
    let found = match expect {
        Some(expect) => hits.iter().any(|hit| hit.path == *expect),
        None => !hits.is_empty(),
    };
    if found {
        Outcome::new(EXIT_OK, "ok", fields)
    } else {
        Outcome::new(EXIT_SEARCH_MISS, "search_miss", fields)
    }
}

/// A canonical, readable vault directory, or the outcome explaining why not.
fn vault_root(path: &Path) -> std::result::Result<PathBuf, Outcome> {
    let missing = |message: String| {
        Outcome::new(
            EXIT_MISSING_VAULT,
            "missing_vault",
            json!({ "vault": path.to_string_lossy(), "message": message }),
        )
    };
    let root = match okilum_core::vault::canonical_root(path) {
        Ok(root) => root,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(missing("The vault folder does not exist".into()))
        }
        Err(error) => {
            return Err(failure(
                "open",
                &anyhow::Error::from(error).context("The vault folder is inaccessible"),
            ))
        }
    };
    if !root.is_dir() {
        return Err(missing("The vault path is not a folder".into()));
    }
    if let Err(error) = std::fs::read_dir(&root) {
        return Err(failure(
            "open",
            &anyhow::Error::from(error).context("The vault folder cannot be read"),
        ));
    }
    Ok(root)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::ffi::OsString;

    fn args(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    fn request(list: &[&str]) -> Result<Request> {
        parse(&list.iter().map(|a| a.to_string()).collect::<Vec<_>>())
    }

    fn vault() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("Lantern.md"),
            "# Lantern\n\nThe quick brown fox guards the orchard ledger.\n",
        )
        .unwrap();
        std::fs::create_dir(dir.path().join("Projects")).unwrap();
        std::fs::write(
            dir.path().join("Projects/Pears.md"),
            "# Pears\n\nGolden pears are ready. See [[Lantern]].\n",
        )
        .unwrap();
        dir
    }

    /// Every path with its bytes and modification time.
    fn tree(root: &Path) -> BTreeMap<PathBuf, (Vec<u8>, std::time::SystemTime)> {
        let mut out = BTreeMap::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                let meta = std::fs::symlink_metadata(&path).unwrap();
                let bytes = if meta.is_dir() {
                    stack.push(path.clone());
                    vec![]
                } else {
                    std::fs::read(&path).unwrap()
                };
                out.insert(path, (bytes, meta.modified().unwrap()));
            }
        }
        out
    }

    fn probe(list: &[&str]) -> Outcome {
        run(request(list).unwrap())
    }

    #[test]
    fn only_probe_subcommands_leave_the_launcher() {
        for list in [
            &["probe", "vault", "/v"][..],
            &["probe", "search", "/v", "q"],
            &["probe", "--help"],
        ] {
            assert!(is_probe(&args(list)), "{list:?}");
        }
        // A folder named `probe`, GUI flags and other subcommands still launch.
        for list in [
            &[][..],
            &["probe"],
            &["probe", "/notes"],
            &["--vault", "/v", "--query", "fox"],
            &["/notes/probe"],
            &["sync", "status"],
            &["--", "probe", "vault"],
        ] {
            assert!(!is_probe(&args(list)), "{list:?}");
            assert_eq!(entry_with(&args(list)), None, "{list:?}");
        }
    }

    #[test]
    fn gui_flags_still_parse_as_a_launch() {
        let parsed = super::super::reader_open::parse_args(
            args(&["--vault", "/notes", "--query", "fox", "--jump"]),
            super::super::Opts::default(),
        );
        let Ok(super::super::reader_open::Command::Launch(opts)) = parsed else {
            panic!("expected a launch");
        };
        assert_eq!(opts.vault.as_deref(), Some(Path::new("/notes")));
        assert_eq!(opts.query.as_deref(), Some("fox"));
        assert!(opts.jump);
    }

    #[test]
    fn parses_probes_and_rejects_bad_usage() {
        assert_eq!(
            request(&["vault", "/v"]).unwrap(),
            Request {
                probe: Probe::Vault,
                vault: "/v".into(),
                timeout: DEFAULT_TIMEOUT,
            }
        );
        assert_eq!(
            request(&[
                "search",
                "/v",
                "--expect",
                "./Projects/Pears.md",
                "golden pears",
                "--timeout",
                "2.5"
            ])
            .unwrap(),
            Request {
                probe: Probe::Search {
                    query: "golden pears".into(),
                    expect: Some("Projects/Pears.md".into()),
                },
                vault: "/v".into(),
                timeout: Duration::from_millis(2500),
            }
        );
        // A query that looks like an option goes after `--`.
        assert!(matches!(
            request(&["search", "/v", "--", "--flag"]).unwrap().probe,
            Probe::Search { query, .. } if query == "--flag"
        ));
        for bad in [
            &["vault"][..],
            &["vault", "/a", "/b"],
            &["vault", "/v", "--expect", "x.md"],
            &["search", "/v"],
            &["search", "/v", "  "],
            &["search", "/v", "q", "--timeout", "0"],
            &["search", "/v", "q", "--timeout", "nan"],
            &["search", "/v", "q", "--timeout"],
            &["search", "/v", "q", "--limit", "3"],
            &["index", "/v"],
        ] {
            assert!(request(bad).is_err(), "{bad:?}");
        }
        assert_eq!(
            entry_with(&args(&["probe", "vault"])),
            Some(EXIT_USAGE),
            "usage errors exit 2"
        );
    }

    #[test]
    fn vault_probe_reports_notes_without_writing() {
        let dir = vault();
        let before = tree(dir.path());
        let outcome = probe(&["vault", dir.path().to_str().unwrap()]);
        assert_eq!(outcome.code, EXIT_OK, "{}", outcome.report);
        assert_eq!(outcome.report["status"], "ok");
        assert_eq!(outcome.report["probe"], "vault");
        assert_eq!(outcome.report["notes"], 2);
        assert_eq!(outcome.report["unreadable"], 0);
        assert_eq!(tree(dir.path()), before, "the vault stays untouched");
    }

    #[test]
    fn missing_vault_has_its_own_status() {
        let dir = vault();
        let absent = dir.path().join("absent");
        let file = dir.path().join("Lantern.md");
        for path in [&absent, &file] {
            for list in [
                vec!["vault", path.to_str().unwrap()],
                vec!["search", path.to_str().unwrap(), "fox"],
            ] {
                let outcome = probe(&list);
                assert_eq!(outcome.code, EXIT_MISSING_VAULT, "{}", outcome.report);
                assert_eq!(outcome.report["status"], "missing_vault");
            }
        }
        assert!(!absent.exists());
    }

    #[test]
    fn search_finds_a_known_hit_and_reports_a_miss() {
        let dir = vault();
        let root = dir.path().to_str().unwrap();
        let before = tree(dir.path());
        let hit = probe(&["search", root, "golden pears"]);
        assert_eq!(hit.code, EXIT_OK, "{}", hit.report);
        assert_eq!(hit.report["status"], "ok");
        assert_eq!(hit.report["hits"], 1);
        assert_eq!(hit.report["paths"][0], "Projects/Pears.md");
        // Stemming and ranking come from the product engine: `guarding` → guard.
        let expected = probe(&["search", root, "guarding", "--expect", "Lantern.md"]);
        assert_eq!(expected.code, EXIT_OK, "{}", expected.report);
        let miss = probe(&["search", root, "zeppelin"]);
        assert_eq!(miss.code, EXIT_SEARCH_MISS, "{}", miss.report);
        assert_eq!(miss.report["status"], "search_miss");
        assert_eq!(miss.report["hits"], 0);
        // Hits elsewhere do not satisfy an expected note.
        let wrong = probe(&["search", root, "golden", "--expect", "Lantern.md"]);
        assert_eq!(wrong.code, EXIT_SEARCH_MISS, "{}", wrong.report);
        assert_eq!(wrong.report["hits"], 1);
        assert_eq!(tree(dir.path()), before, "the vault stays untouched");
    }

    #[test]
    fn a_query_the_engine_rejects_is_an_operational_failure() {
        let dir = vault();
        let outcome = probe(&["search", dir.path().to_str().unwrap(), "nosuchfield:x"]);
        assert_eq!(outcome.code, EXIT_ERROR, "{}", outcome.report);
        assert_eq!(outcome.report["status"], "error");
        assert_eq!(outcome.report["reason"], "query");
    }

    #[test]
    fn a_stuck_probe_times_out_and_is_cancelled() {
        let (seen, observed) = std::sync::mpsc::channel();
        let started = Instant::now();
        let outcome = bounded(Duration::from_millis(50), move |cancel| {
            while !cancel.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(5));
            }
            let _ = seen.send(());
            Outcome::new(EXIT_OK, "ok", json!({}))
        });
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(outcome.code, EXIT_ERROR);
        assert_eq!(outcome.report["status"], "error");
        assert_eq!(outcome.report["reason"], "timeout");
        observed.recv_timeout(Duration::from_secs(5)).unwrap();
    }
}
