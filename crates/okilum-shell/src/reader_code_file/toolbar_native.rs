//! Opt-in real Reader timing gate for toolbar step 5. No test-support platform.
use super::*;
use okilum_shell_platform::running_clock::RunningClock;
pub(super) use okilum_shell_viewers::reader_code_file::toolbar_native::trace;
use std::time::{Duration, Instant};

/// A scene `Window::draw` built outside the native frame loop.
struct Drawn {
    frames: gpui::profiler::FrameTimingCollector,
    drawn: Instant,
    window: WindowId,
}

/// Call right after `Window::draw`, inside the same window update. The empty
/// next-frame callback wakes demand-driven frame sources (Wayland) as well.
fn drawn(window: &Window) -> Drawn {
    window.on_next_frame(|_, _| {});
    Drawn {
        frames: gpui::profiler::FrameTimingCollector::new(),
        drawn: Instant::now(),
        window: window.window_handle().window_id(),
    }
}

/// The submission of the drawn scene: a present of the same window that
/// started after the draw.
fn presented(
    events: Vec<gpui::profiler::FrameEvent>,
    window: WindowId,
    drawn: Instant,
) -> Option<Duration> {
    events.into_iter().find_map(|event| match event {
        gpui::profiler::FrameEvent::Present(frame)
            if frame.window_id == window && frame.present_start >= drawn =>
        {
            Some(frame.present_end.duration_since(frame.present_start))
        }
        _ => None,
    })
}

/// Wait until the native frame loop submits the drawn scene; returns the
/// platform submission time in ms. GPUI 0.3 keeps its synchronous present
/// crate-private (#4145), but a draw marks the window as needing a present and
/// the next frame callback submits it, so no sample starts with an
/// unsubmitted scene (native GPU atlas commands would accumulate otherwise).
async fn submit_frame(mut drawn: Drawn, cx: &AsyncApp) -> f64 {
    loop {
        if let Some(present) = presented(drawn.frames.collect_unseen(), drawn.window, drawn.drawn) {
            return present.as_secs_f64() * 1000.;
        }
        assert!(
            drawn.drawn.elapsed() < Duration::from_secs(5),
            "native budget must submit each newly drawn frame"
        );
        cx.background_executor()
            .timer(Duration::from_millis(1))
            .await;
    }
}

/// Budget for UI-thread Running time in every scroll frame.
const RUNNING_BUDGET_MS: f64 = 16.;
/// Wall-clock budget most frames must still meet.
const WALL_BUDGET_MS: f64 = 16.;
/// Frames per 48-frame pass that may exceed the wall budget while their
/// Running time stays inside it, and the wall ceiling for those frames.
#[cfg(target_os = "windows")]
const WALL_MISSES_ALLOWED: usize = 2;
#[cfg(target_os = "windows")]
const WALL_CEILING_MS: f64 = 50.;
#[cfg(not(target_os = "windows"))]
const WALL_MISSES_ALLOWED: usize = 1;
#[cfg(not(target_os = "windows"))]
const WALL_CEILING_MS: f64 = 50.;

pub(super) fn entry() -> bool {
    let Some(directory) = std::env::var_os("OKILUM_CODE_TOOLBAR_NATIVE_FIXTURE") else {
        return false;
    };
    assert!(!build_info::gpui_test_support());
    let smoke = std::env::var_os("OKILUM_CODE_TOOLBAR_NATIVE_SMOKE").is_some();
    assert_eq!(
        smoke,
        cfg!(debug_assertions),
        "native stack smoke requires debug; CPU budgets require production release"
    );
    let directory = PathBuf::from(directory);
    platform::text_platform::application().with_assets(Assets).run(move |cx| {
        reader_features::install_defaults(cx); gpui_component::init(cx);
        crate::bind_keys(cx); source_presentation::code_languages::install();
        brand::load_fonts(cx).unwrap(); brand::apply_theme(cx);
        reader_ui_state::install(&directory.join("state"), cx);
        gpui::profiler::set_trace_enabled(true);
        cx.activate(true);
        let startup_text_probe=platform::text_diagnostics::Probe::start();
        // GPUI 0.3 opens windows asynchronously with a 'static builder.
        let built = std::rc::Rc::new(std::cell::RefCell::new(None));
        let slot = built.clone();
        let window_directory = directory.clone();
        let opened = cx.open_window(WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds { origin: point(px(0.),px(0.)), size:size(px(1100.),px(800.)) })),
            ..Default::default()
        }, move |w,cx| {
            let directory=window_directory;
            let entity = cx.new(|cx|Reader::new(Opts {vault:Some(directory.join("vault")),note:Some("api.json".into()),index_dir:Some(directory.join("index")),session_directory:Some(directory.join("session")),..Default::default()},w,cx));
            *slot.borrow_mut()=Some(entity.clone()); cx.new(|cx|Root::new(entity,w,cx))
        });
        cx.spawn(async move |cx| {
            let window:AnyWindowHandle=opened.await.unwrap().into();
            let reader=built.borrow_mut().take().unwrap();
            let start=Instant::now();
            let code=loop {
                cx.background_executor().timer(Duration::from_millis(50)).await;
                assert!(start.elapsed()<Duration::from_secs(60),"Reader Tree never ready");
                let code=cx.update(|cx| reader.read(cx).pane.file_preview.as_ref().and_then(|p|p.code.clone()));
                if let Some(code)=code {
                    if cx.update(|cx|code.read(cx).document.is_some() && code.read(cx).view==View::Tree) {break code;}
                }
            };
            // Drain one real native draw after the worker installed its snapshot.
            let frame=window.update(cx,|_,w,cx|{w.refresh();w.draw(cx).clear(cx);drawn(w)}).unwrap();
            submit_frame(frame,cx).await;
            let initial_rasterizations=startup_text_probe.report()["work"]["glyph_bitmap"]["calls"].as_u64().unwrap();
            assert!(initial_rasterizations>0,"native glyph observer must see initial painting");
            drop(startup_text_probe);
            let (paths,bytes)=cx.update(|cx|{
                let doc=code.read(cx).document.as_ref().unwrap();
                let paths=(0..doc.structure.len()).find(|i|doc.key_text(*i)==Some("paths")).unwrap();
                assert_eq!(doc.container(paths),Some((document::ContainerKind::Object,414)));
                (paths,doc.text.len())
            });
            let (open_ms,frame)=window.update(cx,|_,w,cx|{
                let start=Instant::now();
                code.update(cx,|p,cx|{p.structure.toggle(paths,p.document.as_ref().unwrap());cx.notify();});
                w.draw(cx).clear(cx);
                (start.elapsed().as_secs_f64()*1000.,drawn(w))
            }).unwrap();
            submit_frame(frame,cx).await;
            diagnostic_println!("CODE2810_OPEN wall_ms={open_ms}");
            assert!(smoke || open_ms<=100.,"paths opening exceeded 100 ms: {open_ms}");
            let running=RunningClock::verified();
            let mut frames=Vec::new();
            for marked in [false,true] {
                let mut wall_misses=0;
                window.update(cx,|_,w,cx|{
                    let target=code.read(cx).find_target(code.clone(),cx);
                    target.set_query(if marked {"description"} else {""},w,cx);
                }).unwrap();
                loop {
                    cx.background_executor().timer(Duration::from_millis(20)).await;
                    if !cx.update(|cx|code.read(cx).searching) {break;}
                    assert!(start.elapsed()<Duration::from_secs(90));
                }
                cx.update(|cx|{
                    let p=code.read(cx);
                    if marked {assert_eq!(p.scrollbar_marks.len(),1000,"positive control: capped marks actually present");}
                    else {assert!(p.scrollbar_marks.is_empty());}
                });
                // Find may reveal another branch; restore the paths branch for
                // both passes. Every scroll sample shapes newly exposed rows.
                code.update(cx,|p,cx|{
                    if p.structure.folded(paths) {p.structure.toggle(paths,p.document.as_ref().unwrap());}
                    cx.notify();
                });
                // The Find query, its counter and any row it revealed are painted
                // here, not in the first scroll sample: a slow debug window may
                // not have drawn since the search ended (#4357).
                let warm_up=platform::text_diagnostics::Probe::start();
                let frame=window.update(cx,|_,w,cx|{w.refresh();w.draw(cx).clear(cx);drawn(w)}).unwrap();
                submit_frame(frame,cx).await;
                diagnostic_println!("CODE2810_WARM_UP marks={marked} glyph_bitmaps={}",warm_up.report()["work"]["glyph_bitmap"]["calls"]);
                drop(warm_up);
                let mut scroll_rasterizations=0;
                for sample in 0..48 {
                    cx.background_executor().timer(Duration::from_millis(20)).await;
                    let ms=window.update(cx,|_,w,cx|{
                        let rows_before=structure::native_row_builds();
                        let offset_before=code.read(cx).structure.scroll.0.borrow().base_handle.offset().y;
                        let cpu_before=running.now_ms();
                        let text_probe=platform::text_diagnostics::Probe::start();
                        let frame=Instant::now();
                        code.update(cx,|p,cx|{
                            let at=p.structure.visible.binary_search(&paths).unwrap();
                            p.structure.scroll.scroll_to_item_strict(at+1+(sample*7)%390,ScrollStrategy::Top);
                            cx.notify();
                        });
                        let update_ms=frame.elapsed().as_secs_f64()*1000.;
                        trace::reset();
                        let draw_start=Instant::now();
                        let arena=w.draw(cx);
                        let draw_ms=draw_start.elapsed().as_secs_f64()*1000.;
                        let clear_start=Instant::now();
                        arena.clear(cx);
                        let clear_ms=clear_start.elapsed().as_secs_f64()*1000.;
                        let ms=frame.elapsed().as_secs_f64()*1000.;
                        // Window::draw only builds the scene. Without submission,
                        // native GPU atlas commands can accumulate across samples;
                        // the production event loop always presents after drawing.
                        // Keep the full update/draw/clear CPU budget unchanged.
                        let rows=structure::native_row_builds()-rows_before;
                        let offset=code.read(cx).structure.scroll.0.borrow().base_handle.offset().y;
                        assert!(rows>0,"scroll sample must build real visible Tree rows");
                        assert_ne!(offset,offset_before,"scroll sample must move the native viewport");
                        let cpu_ms=running.now_ms()-cpu_before;
                        let text_work=text_probe.report();
                        let subtree_work=trace::report();
                        (ms,rows,offset.as_f32(),update_ms,cpu_ms,draw_ms,clear_ms,text_work,subtree_work,drawn(w))
                    }).unwrap();
                    let present_ms=submit_frame(ms.9,cx).await;
                    scroll_rasterizations+=ms.7["work"]["glyph_bitmap"]["calls"].as_u64().unwrap();
                    frames.push(serde_json::json!({"marks":marked,"sample":sample,"cpu_draw_ms":ms.0,"rows_built":ms.1,"scroll_y":ms.2,"update_ms":ms.3,"running_ms":ms.4,"draw_ms":ms.5,"clear_ms":ms.6,"text_work":ms.7,"subtree_work":ms.8,"present_ms":present_ms}));
                    diagnostic_println!("CODE2810_FRAME marks={marked} sample={sample} wall_ms={} update_ms={} running_ms={} draw_ms={} clear_ms={} text_work={} subtree_work={} present_ms={}",ms.0,ms.3,ms.4,ms.5,ms.6,ms.7,ms.8,present_ms);
                    let (wall,running_ms)=(ms.0,ms.4);
                    // A meter that runs ahead of the wall clock is miscalibrated.
                    assert!(running_ms<=wall*1.05+1.,"Running {running_ms} ms exceeds wall {wall} ms (marks={marked}, sample={sample})");
                    if smoke {continue;}
                    assert!(running_ms<=RUNNING_BUDGET_MS,"Tree scroll frame ran {running_ms} ms on the UI thread (marks={marked}, sample={sample}, wall {wall} ms)");
                    assert!(wall<=WALL_CEILING_MS,"Tree scroll frame took {wall} ms wall (marks={marked}, sample={sample}, running {running_ms} ms)");
                    if wall>WALL_BUDGET_MS {wall_misses+=1;}
                }
                assert!(wall_misses<=WALL_MISSES_ALLOWED,"{wall_misses} of 48 Tree scroll frames exceeded {WALL_BUDGET_MS} ms wall (marks={marked}); allowed {WALL_MISSES_ALLOWED}");
                assert!(scroll_rasterizations<=1,"Tree scroll rasterized new glyph variants after warm-up (marks={marked}): {scroll_rasterizations}");
            }
            let receipt=serde_json::json!({"real_native_platform":true,"mounted":"Reader","bytes":bytes,"paths_keys":414,"initial_rasterizations":initial_rasterizations,"open_ms":open_ms,"frames":frames,"source_sha":env!("OKILUM_SOURCE_COMMIT"),"running_budget_ms":RUNNING_BUDGET_MS,"wall_budget_ms":WALL_BUDGET_MS,"wall_misses_allowed":WALL_MISSES_ALLOWED,"wall_ceiling_ms":WALL_CEILING_MS,"measurement":if smoke {"debug-smoke"} else {"production-release"}});
            std::fs::write(directory.join("toolbar-receipt.json"),receipt.to_string()).unwrap();
            diagnostic_println!("CODE2810_NATIVE_READER_PASS {receipt}");
            cx.update(|cx|cx.quit());
        }).detach();
    });
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;
    use gpui::profiler::{FrameEvent, PresentTiming};

    fn present(window: u64, start: Instant, ms: u64) -> FrameEvent {
        FrameEvent::Present(PresentTiming {
            window_id: WindowId::from(window),
            present_start: start,
            present_end: start + Duration::from_millis(ms),
            animation_interval: None,
        })
    }

    #[test]
    fn code2810_native_budget_submits_each_draw_before_next_sample() {
        let before = Instant::now();
        let drawn = before + Duration::from_millis(10);
        let window = WindowId::from(1);
        // Positive control: the drawn window's later present is the submission.
        assert_eq!(
            presented(vec![present(1, drawn, 3)], window, drawn),
            Some(Duration::from_millis(3))
        );
        // An earlier present or another window's present never counts.
        assert_eq!(
            presented(
                vec![present(1, before, 2), present(2, drawn, 4)],
                window,
                drawn
            ),
            None
        );
        assert_eq!(
            presented(
                vec![
                    present(2, drawn, 4),
                    present(1, drawn + Duration::from_millis(16), 5)
                ],
                window,
                drawn
            ),
            Some(Duration::from_millis(5))
        );
    }
}
