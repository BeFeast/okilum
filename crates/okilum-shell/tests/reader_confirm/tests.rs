use ::core::prelude::v1::test;
use gpui::{Modifiers, TestAppContext, VisualTestContext};
use gpui_component::WindowExt;
use okilum_shell::project_fixture::{self as harness, ProjectReader};
use okilum_shell_platform::reader_confirm::{confirm, Body};

fn body() -> Body {
    Body {
        intro: vec!["Home/Plan.md → Work/Plan.md".into()],
        items: vec!["Notes/Index.md".into(), "Notes/Ref.md".into()],
        outro: vec!["Files edited since this operation will not be overwritten.".into()],
    }
}

#[gpui::test]
fn escape_and_cancel_answer_false_and_confirm_answers_true(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.set_reduce_motion(true);
        harness::test_init(cx);
        harness::bind_keys(cx);
    });
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("Start.md"), "# Start\n").unwrap();
    let root = root.canonicalize().unwrap();
    let (_reader, visual) = ProjectReader::open(
        root.clone(),
        "Start.md",
        temp.path().join("index"),
        temp.path().join("state"),
        None,
        cx,
    );
    visual.run_until_parked();
    let ask = |visual: &mut VisualTestContext| {
        let answer = visual
            .update(|window, cx| confirm(window, cx, "Revert this link move?", body(), "Revert"));
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
        answer
    };

    // Enter must not confirm: no answer, and the dialog stays open.
    let answer = ask(visual);
    assert!(visual.update(|window, cx| window.has_active_dialog(cx)));
    assert!(visual.debug_bounds("confirm-action").is_some());
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert_ne!(answer.try_recv(), Ok(true), "Enter must not answer yes");
    assert!(
        visual.update(|window, cx| window.has_active_dialog(cx)),
        "Enter must leave the confirmation open"
    );

    // Escape cancels, closes the dialog and answers false.
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert!(!visual.update(|window, cx| window.has_active_dialog(cx)));
    assert_eq!(answer.try_recv(), Ok(false));

    // Cancel answers false.
    let answer = ask(visual);
    let cancel = visual
        .debug_bounds("cancel-confirm")
        .expect("cancel button");
    visual.simulate_click(cancel.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(!visual.update(|window, cx| window.has_active_dialog(cx)));
    assert_eq!(answer.try_recv(), Ok(false));

    // Positive control: the confirm button answers true.
    let answer = ask(visual);
    let confirm_button = visual
        .debug_bounds("confirm-action")
        .expect("confirm button");
    visual.simulate_click(confirm_button.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(!visual.update(|window, cx| window.has_active_dialog(cx)));
    assert_eq!(answer.try_recv(), Ok(true));
}
