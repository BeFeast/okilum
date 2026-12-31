//! Durable native window geometry, separate from vaults and rebuildable caches.
use gpui::{
    point, px, size, App, Bounds, Entity, Global, Pixels, Size, Window, WindowBounds, WindowOptions,
};
use gpui_component::Root;

#[cfg(any(target_os = "macos", test))]
mod macos;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Frame {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    display: Option<String>,
    fullscreen: bool,
    maximized: bool,
}
impl Frame {
    fn valid(&self) -> bool {
        [self.x, self.y, self.width, self.height]
            .iter()
            .all(|x| x.is_finite())
            && self.width > 0.
            && self.height > 0.
    }
    #[cfg(not(target_os = "macos"))]
    fn fitted(&self, visible: Bounds<Pixels>) -> Bounds<Pixels> {
        let width = self.width.max(600.).min(f32::from(visible.size.width));
        let height = self.height.max(400.).min(f32::from(visible.size.height));
        Bounds::new(
            point(
                px(self.x.clamp(
                    f32::from(visible.left()),
                    f32::from(visible.right()) - width,
                )),
                px(self.y.clamp(
                    f32::from(visible.top()),
                    f32::from(visible.bottom()) - height,
                )),
            ),
            size(px(width), px(height)),
        )
    }
}
#[derive(Default, Serialize, Deserialize)]
struct Saved {
    frames: BTreeMap<String, Frame>,
}
struct State {
    path: PathBuf,
    saved: Saved,
    /// The file exists but was not read (#4245): this session leaves it alone.
    unread: bool,
    next: BTreeMap<String, usize>,
    pending: Option<gpui::Task<()>>,
    dirty: bool,
    windows: Vec<(String, gpui::AnyWindowHandle)>,
    #[cfg(target_os = "macos")]
    restoring: BTreeMap<String, Frame>,
}
impl Global for State {}

pub struct Prepared {
    path: PathBuf,
    saved: Saved,
    unread: bool,
}

impl Prepared {
    pub fn load(directory: PathBuf) -> Self {
        let path = directory.join("window-frames.json");
        let read = std::fs::read(&path);
        let unread = read
            .as_ref()
            .is_err_and(|error| error.kind() != std::io::ErrorKind::NotFound);
        let saved = read
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self {
            path,
            saved,
            unread,
        }
    }
}

pub fn install_prepared(prepared: Prepared, cx: &mut App) {
    cx.set_global(State {
        path: prepared.path,
        saved: prepared.saved,
        unread: prepared.unread,
        next: BTreeMap::new(),
        pending: None,
        dirty: false,
        windows: Vec::new(),
        #[cfg(target_os = "macos")]
        restoring: BTreeMap::new(),
    });
    let mut saving = Some(crate::quit_watchdog::saving());
    cx.on_app_quit(move |cx| {
        let _saving = saving.take();
        let windows = cx.global::<State>().windows.clone();
        for (key, handle) in windows {
            let _ = handle.update(cx, |_, window, cx| record(&key, window, cx));
        }
        flush(cx);
        async {}
    })
    .detach();
}

pub fn install(directory: PathBuf, cx: &mut App) {
    install_prepared(Prepared::load(directory), cx);
}

/// Duplicate windows of one root use separate creation-order slots.
pub fn prepare(options: WindowOptions, key: &str, cx: &mut App) -> (WindowOptions, Option<String>) {
    prepare_slot(options, key, None, cx)
}

/// `prepare` with the slot a restored window had when its frame was saved
/// (session restore opens the front window first). Later windows of `key`
/// start after every slot handed out, so slots never collide.
pub fn prepare_slot(
    mut options: WindowOptions,
    key: &str,
    slot: Option<usize>,
    cx: &mut App,
) -> (WindowOptions, Option<String>) {
    let Some(state) = cx.try_global::<State>() else {
        return (options, None);
    };
    // Shown by `track`/`track_with_restore` once the frame is final and drawn.
    #[cfg(target_os = "macos")]
    {
        options.show = false;
    }
    let next = *state.next.get(key).unwrap_or(&0);
    // A requested slot an open window already holds (a window opened while
    // restore ran, or an update restart's own opens) is not taken twice:
    // two windows on one key would save over each other's frame.
    let open = cx.windows();
    let taken = |slot: usize| {
        let wanted = format!("{key}#{slot}");
        state
            .windows
            .iter()
            .any(|(held, handle)| *held == wanted && open.contains(handle))
    };
    let slot = slot.filter(|slot| !taken(*slot)).unwrap_or(next);
    let key_with_slot = format!("{key}#{slot}");
    let saved = crate::reader_ui_state::window_frame(&key_with_slot, cx)
        .or_else(|| state.saved.frames.get(&key_with_slot).cloned())
        .or_else(|| crate::reader_ui_state::inherited_window_frame(&key_with_slot, cx))
        .filter(Frame::valid);
    cx.global_mut::<State>()
        .next
        .insert(key.into(), next.max(slot + 1));
    if let Some(frame) = saved {
        let displays = cx.displays();
        let original = displays.iter().find(|d| {
            frame
                .display
                .as_ref()
                .is_some_and(|saved| d.uuid().ok().is_some_and(|u| u.to_string() == *saved))
        });
        // GPUI macOS uses screen-relative coordinates for BOTH window bounds
        // and visible_bounds (including the dock/menu inset). Keep that native
        // coordinate space paired with its display UUID; do not add an origin.
        // A missing display or an off-screen frame returns to the primary display.
        #[cfg(not(target_os = "macos"))]
        let target = original
            .filter(|d| {
                let b = d.visible_bounds();
                frame.x >= f32::from(b.left())
                    && frame.y >= f32::from(b.top())
                    && frame.x + frame.width <= f32::from(b.right())
                    && frame.y + frame.height <= f32::from(b.bottom())
            })
            .cloned()
            .or_else(|| cx.primary_display());
        // Keep the saved Mac display even when its work area has changed.
        #[cfg(target_os = "macos")]
        let target = original.cloned().or_else(|| cx.primary_display());
        if let Some(display) = target {
            #[cfg(not(target_os = "macos"))]
            let bounds = frame.fitted(display.visible_bounds());
            // A zoomed window starts at its zoomed size: the first frame is
            // drawn before track() zooms the hidden window, and a smaller
            // first frame left a black band until the next resize.
            #[cfg(target_os = "macos")]
            let bounds = macos::initial_bounds(&frame, display.visible_bounds());
            options.display_id = Some(display.id());
            // X11 ignores state messages sent before the window is mapped.
            // Apply Linux fullscreen/maximize after the first frame in track().
            #[cfg(target_os = "linux")]
            {
                options.window_bounds = Some(WindowBounds::Windowed(bounds));
            }
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            {
                options.window_bounds = Some(if frame.fullscreen {
                    WindowBounds::Fullscreen(bounds)
                } else if frame.maximized {
                    WindowBounds::Maximized(bounds)
                } else {
                    WindowBounds::Windowed(bounds)
                });
            }
            // Apply the exact outer frame and native mode in track(), after
            // AppKit has created the window. GPUI initializes a content rect.
            #[cfg(target_os = "macos")]
            {
                options.window_bounds = Some(WindowBounds::Windowed(bounds));
            }
        }
    }
    (options, Some(key_with_slot))
}

/// A new window with no saved frame (#1007): the preferred size, shrunk to the
/// primary display's visible area and centred in it. `Bounds::centered` uses
/// the full display, so a 1500-px window on a 1280-px screen started at -110.
pub fn default_bounds(preferred: Size<Pixels>, cx: &App) -> Bounds<Pixels> {
    match cx.primary_display() {
        Some(display) => {
            #[cfg(target_os = "linux")]
            let preferred =
                linux_fit_in_work_area(preferred, display.bounds(), display.visible_bounds());
            centered_in(display.visible_bounds(), preferred)
        }
        None => {
            #[cfg(target_os = "linux")]
            let preferred = size(
                preferred.width.min(px(1200.)),
                preferred.height.min(px(680.)),
            );
            Bounds::centered(None, preferred, cx)
        }
    }
}

/// Wayland outputs report full monitor geometry without panel/dock insets, so a
/// window sized to full monitor bounds triggers an immediate post-open
/// `xdg_toplevel::configure` clamp/resize that collides with the first keystroke
/// (#3564). Reserve conservative desktop-chrome margins when `visible_bounds`
/// matches full `bounds` on Linux.
#[cfg(target_os = "linux")]
fn linux_fit_in_work_area(
    preferred: Size<Pixels>,
    full: Bounds<Pixels>,
    visible: Bounds<Pixels>,
) -> Size<Pixels> {
    if visible != full {
        return preferred;
    }
    let max_width = (visible.size.width - px(120.)).max(px(600.));
    let max_height = (visible.size.height - px(96.)).max(px(400.));
    size(
        preferred.width.min(max_width),
        preferred.height.min(max_height),
    )
}

fn centered_in(visible: Bounds<Pixels>, preferred: Size<Pixels>) -> Bounds<Pixels> {
    let width = preferred.width.min(visible.size.width);
    let height = preferred.height.min(visible.size.height);
    Bounds::new(
        point(
            visible.left() + (visible.size.width - width) / 2.,
            visible.top() + (visible.size.height - height) / 2.,
        ),
        size(width, height),
    )
}

/// Explicit duplicates use the source display and size, never a restored slot's
/// fullscreen/maximized state. Wrap at the work-area edge to keep them visible.
pub fn duplicate_options(mut options: WindowOptions, source: &Window, cx: &App) -> WindowOptions {
    if let Some(display) = source.display(cx) {
        options.display_id = Some(display.id());
        options.window_bounds = Some(WindowBounds::Windowed(cascade_bounds(
            source.window_bounds().get_bounds(),
            display.visible_bounds(),
        )));
    }
    options
}

fn cascade_bounds(source: Bounds<Pixels>, visible: Bounds<Pixels>) -> Bounds<Pixels> {
    let width = source.size.width.min(visible.size.width);
    let height = source.size.height.min(visible.size.height);
    let next = |position: Pixels, length: Pixels, start: Pixels, end: Pixels| {
        let shifted = position + px(28.);
        if shifted + length > end {
            start
        } else {
            shifted.max(start)
        }
    };
    Bounds::new(
        point(
            next(source.left(), width, visible.left(), visible.right()),
            next(source.top(), height, visible.top(), visible.bottom()),
        ),
        size(width, height),
    )
}

fn record(key: &str, window: &Window, cx: &mut App) {
    #[cfg(not(target_os = "macos"))]
    let saved = {
        let bounds = window.window_bounds();
        let frame = bounds.get_bounds();
        Frame {
            x: frame.origin.x.into(),
            y: frame.origin.y.into(),
            width: frame.size.width.into(),
            height: frame.size.height.into(),
            display: window
                .display(cx)
                .and_then(|d| d.uuid().ok())
                .map(|u| u.to_string()),
            fullscreen: window.is_fullscreen(),
            maximized: window.is_maximized(),
        }
    };
    #[cfg(target_os = "macos")]
    let saved = {
        let previous = crate::reader_ui_state::window_frame(key, cx)
            .or_else(|| cx.global::<State>().saved.frames.get(key).cloned())
            .or_else(|| crate::reader_ui_state::inherited_window_frame(key, cx));
        let current = macos::snapshot(window, cx).unwrap_or_else(|| {
            // Test/headless platform windows have no AppKit handle.
            let bounds = window.window_bounds().get_bounds();
            Frame {
                x: bounds.left().into(),
                y: bounds.top().into(),
                width: bounds.size.width.into(),
                height: bounds.size.height.into(),
                display: window
                    .display(cx)
                    .and_then(|d| d.uuid().ok())
                    .map(|u| u.to_string()),
                fullscreen: window.is_fullscreen(),
                maximized: window.is_maximized(),
            }
        });
        // Fullscreen enters a Space asynchronously. Do not replace its saved
        // intent with the temporary normal frame during the transition.
        if let Some(target) = cx.global::<State>().restoring.get(key) {
            if !macos::restore_ready(target, &current) {
                return;
            }
            cx.global_mut::<State>().restoring.remove(key);
        }
        macos::capture(current, previous.as_ref())
    };
    if !saved.valid() {
        return;
    }
    if crate::reader_ui_state::record_frame(key, saved.clone(), window.is_window_active(), cx) {
        return;
    }
    let state = cx.global_mut::<State>();
    state.saved.frames.insert(key.into(), saved);
    state.dirty = true;
    // Dropping the previous task cancels its timer. Only the latest frame is
    // written after the user pauses, while quit always flushes immediately.
    state.pending.take();
    let task = cx.spawn(async move |cx| {
        cx.background_executor()
            .timer(std::time::Duration::from_millis(250))
            .await;
        cx.update(flush);
    });
    cx.global_mut::<State>().pending = Some(task);
}

fn flush(cx: &mut App) {
    if crate::reader_ui_state::installed(cx) {
        crate::reader_ui_state::flush(cx);
        return;
    }
    let Some(state) = cx.try_global::<State>() else {
        return;
    };
    if !state.dirty || state.unread {
        return;
    }
    let state = cx.global_mut::<State>();
    let result = (|| -> anyhow::Result<()> {
        let parent = state
            .path
            .parent()
            .ok_or_else(|| anyhow::anyhow!("No state directory"))?;
        std::fs::create_dir_all(parent)?;
        let temp = parent.join(format!(".window-frames-{}.json", uuid::Uuid::new_v4()));
        let bytes = serde_json::to_vec(&state.saved)?;
        crate::storage_failure::replace_file("frames", &temp, &state.path, &bytes)?;
        state.dirty = false;
        Ok(())
    })();
    if let Err(error) = result {
        diagnostic_error!("Cannot save window geometry: {error:#}");
    }
}

/// Snapshot native flags at close as well as bounds/activation changes. A WM
/// can change fullscreen without resizing an already maximized window.
pub fn record_window(window: &Window, cx: &mut App) {
    let key = cx.try_global::<State>().and_then(|state| {
        state
            .windows
            .iter()
            .find(|(_, handle)| *handle == window.window_handle())
            .map(|(key, _)| key.clone())
    });
    if let Some(key) = key {
        record(&key, window, cx);
    }
}

/// Show a window `prepare` created hidden, right after `open_window` returned:
/// its first frame is drawn and its saved frame applied. Synchronous, so a
/// window the caller opens next stays in front and keeps the keyboard.
pub fn reveal(handle: gpui::AnyWindowHandle, cx: &mut App) {
    // Also when already visible (a full-screen frame is ordered in before it
    // is restored): the window the user opened takes the keyboard.
    #[cfg(target_os = "macos")]
    let _ = handle.update(cx, |_, window, _| macos::order_front(window));
    #[cfg(not(target_os = "macos"))]
    let _ = (handle, cx);
}

/// `reveal` for a window that opens behind `front` (a restored window after
/// the one that was in front): shown without taking key status or the front.
/// Platforms without a z-order request give the keyboard back to `front`.
pub fn reveal_behind(handle: gpui::AnyWindowHandle, front: gpui::AnyWindowHandle, cx: &mut App) {
    #[cfg(target_os = "macos")]
    {
        let number = front
            .update(cx, |_, window, _| macos::window_number(window))
            .ok()
            .flatten();
        let _ = handle.update(cx, |_, window, _| {
            if !macos::is_visible(window) {
                macos::order_behind(window, number);
            }
        });
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = handle;
        let _ = front.update(cx, |_, window, _| window.activate_window());
    }
}

pub fn track(root: &Entity<Root>, key: Option<String>, window: &mut Window, cx: &mut App) {
    track_with_restore(root, key, true, window, cx);
}

pub fn track_with_restore(
    root: &Entity<Root>,
    key: Option<String>,
    restore: bool,
    window: &mut Window,
    cx: &mut App,
) {
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let _ = restore;

    let Some(key) = key else {
        return;
    };
    let open_windows = cx.windows();
    let tracked = &mut cx.global_mut::<State>().windows;
    tracked.retain(|(_, handle)| open_windows.contains(handle));
    tracked.push((key.clone(), window.window_handle()));
    #[cfg(target_os = "linux")]
    if let Some(frame) = crate::reader_ui_state::window_frame(&key, cx)
        .or_else(|| cx.global::<State>().saved.frames.get(&key).cloned())
        .or_else(|| crate::reader_ui_state::inherited_window_frame(&key, cx))
        .filter(|frame| restore && frame.valid())
    {
        window.on_next_frame(move |window, _| {
            if frame.fullscreen {
                if !window.is_fullscreen() {
                    window.toggle_fullscreen();
                }
            } else if frame.maximized && !window.is_maximized() {
                window.zoom_window();
            }
        });
    }
    #[cfg(target_os = "macos")]
    {
        // `prepare` created this window hidden. Frame and zoom are applied
        // before it is ordered in: a visible window showed GPUI's black
        // background, then animated `zoom:` on the main thread (~350 ms per
        // restored window on an M4).
        let hidden = !macos::is_visible(window);
        if hidden {
            use gpui_component::ActiveTheme as _;
            macos::prime(window, cx.theme().background.into());
        }
        let frame = crate::reader_ui_state::window_frame(&key, cx)
            .or_else(|| cx.global::<State>().saved.frames.get(&key).cloned())
            .or_else(|| crate::reader_ui_state::inherited_window_frame(&key, cx))
            .filter(|frame| restore && frame.valid());
        // AppKit enters full screen only from a visible window.
        let fullscreen = frame.as_ref().is_some_and(|frame| frame.fullscreen);
        if hidden && fullscreen {
            // Visible, but not key or in front of a window that has the
            // keyboard: a window restored behind the front one stays behind.
            // `reveal` makes a window the user opened key afterwards.
            macos::order_front_regardless(window);
        }
        if let Some(frame) = frame {
            if frame.fullscreen || frame.maximized {
                cx.global_mut::<State>()
                    .restoring
                    .insert(key.clone(), frame.clone());
            }
            macos::restore(&frame, window, cx);
        }
        if hidden && !fullscreen {
            // Callers order the window in with `reveal` as soon as
            // `open_window` returns (after its first draw), before they open
            // anything else. This deferred step only catches a caller that
            // did not; it orders the window in without taking key status
            // from a window opened after it.
            window.defer(cx, |window, _| {
                if !macos::is_visible(window) {
                    macos::order_front_regardless(window);
                }
            });
        }
    }
    record(&key, window, cx);
    root.update(cx, |_, cx| {
        let active_key = key.clone();
        cx.observe_window_activation(window, move |_, window, cx| {
            if window.is_window_active() {
                record(&active_key, window, cx);
            }
        })
        .detach();
        cx.observe_window_bounds(window, move |_, window, cx| record(&key, window, cx))
            .detach();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_window_fits_and_centres_in_the_visible_area() {
        let preferred = size(px(1500.), px(1000.));
        // #1007: Hedva's 1280x1024 display below a 25-px menu bar.
        let narrow = Bounds::new(point(px(0.), px(25.)), size(px(1280.), px(999.)));
        let bounds = centered_in(narrow, preferred);
        assert_eq!(bounds.origin.x, px(0.), "no longer x = -110");
        assert_eq!(bounds.size, size(px(1280.), px(999.)));
        assert!(bounds.top() >= narrow.top() && bounds.bottom() <= narrow.bottom());
        // A wide visible area with a negative origin keeps the preferred size, centred.
        let wide = Bounds::new(point(px(-2560.), px(0.)), size(px(2560.), px(1415.)));
        let bounds = centered_in(wide, preferred);
        assert_eq!(bounds.size, preferred);
        assert_eq!(bounds.origin, point(px(-2030.), px(207.5)));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_default_bounds_leaves_wayland_work_area_margin() {
        let preferred = size(px(1500.), px(1000.));
        // Wayland 1366x768 laptop output (visible == full): reserves dock/panel margin.
        let laptop = Bounds::new(point(px(0.), px(0.)), size(px(1366.), px(768.)));
        assert_eq!(
            linux_fit_in_work_area(preferred, laptop, laptop),
            size(px(1246.), px(672.))
        );
        // Wide 2560x1440 monitor keeps full preferred size.
        let wide = Bounds::new(point(px(0.), px(0.)), size(px(2560.), px(1440.)));
        assert_eq!(linux_fit_in_work_area(preferred, wide, wide), preferred);
        // X11 display where visible_bounds already excludes panels is left untouched.
        let work_area = Bounds::new(point(px(67.), px(32.)), size(px(1299.), px(736.)));
        assert_eq!(
            linux_fit_in_work_area(preferred, laptop, work_area),
            preferred
        );
    }

    #[test]
    fn duplicate_cascades_on_its_display_and_wraps_at_work_area_edges() {
        let visible = Bounds::new(point(px(1920.), px(24.)), size(px(1600.), px(1000.)));
        let source = Bounds::new(point(px(2000.), px(80.)), size(px(800.), px(600.)));
        let duplicate = cascade_bounds(source, visible);
        assert_eq!(duplicate.size, source.size);
        assert_eq!(duplicate.origin, point(px(2028.), px(108.)));
        let edge = Bounds::new(point(px(2720.), px(424.)), source.size);
        let wrapped = cascade_bounds(edge, visible);
        assert_eq!(wrapped.size, source.size);
        assert_eq!(wrapped.origin, visible.origin);
        assert_eq!(cascade_bounds(visible, visible), visible);
    }

    /// #4245: frames that could not be read at the start are not replaced.
    #[gpui::test]
    fn unread_frames_are_not_overwritten(cx: &mut gpui::TestAppContext) {
        for unread in [true, false] {
            let fixture = tempfile::tempdir().unwrap();
            let file = fixture.path().join("window-frames.json");
            if unread {
                std::fs::create_dir(&file).unwrap();
            }
            cx.update(|cx| install(fixture.path().to_owned(), cx));
            if unread {
                std::fs::remove_dir(&file).unwrap();
            }
            std::fs::write(&file, r#"{"frames":{}}"#).unwrap();
            cx.update(|cx| {
                let frame = serde_json::from_value(serde_json::json!({
                    "x": 1.0, "y": 1.0, "width": 700.0, "height": 500.0,
                    "display": null, "fullscreen": false, "maximized": false
                }));
                let state = cx.global_mut::<State>();
                state.saved.frames.insert("a#0".into(), frame.unwrap());
                state.dirty = true;
                flush(cx);
            });
            let saved = std::fs::read_to_string(&file).unwrap();
            assert_eq!(saved == r#"{"frames":{}}"#, unread, "{saved}");
        }
    }

    #[gpui::test]
    fn restores_saved_display_slots_and_flushes_latest_state(cx: &mut gpui::TestAppContext) {
        let directory =
            std::env::temp_dir().join(format!("okilum-window-state-{}", uuid::Uuid::new_v4()));
        cx.update(|cx| {
            install(directory.clone(), cx);
            let display = cx.primary_display().expect("test display positive control");
            let visible = display.visible_bounds();
            let frame = Frame {
                x: visible.origin.x.into(),
                y: visible.origin.y.into(),
                width: 600.,
                height: 400.,
                display: Some(display.uuid().unwrap().to_string()),
                fullscreen: true,
                maximized: false,
            };
            let state = cx.global_mut::<State>();
            state.saved.frames.insert("root#0".into(), frame.clone());
            state.saved.frames.insert(
                "root#1".into(),
                Frame {
                    x: -10000.,
                    display: Some("disconnected".into()),
                    fullscreen: false,
                    ..frame
                },
            );
            state.dirty = true;
            let (first, key) = prepare(WindowOptions::default(), "root", cx);
            assert_eq!(key.as_deref(), Some("root#0"));
            assert_eq!(first.display_id, Some(display.id()));
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            assert!(matches!(
                first.window_bounds,
                Some(WindowBounds::Fullscreen(_))
            ));
            // Linux must map the window before requesting fullscreen. The
            // persisted intent remains true and track applies it after paint.
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            assert!(matches!(
                first.window_bounds,
                Some(WindowBounds::Windowed(_))
            ));
            let (second, key) = prepare(WindowOptions::default(), "root", cx);
            assert_eq!(key.as_deref(), Some("root#1"));
            assert_eq!(second.display_id, Some(display.id()));
            assert_eq!(
                second.window_bounds.unwrap().get_bounds().left(),
                visible.left()
            );
            assert!(!directory.join("window-frames.json").exists());
            flush(cx);
            let saved: Saved = serde_json::from_slice(
                &std::fs::read(directory.join("window-frames.json")).unwrap(),
            )
            .unwrap();
            assert_eq!(saved.frames.len(), 2);
            assert!(saved.frames["root#0"].fullscreen);
            assert!(!cx.global::<State>().dirty);
        });
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn linux_restore_keeps_legacy_geometry_flags_and_deferred_modes(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            install(PathBuf::from("unused-linux-restore-test"), cx);
            let display = cx.primary_display().unwrap();
            let visible = display.visible_bounds();
            for (slot, (fullscreen, maximized)) in [(false, false), (false, true), (true, false)]
                .into_iter()
                .enumerate()
            {
                let frame = Frame {
                    x: visible.left().into(),
                    y: visible.top().into(),
                    width: 300.,
                    height: 200.,
                    display: Some(display.uuid().unwrap().to_string()),
                    fullscreen,
                    maximized,
                };
                let expected = frame.fitted(visible);
                let key = format!("linux#{slot}");
                cx.global_mut::<State>()
                    .saved
                    .frames
                    .insert(key.clone(), frame.clone());
                let before = serde_json::to_vec(&cx.global::<State>().saved).unwrap();
                let (options, restored_key) = prepare(WindowOptions::default(), "linux", cx);
                assert_eq!(restored_key, Some(key));
                assert_eq!(options.display_id, Some(display.id()));
                assert_eq!(
                    options.window_bounds,
                    Some(WindowBounds::Windowed(expected)),
                    "Linux still maps a normal frame before its deferred WM request"
                );
                assert_eq!(
                    expected.size,
                    size(px(600.), px(400.)),
                    "legacy minimum remains unchanged on Linux"
                );
                assert_eq!(
                    serde_json::to_vec(&cx.global::<State>().saved).unwrap(),
                    before,
                    "Linux persisted bytes and native-mode intent must remain unchanged"
                );
            }
        });
    }

    #[test]
    fn frame_clamps_to_visible_primary_and_respects_minimum() {
        let screen = Bounds::new(point(px(10.), px(30.)), size(px(1200.), px(800.)));
        let f = Frame {
            x: -2000.,
            y: 1200.,
            width: 1800.,
            height: 20.,
            display: None,
            fullscreen: true,
            maximized: false,
        };
        #[cfg(not(target_os = "macos"))]
        let fitted = f.fitted(screen);
        #[cfg(target_os = "macos")]
        let fitted = macos::normal_bounds(&f, screen);
        #[cfg(not(target_os = "macos"))]
        assert_eq!(
            fitted,
            Bounds::new(point(px(10.), px(430.)), size(px(1200.), px(400.)))
        );
        #[cfg(target_os = "macos")]
        assert_eq!(
            fitted,
            Bounds::new(point(px(10.), px(810.)), size(px(1200.), px(20.)))
        );
        let mut saved = Saved::default();
        saved.frames.insert("root#0".into(), f.clone());
        saved
            .frames
            .insert("root#1".into(), Frame { width: 700., ..f });
        let restored: Saved = serde_json::from_slice(&serde_json::to_vec(&saved).unwrap()).unwrap();
        assert!(restored.frames["root#0"].fullscreen);
        assert_eq!(restored.frames["root#1"].width, 700.);
    }
}
