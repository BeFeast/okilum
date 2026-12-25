use super::*;

// Non-Clone deliberately: production owns GPUI entities and FileEditor.
struct Surface {
    source: String,
    mode: &'static str,
    caret: usize,
    scroll: usize,
    history: Vec<String>,
}

struct Editor {
    draft: String,
    durable: bool,
    conflict: bool,
}
type Host = Panes<Surface, Editor>;

fn identity(path: &str) -> Identity {
    Identity::new(
        std::env::temp_dir().join("okilum-pane-fixture"),
        path.into(),
    )
    .unwrap()
}

fn document(path: &str) -> Document<Surface, Editor> {
    Document::new(
        identity(path),
        Surface {
            source: format!("saved {path}"),
            mode: "Read",
            caret: 0,
            scroll: 0,
            history: vec![path.into()],
        },
    )
}

fn host() -> (Host, PaneId, PaneId) {
    let mut panes = Host::new(document("a.md"));
    let a = panes.active();
    let b = panes.open_beside(document("b.md")).ok().unwrap();
    (panes, a, b)
}

fn edit(panes: &mut Host, id: PaneId) {
    panes
        .claim_editor(id, |_| {
            Ok::<_, ()>(Editor {
                draft: "unsaved exact bytes\r\n".into(),
                durable: false,
                conflict: false,
            })
        })
        .unwrap();
}

// Mock existing lifecycle, not a replacement save algorithm. Durability by
// itself must not permit a revision conflict to leave the active document.
fn navigation_guard(doc: &mut Document<Surface, Editor>) -> Result<(), &'static str> {
    match doc.editor() {
        Some(editor) if editor.conflict => Err("revision conflict"),
        Some(editor) if !editor.durable => Err("recovery failed"),
        _ => Ok(()),
    }
}

#[test]
fn beside_and_focus_retain_independent_surfaces_and_original_editor() {
    let (mut panes, a, b) = host();
    edit(&mut panes, a);
    let original = panes.document_mut(a).unwrap();
    original.surface.mode = "Live Preview";
    original.surface.caret = 41;
    original.surface.scroll = 170;
    original.surface.history.push("earlier.md".into());
    for id in [a, b, a, b] {
        assert!(panes.focus(id));
    }
    assert_eq!(panes.previous(), Some(a));
    let original = panes.document(a).unwrap();
    assert_eq!(original.surface.mode, "Live Preview");
    assert_eq!((original.surface.caret, original.surface.scroll), (41, 170));
    assert_eq!(original.surface.history, ["a.md", "earlier.md"]);
    assert_eq!(original.editor().unwrap().draft, "unsaved exact bytes\r\n");
    let other = panes.document(b).unwrap();
    assert_eq!(
        (
            other.surface.mode,
            other.surface.caret,
            other.surface.scroll
        ),
        ("Read", 0, 0)
    );
    assert_eq!(other.surface.source, "saved b.md");
    assert!(panes.open_beside(document("c.md")).is_err());
    assert_eq!(panes.ids().count(), 2);
}

#[test]
fn same_note_edit_focuses_owner_without_opening_or_copying_draft() {
    let mut panes = Host::new(document("a.md"));
    let a = panes.active();
    edit(&mut panes, a);
    let b = panes.open_beside(document("a.md")).ok().unwrap();
    assert_eq!(
        panes.claim_editor(b, |_| -> Result<Editor, ()> {
            panic!("must not open a competing FileEditor")
        }),
        Err(EditError::Owned(a))
    );
    assert_eq!(panes.active(), a);
    assert!(panes.document(b).unwrap().editor().is_none());
    assert_eq!(panes.document(b).unwrap().surface.source, "saved a.md");
    // A sibling-window lock refusal must not register a phantom owner.
    let (mut other, c, _) = host();
    assert_eq!(
        other.claim_editor(c, |_| Err::<Editor, _>("locked")),
        Err(EditError::Open("locked"))
    );
    assert!(other.document(c).unwrap().editor().is_none());
}

#[test]
fn stale_aba_load_is_dropped_and_current_inactive_pane_load_publishes_once() {
    let (mut panes, a, b) = host();
    let old = panes.begin_load(a, identity("c.md")).unwrap();
    panes.begin_load(a, identity("d.md")).unwrap();
    let current = panes.begin_load(a, identity("c.md")).unwrap();
    assert_eq!(
        panes.complete_load(old, navigation_guard, |_| panic!("stale publish")),
        Err(ExitError::Stale)
    );
    // Positive control: latest completion really applies, in the inactive pane.
    panes
        .complete_load(current, navigation_guard, |surface| {
            surface.source = "accepted c".into();
            surface.history.push("c.md".into());
        })
        .unwrap();
    assert_eq!(panes.active(), b);
    assert_eq!(panes.document(a).unwrap().identity().relative(), "c.md");
    assert_eq!(panes.document(a).unwrap().surface.history, ["a.md", "c.md"]);
    assert_eq!(panes.document(b).unwrap().identity().relative(), "b.md");
    assert_eq!(
        panes.complete_load(current, navigation_guard, |_| panic!("double publish")),
        Err(ExitError::Stale)
    );
}

#[test]
fn load_completion_rechecks_edits_made_during_preparation() {
    let (mut panes, a, _) = host();
    let ticket = panes.begin_load(a, identity("c.md")).unwrap();
    edit(&mut panes, a);
    panes.document_mut(a).unwrap().recovery.offer = true;
    assert_eq!(
        panes.complete_load(ticket, navigation_guard, |_| panic!("unsafe publish")),
        Err(ExitError::Guard("recovery failed"))
    );
    assert_eq!(panes.document(a).unwrap().identity().relative(), "a.md");
    assert!(panes.document(a).unwrap().recovery.offer);
    assert!(panes.document(a).unwrap().editor().is_some());
    assert!(!panes.is_current(ticket));
    panes.document_mut(a).unwrap().editor_mut().unwrap().durable = true;
    let retry = panes.begin_load(a, identity("c.md")).unwrap();
    panes
        .complete_load(retry, navigation_guard, |surface| {
            surface.source = "c".into()
        })
        .unwrap();
    assert!(panes.document(a).unwrap().editor().is_none());
    assert!(!panes.document(a).unwrap().recovery.offer);
}

#[test]
fn unsplit_failure_keeps_layout_draft_focus_and_pending_work_then_retry_closes() {
    let (mut panes, a, b) = host();
    edit(&mut panes, a);
    let ticket = panes.begin_load(a, identity("c.md")).unwrap();
    assert!(matches!(
        panes.unsplit(navigation_guard),
        Err(ExitError::Guard("recovery failed"))
    ));
    assert_eq!(panes.ids().collect::<Vec<_>>(), [a, b]);
    assert_eq!(panes.active(), b);
    assert!(panes.is_current(ticket));
    let editor = panes.document_mut(a).unwrap().editor_mut().unwrap();
    assert_eq!(editor.draft, "unsaved exact bytes\r\n");
    editor.durable = true;
    editor.conflict = true;
    assert!(matches!(
        panes.unsplit(navigation_guard),
        Err(ExitError::Guard("revision conflict"))
    ));
    panes
        .document_mut(a)
        .unwrap()
        .editor_mut()
        .unwrap()
        .conflict = false;
    drop(panes.unsplit(navigation_guard).ok().unwrap());
    assert_eq!(panes.ids().collect::<Vec<_>>(), [b]);
    assert_eq!(panes.active(), b);
    assert_eq!(
        panes.complete_load(ticket, navigation_guard, |_| panic!("closed pane publish")),
        Err(ExitError::Stale)
    );
    assert!(matches!(
        panes.close(b, navigation_guard),
        Err(ExitError::LastPane)
    ));
    // A new pane cannot reuse the closed pane's worker identity.
    let c = panes.open_beside(document("c.md")).ok().unwrap();
    assert_ne!(a, c);
}

#[test]
fn closing_active_pane_focuses_survivor_and_quit_attempts_both_drafts() {
    let (mut panes, a, b) = host();
    edit(&mut panes, a);
    edit(&mut panes, b);
    let mut visited = Vec::new();
    assert_eq!(
        panes.guard_all(|id, document| {
            visited.push(id);
            navigation_guard(document)
        }),
        Err(vec![(a, "recovery failed"), (b, "recovery failed")])
    );
    assert_eq!(visited, [a, b]);
    panes.document_mut(b).unwrap().editor_mut().unwrap().durable = true;
    drop(panes.close(b, navigation_guard).ok().unwrap());
    assert_eq!(panes.active(), a);
    assert!(panes.document(a).unwrap().editor().is_some());
}

#[test]
fn cancelled_load_and_closed_document_work_cannot_publish() {
    let (mut panes, a, b) = host();
    let work = panes.document_ticket(a).unwrap();
    panes.focus(b);
    assert!(panes.accepts_document_work(work));
    let load = panes.begin_load(a, identity("c.md")).unwrap();
    assert!(!panes.accepts_document_work(work));
    assert!(panes.cancel_load(load));
    assert!(!panes.cancel_load(load));
    assert_eq!(
        panes.complete_load(load, navigation_guard, |_| panic!("cancelled publish")),
        Err(ExitError::Stale)
    );
    let work = panes.document_ticket(a).unwrap();
    assert!(panes.accepts_document_work(work));
    drop(panes.close(a, navigation_guard).ok().unwrap());
    assert!(!panes.accepts_document_work(work));
}

#[test]
fn identity_is_vault_scoped_and_rejects_unresolved_paths() {
    let root = std::env::temp_dir().join("okilum-pane-fixture");
    for path in [
        "",
        "../a.md",
        "a/../b.md",
        "/a.md",
        "a//b.md",
        "./a.md",
        "a\\b.md",
        "a\0.md",
    ] {
        assert!(
            Identity::new(root.clone(), path.into()).is_none(),
            "{path:?}"
        );
    }
    let first = identity("notes/a.md");
    let second = Identity::new(root.join("other"), "notes/a.md".into()).unwrap();
    assert_ne!(first, second);
    assert_eq!(first.root(), root);
}
