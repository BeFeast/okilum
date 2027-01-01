//! Now after a start of the app and during a refresh (#4107).
use ::core::prelude::v1::test;
use gpui::*;
use okilum_core::vault::warm::Snapshot;
use okilum_shell::reader_loading_fixture::{
    load_source_bank, prepare_first, prepare_rest_with_early_now, Cancellation, Event, Opts,
};
use okilum_shell::reader_workbench_fixture::{reader_sidebar, WorkbenchReader};
use okilum_shell_kit::reader_actions::ToggleNotes;
use okilum_shell_text::now_workbench_ui::{self as ui, Refresh};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

struct Start {
    fixture: tempfile::TempDir,
    root: PathBuf,
}

impl Start {
    fn new() -> Self {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("vault");
        std::fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        Self { fixture, root }
    }

    /// One note of a project, last edited `minutes` ago.
    fn note(&self, project: &str, minutes: u64) -> String {
        let rel = format!("Dev/Projects/{project}/note.md");
        write(
            &self.root.join(&rel),
            &format!("# {project}\n"),
            minutes * 60,
        );
        rel
    }

    fn opts(&self) -> Opts {
        Opts {
            vault: Some(self.root.clone()),
            note: Some(String::new()),
            index_dir: Some(self.fixture.path().join("cache")),
            session_directory: Some(self.fixture.path().join("state")),
            ..Default::default()
        }
    }

    /// The previous session: it read the whole vault and saved its cache.
    fn previous_session(&self) {
        prepare(&self.root, &self.opts(), &|_| {});
    }

    /// The next start, held after the saved source bank was loaded and before
    /// anything of the vault is read again.
    fn restart<'a>(
        &self,
        cx: &'a mut TestAppContext,
    ) -> (
        WorkbenchReader,
        &'a mut VisualTestContext,
        async_channel::Sender<()>,
    ) {
        let (release, hold) = async_channel::bounded(1);
        let (reader, visual) = WorkbenchReader::load(
            cx,
            Opts {
                preparation_hold: Some(hold),
                ..self.opts()
            },
        );
        visual.run_until_parked();
        reader.update(visual, |r| {
            r.set_now_page(true);
            r.notify();
        });
        visual.run_until_parked();
        (reader, visual, release)
    }
}

fn write(path: &Path, text: &str, seconds_ago: u64) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
    let at = SystemTime::now() - Duration::from_secs(seconds_ago);
    let file = std::fs::File::options().write(true).open(path).unwrap();
    file.set_modified(at).unwrap();
}

/// The preparation of one start without a window, as its worker runs it.
fn prepare(root: &Path, opts: &Opts, early_now: &dyn Fn(&Snapshot)) -> Event {
    let first = prepare_first(opts, &Cancellation::default()).unwrap();
    let Event::First { snapshot, .. } = first else {
        panic!("first publication")
    };
    let saved = snapshot
        .map(|saved| *saved)
        .or_else(|| load_source_bank(root, opts));
    if let Some(saved) = &saved {
        early_now(saved);
    }
    let (send, _receive) = async_channel::unbounded();
    let cancel = Cancellation::default();
    prepare_rest_with_early_now(root, opts, &cancel, &send, saved, early_now).unwrap()
}

fn row(visual: &mut VisualTestContext, project: &str) -> Option<Bounds<Pixels>> {
    let selector = format!("now-project-Dev/Projects/{project}");
    visual.debug_bounds(Box::leak(selector.into_boxed_str()))
}

#[gpui::test]
fn a_restart_shows_saved_rows_first_and_corrects_them_after_the_refresh(cx: &mut TestAppContext) {
    let start = Start::new();
    start.note("Kept", 10);
    let gone = start.note("Gone", 20);
    start.previous_session();
    std::fs::remove_dir_all(start.root.join(&gone).parent().unwrap()).unwrap();
    start.note("Added", 1);

    let (reader, visual, release) = start.restart(cx);
    assert!(row(visual, "Kept").is_some(), "saved rows before the scan");
    assert!(row(visual, "Added").is_none(), "the vault was not read yet");
    assert_eq!(reader.now_refresh(visual), Refresh::Updating);
    let accepted = reader.update(visual, |r| r.accepted_workbench());
    assert_eq!(accepted.rows().count(), 0, "saved rows are only shown");

    assert!(row(visual, "Gone").is_some(), "not corrected yet");

    release.try_send(()).unwrap();
    visual.run_until_parked();
    assert_eq!(reader.now_refresh(visual), Refresh::Current);
    assert!(row(visual, "Kept").is_some());
    assert!(row(visual, "Added").is_some());
    assert!(row(visual, "Gone").is_none());

    // Control: the same click on a row whose note exists opens it.
    let kept = row(visual, "Kept").unwrap();
    visual.simulate_click(kept.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(!reader.showing_now_feed(visual));
}

#[gpui::test]
fn loading_and_an_empty_vault_look_different(cx: &mut TestAppContext) {
    let start = Start::new();
    let (reader, visual, release) = start.restart(cx);
    assert!(visual.debug_bounds("now-preparing").is_some());
    assert!(visual.debug_bounds("now-projects-empty").is_none());
    release.try_send(()).unwrap();
    visual.run_until_parked();
    assert_eq!(reader.now_refresh(visual), Refresh::Current);
    assert!(visual.debug_bounds("now-projects-empty").is_some());
    assert!(visual.debug_bounds("now-preparing").is_none());
}

#[gpui::test]
fn a_failed_first_read_is_not_shown_as_loading(cx: &mut TestAppContext) {
    let start = Start::new();
    start.note("App", 5);
    let (reader, visual, release) = start.restart(cx);
    assert!(visual.debug_bounds("now-preparing").is_some());
    std::fs::remove_dir_all(&start.root).unwrap();
    release.try_send(()).unwrap();
    visual.run_until_parked();
    assert_eq!(reader.now_refresh(visual), Refresh::Failed);
    assert!(visual.debug_bounds("now-unavailable").is_some());
    assert!(visual.debug_bounds("now-preparing").is_none());
}

#[gpui::test]
fn a_failed_refresh_keeps_the_saved_rows_and_says_so(cx: &mut TestAppContext) {
    let start = Start::new();
    start.note("App", 5);
    start.previous_session();
    let (reader, visual, release) = start.restart(cx);
    std::fs::remove_dir_all(&start.root).unwrap();
    release.try_send(()).unwrap();
    visual.run_until_parked();
    assert_eq!(reader.now_refresh(visual), Refresh::Failed);
    assert!(row(visual, "App").is_some());
}

#[gpui::test]
fn a_refresh_keeps_rows_reading_place_and_selection(cx: &mut TestAppContext) {
    let start = Start::new();
    for project in 0..60 {
        start.note(&format!("P{project:02}"), 10 + project);
    }
    let (reader, visual, release) = start.restart(cx);
    release.try_send(()).unwrap();
    visual.run_until_parked();
    reader.update(visual, |r| {
        r.sidebar_mut().now_expanded.insert("domain-Dev".into());
        r.set_current_rel("Dev/Projects/P20/note.md");
        // P18 is the first row in view, partly scrolled out.
        r.scroll_projects(-(24. + 18. * 26. + 7.));
    });
    visual.run_until_parked();
    let read = row(visual, "P19").unwrap();
    let selected = visual.debug_bounds("now-current-project").unwrap();

    // Two new projects come first and the row at the top edge goes away.
    start.note("New1", 1);
    start.note("New2", 2);
    std::fs::remove_dir_all(start.root.join("Dev/Projects/P18")).unwrap();
    reader.update_in(visual, |r, window| r.rescan(window));
    assert!(
        reader.workbench_ready(visual).is_some(),
        "rows stay during a refresh"
    );
    assert_eq!(reader.now_refresh(visual), Refresh::Updating);
    visual.run_until_parked();
    assert_eq!(reader.now_refresh(visual), Refresh::Current);
    let rows = reader.workbench_ready(visual).unwrap().view.active.len();
    assert_eq!(rows, 61, "the changed vault was published");
    // P18 gave its place to P19, the next row still there.
    let moved = row(visual, "P19").unwrap().origin.y - read.origin.y;
    let selection = visual.debug_bounds("now-current-project").unwrap();
    assert_eq!(moved, px(0.), "the list did not jump");
    assert_eq!(selection.origin.y, selected.origin.y);
}

/// The rows of Now are not confirmed yet: the newest choice is opened, whatever
/// order the files are read in.
#[gpui::test]
fn the_newest_of_two_rows_is_opened(cx: &mut TestAppContext) {
    let start = Start::new();
    let older = start.note("Older", 10);
    let newer = start.note("Newer", 20);
    start.previous_session();
    let (reader, visual, _load) = start.restart(cx);
    let (first, hold_first) = async_channel::bounded(1);
    let (second, hold_second) = async_channel::bounded(1);
    reader.update_in(visual, |r, window| {
        r.open_row(&older, Some(hold_first), window);
        r.open_row(&newer, Some(hold_second), window);
    });
    visual.run_until_parked();
    let shown = |visual: &mut VisualTestContext| reader.update(visual, |r| r.current_rel());
    first.try_send(()).unwrap();
    visual.run_until_parked();
    assert_eq!(shown(visual), "", "the older choice is not opened");
    second.try_send(()).unwrap();
    visual.run_until_parked();
    assert_eq!(shown(visual), newer);
    assert!(!reader.showing_now_feed(visual));
}

#[gpui::test]
fn an_older_missing_row_does_not_replace_the_newest(cx: &mut TestAppContext) {
    let start = Start::new();
    let gone = start.note("Gone", 10);
    let kept = start.note("Kept", 20);
    start.previous_session();
    std::fs::remove_file(start.root.join(&gone)).unwrap();
    let (reader, visual, _load) = start.restart(cx);
    let (first, hold_first) = async_channel::bounded(1);
    reader.update_in(visual, |r, window| {
        r.open_row(&gone, Some(hold_first), window);
        r.open_row(&kept, None, window);
    });
    visual.run_until_parked();
    first.try_send(()).unwrap();
    visual.run_until_parked();
    let (_, notice) = reader.update(visual, |r| r.view());
    assert_eq!(notice, None, "the dropped result says nothing");
    assert_eq!(reader.update(visual, |r| r.current_rel()), kept);
}

/// Clicks a row whose note is gone, chooses `view` before the result arrives,
/// and expects the message with nothing else changed.
fn missing_row(cx: &mut TestAppContext, view: Option<&str>) {
    let start = Start::new();
    let gone = start.note("Gone", 10);
    let kept = start.note("Kept", 20);
    start.previous_session();
    std::fs::remove_file(start.root.join(&gone)).unwrap();
    let (reader, visual, _load) = start.restart(cx);
    // The note that was open before Now.
    reader.update_in(visual, |r, window| r.open_row(&kept, None, window));
    visual.run_until_parked();
    let (opening, hold) = async_channel::bounded(1);
    reader.update_in(visual, |r, window| {
        r.set_now_page(true);
        r.open_row(&gone, Some(hold), window);
    });
    if let Some(view) = view {
        reader.update_in(visual, |r, window| r.choose_view(view, window));
    }
    visual.run_until_parked();
    let (before, notice) = reader.update(visual, |r| r.view());
    assert_eq!(notice, None);
    assert!(before.contains("now=false") && before.contains(&kept));
    opening.try_send(()).unwrap();
    visual.run_until_parked();
    let (after, notice) = reader.update(visual, |r| r.view());
    assert_eq!(after, before, "only the message is new");
    let message = okilum_core::note_symlink::UNAVAILABLE;
    assert_eq!(notice.as_deref(), Some(message), "as from any other list");
}

#[gpui::test]
fn a_missing_row_says_so_and_changes_nothing_else(cx: &mut TestAppContext) {
    missing_row(cx, None);
}

#[gpui::test]
fn a_missing_row_keeps_a_later_tree(cx: &mut TestAppContext) {
    missing_row(cx, Some("tree"));
}

#[gpui::test]
fn a_missing_row_keeps_later_areas(cx: &mut TestAppContext) {
    missing_row(cx, Some("all-areas"));
}

#[gpui::test]
fn a_missing_row_keeps_a_later_search(cx: &mut TestAppContext) {
    missing_row(cx, Some("search"));
}

/// Retry starts another load; an opening from before it is not taken over.
#[gpui::test]
fn a_retry_drops_an_opening_from_before_it(cx: &mut TestAppContext) {
    let start = Start::new();
    let note = start.note("App", 10);
    start.previous_session();
    let (reader, visual, _load) = start.restart(cx);
    let (opening, hold) = async_channel::bounded(1);
    reader.update_in(visual, |r, window| {
        r.open_row(&note, Some(hold), window);
        r.retry(window);
    });
    visual.run_until_parked();
    let _ = opening.try_send(());
    visual.run_until_parked();
    assert_eq!(reader.update(visual, |r| r.current_rel()), "");
}

/// Prints the memory of one early build and the time to keep a scrolled list
/// in place, which runs on the UI thread.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "measurement"]
fn now_early_cost() {
    let resident = |key: &str| {
        let status = std::fs::read_to_string("/proc/self/status").unwrap();
        let line = status.lines().find(|line| line.starts_with(key)).unwrap();
        let kib = line.split_whitespace().nth(1).unwrap();
        kib.parse::<f64>().unwrap() / 1024.
    };
    // Each sample is a new process: heap freed by earlier work would be reused
    // and hide what the build needs.
    const FIXTURE: &str = "OKILUM_NOW_COST_FIXTURE";
    if let Some(fixture) = std::env::var_os(FIXTURE).map(PathBuf::from) {
        let root = fixture.join("vault");
        let opts = Opts {
            index_dir: Some(fixture.join("cache")),
            ..Default::default()
        };
        let bank = load_source_bank(&root, &opts).unwrap();
        std::fs::write("/proc/self/clear_refs", "5").unwrap();
        let before = resident("VmRSS");
        let copy = bank.clone();
        let copied = resident("VmRSS");
        let early = ui::early(&copy, &root).unwrap();
        println!(
            "\nNOW memory MiB: before {before:.1}, copy +{:.1}, peak +{:.1}, kept +{:.1}",
            copied - before,
            resident("VmHWM") - before,
            resident("VmRSS") - before
        );
        drop((copy, early));
        return;
    }
    let start = Start::new();
    timing_vault(&start, 9400);
    start.previous_session();
    for _ in 0..5 {
        let name = std::thread::current().name().unwrap().to_owned();
        let sample = std::process::Command::new(std::env::current_exe().unwrap())
            .args([&name, "--exact", "--ignored", "--nocapture"])
            .env(FIXTURE, start.root.parent().unwrap())
            .status()
            .unwrap();
        assert!(sample.success());
    }
    for projects in [200, 2000, 9400] {
        let now = 40 * okilum_core::workbench::DAY;
        let index = |shift: u64| {
            let mut index = okilum_core::workbench::Index::default();
            for n in 0..projects {
                let path = format!("Dev/Projects/P{n:05}/note.md");
                index.replace(&path, "", now - 60 * (1 + (n + shift * 7) % projects));
            }
            index.refresh(now, now - 1000, now - okilum_core::workbench::DAY);
            index
        };
        let (previous, next) = (index(0), index(1));
        let (activity, open) = (Default::default(), ["domain-Dev".to_owned()].into());
        let list = |index| ui::Projects {
            index,
            t3_activity: &activity,
            current_rel: "",
            now_expanded: &open,
        };
        let mut times: Vec<f64> = (0..21)
            .map(|_| {
                let started = Instant::now();
                let offset = projects as f32 * 13.;
                std::hint::black_box(ui::anchored_shift(&list(&previous), &list(&next), offset));
                started.elapsed().as_secs_f64() * 1000.
            })
            .collect();
        times.sort_by(f64::total_cmp);
        println!(
            "NOW anchor {projects} expanded projects: median {:.3} ms, worst {:.3} ms",
            times[10], times[20]
        );
    }
}

/// The first start has nothing saved: its rows come from the finished scan,
/// not after the search data. An unchanged restart builds them only once.
#[test]
fn early_rows_do_not_wait_for_search_data() {
    let start = Start::new();
    start.note("App", 5);
    let generations = start.fixture.path().join("cache/generations");
    let calls = RefCell::new(Vec::new());
    let early = |snapshot: &Snapshot| {
        let rows = ui::early(snapshot, &start.root).map(|early| early.index.view.active.len());
        calls.borrow_mut().push((rows, generations.exists()));
    };
    prepare(&start.root, &start.opts(), &early);
    assert!(generations.exists(), "search data control");
    assert_eq!(calls.take(), [(Some(1), false)]);
    prepare(&start.root, &start.opts(), &early);
    assert_eq!(calls.borrow().len(), 1, "saved rows only");
}

/// `cargo test … now_start_timing -- --ignored --nocapture`: when Now has rows
/// after a start, with (`after`) and without (`before`) the early rows, on the
/// same vault in one process. Everything runs as in the app except the window.
/// `before` waits for the incremental baseline and then for 500 ms, as a first
/// publication used to.
#[test]
#[ignore = "measurement"]
fn now_start_timing() {
    let notes = std::env::var("OKILUM_NOW_NOTES").map_or(9400_usize, |n| n.parse().unwrap());
    let rounds = std::env::var("OKILUM_NOW_ROUNDS").map_or(5, |n| n.parse().unwrap());
    let start = Start::new();
    timing_vault(&start, notes);
    let mut table = std::collections::BTreeMap::<(String, String), Vec<f64>>::new();
    // Round 0 warms the file cache and is not counted.
    for round in 0..=rounds {
        let mut order = ["before", "after"];
        order.rotate_left(round % 2);
        for variant in order {
            let cache = start.fixture.path().join(format!("{variant}-{round}"));
            for kind in ["first start", "restart"] {
                let measured = timed_start(&start, &cache, variant == "after");
                for (step, ms) in measured.into_iter().filter(|_| round > 0) {
                    let key = (format!("{kind} {variant}"), step);
                    table.entry(key).or_default().push(ms);
                }
            }
            std::fs::remove_dir_all(cache).unwrap();
        }
    }
    println!("NOW notes={notes} rounds={rounds}");
    for ((case, step), mut samples) in table {
        samples.sort_by(f64::total_cmp);
        let (low, high) = (samples[0], samples[samples.len() - 1]);
        let median = samples[samples.len() / 2];
        println!("NOW {case:<19} {step:<32} {median:>8.1} ({low:.1}-{high:.1})");
    }
}

fn timing_vault(start: &Start, notes: usize) {
    for n in 0..notes {
        let project = n % 200;
        let text = format!(
            "---\ntitle: Note {n}\ntype: note\nstatus: active\ntags: [a, b{}]\n---\n# Note {n}\n\n\
             See [[note-{:05}]] and [[note-{:05}]].\n\n{}",
            n % 17,
            (n * 7 + 1) % notes,
            (n * 13 + 5) % notes,
            "Plain paragraph with several ordinary words in it.\n\n".repeat(20 + n % 30),
        );
        let path = format!("Dev/Projects/P{project:03}/s{}/note-{n:05}.md", n % 3);
        write(&start.root.join(path), &text, (n as u64 * 397) % 3_000_000);
    }
}

fn timed_start(start: &Start, cache: &Path, early: bool) -> Vec<(String, f64)> {
    use okilum_shell_platform::diagnostic_trace::Trace;
    let state = tempfile::tempdir().unwrap();
    let trace = Trace::new(Some(state.path().into()), Some(start.root.clone()));
    let opts = Opts {
        index_dir: Some(cache.join("cache")),
        session_directory: Some(cache.join("state")),
        diagnostics: Some(trace.clone()),
        ..start.opts()
    };
    let started = Instant::now();
    let ms = move || started.elapsed().as_secs_f64() * 1000.;
    let (send, receive) = std::sync::mpsc::channel();
    let ready = prepare(&start.root, &opts, &|snapshot| {
        if early {
            let (snapshot, root, send) = (snapshot.clone(), start.root.clone(), send.clone());
            std::thread::spawn(move || {
                let built = Instant::now();
                if ui::early(&snapshot, &root).is_some() {
                    let _ = send.send((ms(), built.elapsed().as_secs_f64() * 1000.));
                }
            });
        }
    });
    let mut steps = vec![("1 vault ready".to_owned(), ms())];
    let Event::Ready {
        move_snapshot,
        vault,
        ..
    } = ready
    else {
        panic!("ready")
    };
    let mut last = ms();
    let mut step = |name: &str| {
        let now = ms();
        let taken = now - last;
        last = now;
        (format!("  {name}"), taken)
    };
    let _tasks = okilum_shell_text::reader_tasks::from_snapshot(&move_snapshot);
    steps.push(step("index tasks"));
    let _projects = okilum_core::projects::Index::from_snapshot(&move_snapshot);
    steps.push(step("index projects"));
    let query = okilum_shell_text::reader_view_query_index::load(&vault, &move_snapshot);
    steps.push(step("index view query"));
    let index = ui::from_snapshot(&move_snapshot, &vault.root, &query);
    steps.push(step("index Now"));
    let _labels = ui::labels(&index);
    let accepted = ms();
    let _state =
        okilum_core::vault::warm::incremental::State::new((*vault).clone(), *move_snapshot);
    steps.push(step("incremental state"));
    // `before`: with the other indexes, then the fixed wait.
    let current = if early { accepted } else { ms() + 500. };
    steps.push(("2 current rows".into(), current));
    drop(send);
    let first = receive.iter().next();
    if let Some((at, build)) = first {
        steps.push(("0 first rows".into(), at));
        steps.push(("  early build".into(), build));
    } else {
        steps.push(("0 first rows".into(), current));
    }
    trace.flush();
    let log = std::fs::read_to_string(state.path().join("reader-diagnostic.log")).unwrap();
    for line in log.lines() {
        let line: serde_json::Value = serde_json::from_str(line).unwrap();
        let details = &line["details"];
        let Some(taken) = details["duration_ms"].as_f64().filter(|taken| *taken >= 1.) else {
            continue;
        };
        let name = details["name"].as_str().filter(|name| !name.is_empty());
        let phase = line["phase"].as_str().unwrap();
        let name = name.map_or(phase.to_owned(), |name| format!("scan: {name}"));
        steps.push((format!("  {name}"), taken));
    }
    steps
}

#[gpui::test]
fn empty_start_keeps_the_areas_return_when_all_files_is_restored(cx: &mut TestAppContext) {
    let start = Start::new();
    let descriptor = start.root.join(".okilum/vault.json");
    std::fs::create_dir_all(descriptor.parent().unwrap()).unwrap();
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/lifecycle-vault/.okilum/vault.json"),
        descriptor,
    )
    .unwrap();
    start.note("App", 1);
    let opts = start.opts();
    let path = reader_sidebar::State::path(opts.session_directory.as_ref().unwrap(), &start.root);
    let mut saved = reader_sidebar::State::default();
    saved.choose_all_files(true);
    saved.save(&path).unwrap();

    // Hold inventory after the first publication has read the descriptor.
    let (release, hold) = async_channel::bounded(1);
    let (_reader, visual) = WorkbenchReader::load(
        cx,
        Opts {
            preparation_hold: Some(hold),
            ..opts
        },
    );
    visual.run_until_parked();
    visual.dispatch_action(ToggleNotes);
    visual.run_until_parked();
    let areas = visual
        .debug_bounds("tree-areas")
        .expect("Areas must be available before inventory publication");
    visual.simulate_click(areas.center(), Modifiers::default());
    let all_files = visual
        .debug_bounds("areas-all-files")
        .expect("All files must be selectable before inventory publication");
    visual.simulate_click(all_files.center(), Modifiers::default());

    release.try_send(()).unwrap();
    visual.run_until_parked();
    assert!(visual.debug_bounds("tree-areas").is_some());
    assert!(reader_sidebar::State::load(&path).all_files());
}
