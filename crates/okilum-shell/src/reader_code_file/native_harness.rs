//! Non-shipping native event-loop and clipboard acceptance, without test-support.
use super::*;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

pub(crate) fn entry() -> bool {
    if super::toolbar_native::entry() {
        return true;
    }
    let Some(directory) = std::env::var_os("OKILUM_DATA_VIEW_NATIVE_FIXTURE") else {
        return false;
    };
    assert!(!build_info::gpui_test_support(), "real platform required");
    let directory = PathBuf::from(directory);
    platform::text_platform::application().with_assets(Assets).run(move |cx| {
        reader_features::install_defaults(cx);
        gpui_component::init(cx);
        source_presentation::code_languages::install();
        bind_keys(cx);
        brand::load_fonts(cx).unwrap();
        brand::apply_theme(cx);
        cx.activate(true);
        cx.spawn(async move |cx| {
            // Keep all probe windows alive until every fixture finishes, so a
            // native last-window close cannot terminate the multi-file probe.
            let mut windows = Vec::new();
            for name in ["data.xml", "big.json", "big.xml", "big.txt"] {
                let started = Instant::now();
                // GPUI 0.3 opens windows asynchronously with a 'static builder.
                let built = Rc::new(RefCell::new(None));
                let (slot, dir) = (built.clone(), directory.clone());
                let handle = cx.update(|cx| cx.open_window(WindowOptions::default(), move |window, cx| {
                    let view = cx.new(|cx| CodePreview::new(dir.clone(), name.into(), dir.join(name), window, cx));
                    *slot.borrow_mut() = Some(view.clone());
                    cx.new(|cx| Root::new(cx.new(|_| Surface(view)), window, cx))
                })).await.unwrap();
                let preview = built.borrow_mut().take().unwrap();
                let mut previous = started;
                let mut maximum = Duration::ZERO;
                let mut ticks = 0;
                loop {
                    cx.background_executor().timer(Duration::from_millis(100)).await;
                    let now = Instant::now();
                    maximum = maximum.max(now.duration_since(previous));
                    previous = now;
                    ticks += 1;
                    assert!(maximum < Duration::from_secs(2), "{name} native event loop blocked {maximum:?}");
                    assert!(started.elapsed() < Duration::from_secs(90), "{name} never became ready");
                    let ready = cx.update(|cx| preview.read(cx).document.is_some()
                        && preview.read(cx).input().is_some_and(|input| !input.read(cx).highlighting_pending()));
                    if ready && ticks >= 6 { break; }
                }
                let initial_view = cx.update(|cx| preview.read(cx).view);
                handle.update(cx, |_, window, cx| {
                    preview.update(cx, |p, cx| {
                        if name == "big.json" || name == "big.xml" {
                            let initial = p.view;
                            p.fold_all(true, cx);
                            assert_eq!(p.view, initial, "Fold must not switch views");
                            p.set_view(View::Tree, window, cx);
                            p.fold_all(true, cx);
                            let visible = &p.structure.visible;
                            if name == "big.json" {
                                assert_eq!(visible.as_slice(), [1, 2], "JSON Fold all keeps the top-level keys");
                            } else {
                                // #2813: the XML root element stays open, so Fold all shows
                                // it and its folded child elements, nothing deeper.
                                let doc = p.document.as_ref().unwrap();
                                assert_eq!(visible.first(), Some(&1), "XML Fold all starts at the root element");
                                assert!(visible.len() > 100_000, "the root's children stay listed ({} rows)", visible.len());
                                let deeper = visible[1..].iter().filter(|&&i| doc.parent(i) != Some(1)).count();
                                assert_eq!(deeper, 0, "XML Fold all shows only the root's direct children");
                            }
                            p.fold_all(false, cx);
                        }
                        let doc = p.document.as_ref().unwrap();
                        let input = p.input().unwrap();
                        assert!(!input.read(cx).is_editable());
                        if name == "big.json" {
                            assert!(p.view == View::Tree, "minified native view uses the complete AST");
                            assert_eq!(p.structure.visible.len(), 2);
                            assert!(doc.text.len() > 32 * 1024 * 1024);
                            assert!(input.read(cx).text().len() <= 32 * 1024);
                            let matches = doc.find("NEEDLE");
                            assert_eq!(matches.len(), 1);
                            let range = doc.node_range(matches[0].start).unwrap();
                            cx.write_to_clipboard(ClipboardItem::new_string(doc.text[range].to_owned()));
                        } else if name == "big.xml" {
                            assert!(p.view == View::Tree);
                            assert!(doc.structure.len() > 100_000);
                            assert!(input.read(cx).text().len() <= 32 * 1024);
                            let matches = doc.find("NEEDLE");
                            assert_eq!(matches.len(), 1);
                            let range = doc.node_range(matches[0].start).unwrap();
                            cx.write_to_clipboard(ClipboardItem::new_string(doc.text[range].to_owned()));
                        } else if name == "data.xml" {
                            input.update(cx, |s, cx| {
                                s.set_all_folded(true, cx);
                                assert!(!s.folded_ranges().is_empty());
                                s.set_all_folded(false, cx);
                                s.set_selected_range(doc.text.find("שלום").unwrap()..doc.text.find("שלום").unwrap(), cx);
                            });
                            p.copy_node(window, cx);
                        } else {
                            assert!(doc.text.len() >= 32 * 1024 * 1024 - 256);
                            assert_eq!(input.read(cx).text().len(), doc.text.len());
                            cx.write_to_clipboard(ClipboardItem::new_string(doc.text[..8].to_owned()));
                        }
                    });
                }).unwrap();
                let final_view = cx.update(|cx| preview.read(cx).view);
                let receipt = serde_json::json!({"initial_view":initial_view,"final_view":final_view,"file":name,"ticks":ticks,"max_event_loop_gap_ms":maximum.as_millis(),"ready_ms":started.elapsed().as_millis(),"real_native_platform":true});
                std::fs::write(directory.join(format!("ready-{name}")), receipt.to_string()).unwrap();
                let start = Instant::now();
                while !directory.join(format!("ack-{name}")).exists() {
                    assert!(start.elapsed() < Duration::from_secs(30), "system clipboard not observed");
                    cx.background_executor().timer(Duration::from_millis(100)).await;
                }
                windows.push(handle);
            }
            std::fs::write(directory.join("complete"), b"native viewer observed").unwrap();
            cx.update(|cx| cx.quit());
        }).detach();
    });
    true
}
