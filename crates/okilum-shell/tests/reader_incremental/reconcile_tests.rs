//! Rebinding derived views must not require rewriting equal canonical sources.
use gpui::{px, size, TestAppContext, VisualTestContext};
use okilum_shell::reader_incremental_fixture::{self as harness, IncrementalReader, ReaderRef};
use std::sync::Arc;

#[derive(Clone, Copy, Debug)]
enum Consumer {
    Tasks,
    Projects,
    Now,
}

fn mounted<'a>(
    cx: &'a mut TestAppContext,
    temp: &tempfile::TempDir,
) -> (IncrementalReader, &'a mut VisualTestContext) {
    cx.executor().allow_parking();
    cx.update(harness::init);
    let root = temp.path().join("vault");
    std::fs::create_dir_all(root.join("Demo")).unwrap();
    std::fs::write(
        root.join("Work.md"),
        "# Work\n\n- [ ] First task\n- [ ] Second task\n",
    )
    .unwrap();
    std::fs::write(
        root.join("Demo/@index.md"),
        "---\ntype: Project\nstatus: active\n---\n# Demo\n",
    )
    .unwrap();
    let (reader, visual) = IncrementalReader::open(
        cx,
        root,
        "Work.md",
        temp.path().join("cache"),
        temp.path().join("state"),
    );
    visual.simulate_resize(size(px(1400.), px(960.)));
    (reader, visual)
}

fn present(reader: &ReaderRef<'_>, consumer: Consumer) -> bool {
    match consumer {
        Consumer::Tasks => reader
            .tasks_index()
            .is_some_and(|index| index.note_tasks("Work.md").len() == 2),
        Consumer::Projects => reader
            .projects()
            .rows()
            .iter()
            .any(|p| p.path == "Demo/@index.md"),
        Consumer::Now => reader.workbench().rows().any(|row| row.path == "Work.md"),
    }
}

async fn exercise(cx: &mut TestAppContext, consumer: Consumer) {
    let temp = tempfile::tempdir().unwrap();
    let (reader, visual) = mounted(cx, &temp);
    reader
        .condition(visual, |reader| {
            reader.incremental_state().is_some()
                && !reader.incremental_initializing()
                && !reader.incremental_active()
                && [Consumer::Tasks, Consumer::Projects, Consumer::Now]
                    .into_iter()
                    .all(|consumer| present(reader, consumer))
        })
        .await;
    let path = match consumer {
        Consumer::Projects => "Demo/@index.md",
        _ => "Work.md",
    };
    let source = std::fs::read(temp.path().join("vault").join(path)).unwrap();
    let generation = reader.update(visual, |reader| {
        reader.stop_watcher();
        let generation = reader
            .incremental_state()
            .unwrap()
            .snapshot
            .search_generation
            .clone();
        assert!(
            generation.is_some(),
            "positive control: a committed search baseline exists"
        );
        match consumer {
            Consumer::Tasks => reader.set_tasks_index(Some(Arc::default())),
            Consumer::Projects => reader.set_projects(Arc::default()),
            Consumer::Now => reader.retire_workbench(),
        }
        assert!(
            !present(&reader.view(), consumer),
            "positive control: derived view was retired"
        );
        reader.start_incremental(okilum_core::Changes {
            changed: [path.to_owned()].into_iter().collect(),
            ..Default::default()
        });
        reader.notify();
        generation
    });
    reader
        .condition(visual, move |reader| {
            !reader.incremental_active()
                && reader.incremental_state().is_some()
                && present(reader, consumer)
        })
        .await;
    reader.read_with(visual, |reader| {
        assert_eq!(
            reader
                .incremental_state()
                .unwrap()
                .snapshot
                .search_generation,
            generation,
            "rehydrating a derived view must not rewrite the search generation"
        );
    });
    assert_eq!(
        std::fs::read(temp.path().join("vault").join(path)).unwrap(),
        source
    );
    visual.update(|window, _| window.remove_window());
    visual.run_until_parked();
}

#[gpui::test]
async fn edit2803_identical_hint_restores_retired_tasks_without_search_rewrite(
    cx: &mut TestAppContext,
) {
    exercise(cx, Consumer::Tasks).await;
}

#[gpui::test]
async fn edit2803_identical_hint_restores_retired_projects_without_search_rewrite(
    cx: &mut TestAppContext,
) {
    exercise(cx, Consumer::Projects).await;
}

#[gpui::test]
async fn edit2803_identical_hint_restores_retired_now_without_search_rewrite(
    cx: &mut TestAppContext,
) {
    exercise(cx, Consumer::Now).await;
}
