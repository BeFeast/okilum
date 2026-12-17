use super::*;
use ::core::prelude::v1::test;
use gpui::{Modifiers, TestAppContext, VisualTestContext};
use gpui_component::Root;
use okilum_core::ideas::{Step, FOLDER};
use std::cell::RefCell;

const PROTOTYPE: &str = "---\ntype: idea\nstatus: active\nstatus_legacy: prototyping\n\
idea_id: 11111111-1111-4111-8111-111111111111\npromotion_ready: false\npromoted_to: null\n\
created: 2026-12-01\nupdated: 2026-12-10\n---\n\n# Прототип голосового ввода\n";
const PROMOTED: &str = "---\ntype: idea\nstatus: active\nstatus_legacy: promoted\n\
idea_id: 22222222-2222-4222-8222-222222222222\npromotion_ready: true\n\
promoted_to: \"[[state/dev/okilum/@index]]\"\ncreated: 2026-11-01\nupdated: 2026-11-20\n---\n\n\
# Markdown reader\n";

fn vault() -> tempfile::TempDir {
    let vault = tempfile::tempdir().unwrap();
    let folder = vault.path().join(FOLDER);
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("voice-prototype.md"), PROTOTYPE).unwrap();
    std::fs::write(folder.join("markdown-reader.md"), PROMOTED).unwrap();
    vault
}

type Opened = Rc<RefCell<Vec<Link>>>;

fn open_card<'a>(
    cx: &'a mut TestAppContext,
    root: &Path,
) -> (Entity<IdeasCard>, Opened, &'a mut VisualTestContext) {
    cx.update(crate::test_init);
    let opened: Opened = Rc::default();
    let record = opened.clone();
    let open: Opener = Rc::new(move |link, _, _| record.borrow_mut().push(link.clone()));
    let root = root.to_path_buf();
    let (view, visual) = cx.add_window_view(|window, cx| {
        let card = cx.new(|cx| IdeasCard::new(root, open, cx));
        Root::new(card, window, cx)
    });
    visual.run_until_parked();
    let card = view.read_with(visual, |root, _| {
        root.view().clone().downcast::<IdeasCard>().unwrap()
    });
    visual.update(|window, cx| window.draw(cx).clear(cx));
    (card, opened, visual)
}

fn stages(card: &Entity<IdeasCard>, visual: &mut VisualTestContext) -> Vec<(String, Stage)> {
    card.read_with(visual, |card, _| {
        card.ideas()
            .iter()
            .map(|idea| (idea.title.clone(), idea.stage))
            .collect()
    })
}

fn notes(root: &Path) -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir(root.join(FOLDER))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[gpui::test]
fn typed_url_is_saved_as_a_raw_idea_and_survives_a_restart(cx: &mut TestAppContext) {
    let vault = vault();
    let (card, _, visual) = open_card(cx, vault.path());
    assert_eq!(
        stages(&card, visual),
        [
            (
                "Прототип голосового ввода".to_owned(),
                Stage::InWork(Step::Prototyping)
            ),
            ("Markdown reader".to_owned(), Stage::Promoted),
        ]
    );
    assert_eq!(
        card.read_with(visual, |card, _| card.summary()),
        "0 новых · 1 в работе · 1 в проекте"
    );

    let input = card.read_with(visual, |card, _| card.input.clone().unwrap());
    input.update_in(visual, |input, window, cx| {
        input.focus_handle(cx).focus(window, cx)
    });
    visual.simulate_input("https://example.com/new-idea");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));

    let created: Vec<_> = notes(vault.path())
        .into_iter()
        .filter(|name| name.ends_with("-example-com-new-idea.md"))
        .collect();
    assert_eq!(created.len(), 1, "{:?}", notes(vault.path()));
    let source = std::fs::read_to_string(vault.path().join(FOLDER).join(&created[0])).unwrap();
    assert!(source.contains("status_legacy: captured\n"));
    assert!(source.ends_with("# example.com/new-idea\n\nhttps://example.com/new-idea\n"));
    assert_eq!(
        stages(&card, visual)[0],
        ("example.com/new-idea".to_owned(), Stage::Captured),
        "the new idea is listed first, as a raw idea"
    );
    card.read_with(visual, |card, cx| {
        assert_eq!(card.input.as_ref().unwrap().read(cx).value().as_str(), "");
        assert!(card
            .notice
            .as_ref()
            .is_some_and(|(ok, text)| *ok && text.contains(&created[0])));
        assert_eq!(card.summary(), "1 новых · 1 в работе · 1 в проекте");
    });

    // A restart reads the same three ideas from disk.
    let before = stages(&card, visual);
    let ids = card.read_with(visual, |card, _| {
        card.ideas()
            .iter()
            .map(|i| i.id.clone())
            .collect::<Vec<_>>()
    });
    let root = vault.path().to_path_buf();
    let again = visual.update(|_, cx| {
        let open: Opener = Rc::new(|_, _, _| {});
        cx.new(|cx| IdeasCard::new(root, open, cx))
    });
    visual.run_until_parked();
    assert_eq!(stages(&again, visual), before);
    again.read_with(visual, |card, _| {
        assert_eq!(
            card.ideas()
                .iter()
                .map(|i| i.id.clone())
                .collect::<Vec<_>>(),
            ids
        );
    });
}

/// #3990 on idunn: typing «Isolated …» right after clicking the field saved
/// «solated …». The field, the note and the listed card must keep the exact
/// text, starting with the shifted capital typed first after the click.
#[gpui::test]
fn first_shifted_key_after_click_focus_is_kept_through_save_and_restart(cx: &mut TestAppContext) {
    const TEXT: &str = "Isolated E2E verify 8589 https://example.org/pult-8589";
    let vault = vault();
    let (card, _, visual) = open_card(cx, vault.path());
    let field = visual
        .debug_bounds("ideas-input")
        .expect("the ideas field is rendered");
    visual.simulate_click(field.center(), Modifiers::none());
    visual.run_until_parked();
    // The first key is a real Shift chord, as a keyboard sends it.
    visual.simulate_keystrokes("shift-i");
    visual.simulate_input(&TEXT[1..]);
    visual.run_until_parked();
    card.read_with(visual, |card, cx| {
        assert_eq!(card.input.as_ref().unwrap().read(cx).value().as_str(), TEXT);
    });
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));

    let created: Vec<_> = notes(vault.path())
        .into_iter()
        .filter(|name| name.contains("-isolated-e2e-verify-8589"))
        .collect();
    assert_eq!(created.len(), 1, "{:?}", notes(vault.path()));
    let source = std::fs::read_to_string(vault.path().join(FOLDER).join(&created[0])).unwrap();
    assert!(
        source.ends_with(&format!("# {TEXT}\n\n{TEXT}\n")),
        "{source}"
    );
    assert_eq!(stages(&card, visual)[0], (TEXT.to_owned(), Stage::Captured));
    let root = vault.path().to_path_buf();
    let again = visual.update(|_, cx| {
        let open: Opener = Rc::new(|_, _, _| {});
        cx.new(|cx| IdeasCard::new(root, open, cx))
    });
    visual.run_until_parked();
    assert_eq!(
        stages(&again, visual)[0],
        (TEXT.to_owned(), Stage::Captured)
    );
}

#[gpui::test]
fn same_title_twice_creates_two_notes_and_blank_text_writes_nothing(cx: &mut TestAppContext) {
    let vault = vault();
    let (card, _, visual) = open_card(cx, vault.path());
    let before = notes(vault.path());
    card.update(visual, |card, cx| card.save("   ".into(), cx));
    visual.run_until_parked();
    assert_eq!(notes(vault.path()), before, "blank input writes nothing");
    for _ in 0..2 {
        card.update(visual, |card, cx| card.save("Одна и та же идея".into(), cx));
        visual.run_until_parked();
    }
    let created: Vec<_> = notes(vault.path())
        .into_iter()
        .filter(|name| name.contains("odna-i-ta-zhe-ideya"))
        .collect();
    assert_eq!(created.len(), 2, "{created:?}");
    assert!(created[0].ends_with("-odna-i-ta-zhe-ideya-2.md") || created[1].ends_with("-2.md"));
    let raw = stages(&card, visual)
        .into_iter()
        .filter(|(_, stage)| *stage == Stage::Captured)
        .count();
    assert_eq!(raw, 2);
}

#[gpui::test]
fn rows_open_the_idea_note_and_the_outcome_link(cx: &mut TestAppContext) {
    let vault = vault();
    let (_card, opened, visual) = open_card(cx, vault.path());
    let outcome = visual
        .debug_bounds("idea-outcome-1")
        .expect("the promoted idea shows its outcome link");
    visual.simulate_click(outcome.center(), Modifiers::none());
    visual.run_until_parked();
    let row = visual
        .debug_bounds("idea-row-0")
        .expect("the first idea row is rendered");
    visual.simulate_click(row.center(), Modifiers::none());
    visual.run_until_parked();
    assert_eq!(
        *opened.borrow(),
        [
            Link::Note("state/dev/okilum/@index.md".into()),
            Link::Note(format!("{FOLDER}/voice-prototype.md")),
        ],
        "outcome click must not also open its row"
    );
}

#[gpui::test]
fn a_vault_without_the_ideas_folder_hides_the_card(cx: &mut TestAppContext) {
    let vault = tempfile::tempdir().unwrap();
    let (card, _, visual) = open_card(cx, vault.path());
    assert!(!card.read_with(visual, |card, _| card.visible()));
    card.update(visual, |card, cx| card.save("idea".into(), cx));
    visual.run_until_parked();
    assert!(!vault.path().join("state").exists(), "no folder is created");
}
