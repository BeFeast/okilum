//! End-to-end regression checks use only the pre-existing Reader API, so the
//! same tests can be compiled against main as a negative control.
use ::core::prelude::v1::test;
use gpui::*;
use okilum_shell::reader_agent_language_fixture::{self as harness, AgentLanguageReader};
use std::path::PathBuf;

struct Fixture<'a> {
    reader: AgentLanguageReader,
    visual: &'a mut VisualTestContext,
    root: PathBuf,
    _directory: tempfile::TempDir,
}
const SOURCE: &str = "# Agent instructions\n\nBefore import.\n\n@imports/rules.md\n\nAfter import.\n\n```text\n@not-an-import.md\n```\n";
fn open<'a>(cx: &'a mut TestAppContext, note: &str) -> Fixture<'a> {
    open_with(cx, note, SOURCE)
}
fn open_with<'a>(cx: &'a mut TestAppContext, note: &str, source: &str) -> Fixture<'a> {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("vault");
    std::fs::create_dir_all(root.join("project/imports")).unwrap();
    for path in ["project/AGENTS.md", "@AgentContract.md"] {
        std::fs::write(root.join(path), source).unwrap();
    }
    std::fs::write(
        root.join("project/imports/rules.md"),
        "[Relative destination](target.md)\n\n**IMPORTED POSITIVE CONTROL**\n\n@nested.md\n",
    )
    .unwrap();
    std::fs::write(
        root.join("project/imports/target.md"),
        "# Correct relative target\n",
    )
    .unwrap();
    std::fs::write(
        root.join("project/imports/nested.md"),
        "# Nested import positive control\n",
    )
    .unwrap();
    // A wrong host-relative resolution has a real competing target.
    std::fs::write(root.join("project/target.md"), "# Wrong host target\n").unwrap();
    cx.update(harness::init);
    let (reader, visual) = AgentLanguageReader::open(
        cx,
        root.clone(),
        note,
        directory.path().join("state"),
        directory.path().join("index"),
    );
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        visual.debug_bounds("reader-column").is_some(),
        "positive control: actual Reader document painted"
    );
    Fixture {
        reader,
        visual,
        root,
        _directory: directory,
    }
}
impl Fixture<'_> {
    fn draw(&mut self) {
        self.visual.run_until_parked();
        self.visual.update(|window, cx| window.draw(cx).clear(cx));
    }
    fn click(&mut self, selector: &'static str) {
        let bounds = self
            .visual
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("missing {selector}"));
        self.visual
            .simulate_click(bounds.center(), Modifiers::default());
        self.draw();
    }
}
#[gpui::test]
fn issue2939_double_at_line_is_text_with_hint_not_an_import(cx: &mut TestAppContext) {
    let mut f = open_with(
        cx,
        "project/AGENTS.md",
        "# Agent instructions\n\n@@AgentContract.md\n\n@../@AgentContract.md\n",
    );
    f.draw();
    assert!(
        f.visual
            .debug_bounds("agent-line-../@AgentContract.md")
            .is_some(),
        "positive control: @../@name stays a live import link"
    );
    assert!(
        f.visual
            .debug_bounds("agent-line-@AgentContract.md")
            .is_none()
            && f.visual
                .debug_bounds("agent-disclosure-@AgentContract.md")
                .is_none(),
        "@@name is neither a link nor expandable"
    );
    assert!(
        f.visual
            .debug_bounds("agent-ignored-@AgentContract.md")
            .is_some(),
        "the ignored line carries its hint"
    );
    let targets = f.visual.update(|_, cx| f.reader.import_targets(cx));
    assert_eq!(targets, ["../@AgentContract.md"]);
    let ignored = f.visual.update(|_, cx| f.reader.ignored_imports(cx));
    assert_eq!(
        ignored,
        [(
            3,
            "Not an import: Claude Code ignores `@@AgentContract.md`. Write `@./@AgentContract.md`."
                .to_owned()
        )]
    );
}

#[gpui::test]
fn issue1588_line_click_and_inline_nested_expansion(cx: &mut TestAppContext) {
    let mut f = open(cx, "project/AGENTS.md");
    assert!(f
        .visual
        .debug_bounds("agent-line-not-an-import.md")
        .is_none());
    let label = f
        .visual
        .debug_bounds("agent-line-imports/rules.md")
        .unwrap();
    let disclosure = f
        .visual
        .debug_bounds("agent-disclosure-imports/rules.md")
        .unwrap();
    assert!(
        (label.center().y - disclosure.center().y).abs() <= px(4.),
        "the disclosure and @path are on the same document line"
    );
    f.click("agent-disclosure-imports/rules.md");
    let line = f
        .visual
        .debug_bounds("agent-line-imports/rules.md")
        .unwrap();
    let body = f
        .visual
        .debug_bounds("agent-expanded-imports/rules.md")
        .expect("expansion painted at the directive");
    assert!(body.origin.y >= line.bottom());
    let panel = f
        .visual
        .update(|_, cx| f.reader.has_agent_document_panel(cx));
    assert!(panel, "auxiliary panel remains available");
    f.click("agent-disclosure-nested.md");
    assert!(f.visual.debug_bounds("agent-expanded-nested.md").is_some());
    f.click("agent-line-nested.md");
    assert_eq!(
        f.visual.update(|_, cx| f.reader.current_rel(cx)),
        "project/imports/nested.md"
    );
    assert_eq!(
        std::fs::read_to_string(f.root.join("project/AGENTS.md")).unwrap(),
        "# Agent instructions\n\nBefore import.\n\n@imports/rules.md\n\nAfter import.\n\n```text\n@not-an-import.md\n```\n"
    );
}
#[gpui::test]
fn issue1588_expanded_markdown_link_uses_imported_origin(cx: &mut TestAppContext) {
    let mut f = open(cx, "project/AGENTS.md");
    for live in [false, true] {
        if live {
            f.visual
                .update(|window, cx| f.reader.open_note("project/AGENTS.md", window, cx));
            f.draw();
            f.visual
                .update(|window, cx| f.reader.open_live_preview(window, cx));
            f.draw();
        }
        f.click("agent-disclosure-imports/rules.md");
        let body = f
            .visual
            .debug_bounds("agent-expanded-imports/rules.md")
            .unwrap();
        // The imported document starts with one Markdown link. Click its first
        // line through TextView's real native link handler, not handle_link directly.
        f.visual.simulate_click(
            point(body.origin.x + px(60.), body.origin.y + px(10.)),
            Modifiers::default(),
        );
        f.draw();
        assert_eq!(
            f.visual.update(|_, cx| f.reader.current_rel(cx)),
            "project/imports/target.md"
        );
    }
}
#[gpui::test]
fn issue1588_entered_project_note_and_contract_keep_document_features(cx: &mut TestAppContext) {
    let mut f = open(cx, "@AgentContract.md");
    assert!(!okilum_core::quick_open::FileFilter::Default.admits("@AgentContract.md"));
    assert!(okilum_core::quick_open::FileFilter::AgentFiles.admits("@AgentContract.md"));
    f.visual.update(|_, cx| f.reader.enter_fixture_project(cx));
    f.draw();
    assert!(
        f.visual
            .update(|_, cx| f.reader.has_agent_document_panel(cx)),
        "entered-project note retains agent panel"
    );
    assert!(
        f.visual
            .debug_bounds("agent-line-imports/rules.md")
            .is_some(),
        "root contract receives document decorations without changing tree classification"
    );
}
#[gpui::test]
fn issue1588_source_command_click_and_live_preview_disclosure(cx: &mut TestAppContext) {
    let mut f = open(cx, "project/AGENTS.md");
    f.visual
        .update(|window, cx| f.reader.toggle_source(window, cx));
    f.draw();
    let input = f.visual.update(|_, cx| f.reader.source_input(cx).unwrap());
    let at = input.read_with(f.visual, |input, _| {
        let offset = input.value().find("@imports").unwrap();
        input
            .range_to_bounds(&(offset..offset + 1))
            .unwrap()
            .center()
    });
    f.visual.simulate_click(
        at,
        Modifiers {
            platform: true,
            control: true,
            ..Default::default()
        },
    );
    f.draw();
    assert_eq!(
        f.visual.update(|_, cx| f.reader.current_rel(cx)),
        "project/imports/rules.md"
    );
    f.visual.update(|window, cx| {
        f.reader
            .close_source_and_open_note("project/AGENTS.md", window, cx);
    });
    f.draw();
    f.visual
        .update(|window, cx| f.reader.open_live_preview(window, cx));
    f.draw();
    f.click("agent-disclosure-imports/rules.md");
    assert!(f
        .visual
        .debug_bounds("agent-expanded-imports/rules.md")
        .is_some());
    f.visual
        .update(|_, cx| harness::set_agents_feature_enabled(false, cx));
    f.draw();
    assert!(f
        .visual
        .debug_bounds("agent-disclosure-imports/rules.md")
        .is_none());
    f.visual
        .update(|_, cx| harness::set_agents_feature_enabled(true, cx));
    f.draw();
    f.click("agent-disclosure-imports/rules.md");
    assert!(
        f.visual
            .debug_bounds("agent-expanded-imports/rules.md")
            .is_some(),
        "enabling Agents updates the existing Live Preview without a source edit"
    );
}

#[gpui::test]
fn issue1588_imported_task_queries_have_no_editing_authority(cx: &mut TestAppContext) {
    let mut f = open(cx, "project/AGENTS.md");
    let imported = "```tasks\nnot done\n```\n";
    let path = f.root.join("project/imports/rules.md");
    std::fs::write(&path, imported).unwrap();
    f.draw();
    f.click("agent-disclosure-imports/rules.md");
    assert!(
        f.visual.debug_bounds("reader-code-language-0").is_some(),
        "positive control: imported task query is visible as a read-only code block"
    );
    assert!(f.visual.debug_bounds("tasks-empty").is_none());
    assert!(f.visual.debug_bounds("tasks-unavailable").is_none());
    assert_eq!(std::fs::read_to_string(path).unwrap(), imported);
}
